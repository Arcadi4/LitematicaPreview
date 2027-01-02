//! What the sidebar lists: a folder with everything below it, or the files around the active
//! tab when no folder is open.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune::Tx;
use rune_kit::{FileNode, FileTree, TreeModel, natural_cmp};

use crate::formats;
use crate::region::{region_coord, region_folder};
use crate::resources::{self, Demo};
use crate::source::{Source, World};
use crate::watch::Changes;
use crate::world;

/// Directory entries one scan reads before it stops, so that opening a whole drive ends.
/// Folders are read level by level, so only the deepest ones go missing.
const MAX_ENTRIES: usize = 500_000;
/// Rows a newly opened folder may unfold to, about what the sidebar shows without scrolling.
const UNFOLDED_ROWS: usize = 24;
/// The tree's element key, which scopes the keys of its rows.
pub(crate) const TREE: &str = "library-tree";

/// Something a row opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Schematic(Source),
    /// A dimension whose regions stream as one preview, starting at `start`.
    World {
        world: World,
        start: Source,
        regions: usize,
    },
}

impl Item {
    pub(crate) fn source(&self) -> &Source {
        match self {
            Self::Schematic(source) | Self::World { start: source, .. } => source,
        }
    }

    pub(crate) fn world(&self) -> Option<&World> {
        match self {
            Self::Schematic(_) => None,
            Self::World { world, .. } => Some(world),
        }
    }

    fn holds(&self, source: &Source) -> bool {
        match self {
            Self::Schematic(own) => own == source,
            Self::World { world, .. } => world.contains(source),
        }
    }

    /// The file, or the world's region folder. Built-in items have none.
    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Schematic(Source::File(path)) => Some(path),
            Self::World {
                world: World::Folder(path),
                ..
            } => Some(path),
            _ => None,
        }
    }
}

/// Openable items, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Count {
    schematics: usize,
    worlds: usize,
}

impl Count {
    fn add(&mut self, item: &Item) {
        match item {
            Item::Schematic(_) => self.schematics += 1,
            Item::World { .. } => self.worlds += 1,
        }
    }

    pub(crate) fn total(self) -> usize {
        self.schematics + self.worlds
    }
}

impl fmt::Display for Count {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { schematics, worlds } = *self;
        if schematics == 0 && worlds == 0 {
            return f.write_str(t!("library.count.empty"));
        }
        if schematics != 0 {
            let noun = if schematics == 1 {
                t!("library.count.schematic")
            } else {
                t!("library.count.schematics")
            };
            write!(f, "{schematics} {noun}")?;
            if worlds != 0 {
                f.write_str(t!("library.count.separator"))?;
            }
        }
        if worlds != 0 {
            let noun = if worlds == 1 {
                t!("library.count.world")
            } else {
                t!("library.count.worlds")
            };
            write!(f, "{worlds} {noun}")?;
        }
        Ok(())
    }
}

pub(crate) enum Entry {
    /// Holds everything below it, at any depth.
    Folder(Count),
    Item {
        label: String,
        item: Item,
    },
}

pub(crate) type Node = FileNode<Entry>;

pub(crate) fn label(node: &Node) -> &str {
    match &node.data {
        Some(Entry::Item { label, .. }) => label,
        _ => &node.name,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Stays open while tabs come and go.
    Folder(PathBuf),
    /// Files opened on their own, with the folder they share.
    Files(Option<PathBuf>),
    Demos,
    Woodlands,
}

/// An empty library, without a [`Place`], lists nothing.
#[derive(Default)]
pub(crate) struct Library {
    place: Option<Place>,
    files: Vec<PathBuf>,
    /// Whether the regions of a dimension form one world instead of separate files.
    streaming: bool,
    pub(crate) tree: TreeModel<Node>,
    /// Ids of the folders and of the items, top to bottom as if every folder were open.
    folders: Vec<String>,
    order: Vec<String>,
    count: Count,
    /// How many items the filter shows.
    matched: usize,
    query: String,
    scan: Option<Running>,
    /// Whether a scan was asked for while another ran, which may have passed the change already.
    outdated: bool,
    scanned: bool,
    incomplete: bool,
}

/// Tells the scan to stop once nobody waits for it.
struct Running(Arc<AtomicBool>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Library {
    /// Lists nothing until its first scan ends.
    pub(crate) fn folder(root: PathBuf, streaming: bool) -> Self {
        Self::new(Place::Folder(root), Vec::new(), streaming)
    }

    pub(crate) fn files(files: Vec<PathBuf>, streaming: bool) -> Self {
        // A file system root says nothing about the files in it.
        let folder = common_folder(&files).filter(|folder| folder.file_name().is_some());
        Self::new(Place::Files(folder.map(Path::to_owned)), files, streaming)
    }

    pub(crate) fn demos() -> Self {
        Self::new(Place::Demos, Vec::new(), false)
    }

    pub(crate) fn woodlands(streaming: bool) -> Self {
        Self::new(Place::Woodlands, Vec::new(), streaming)
    }

    fn new(place: Place, files: Vec<PathBuf>, streaming: bool) -> Self {
        let mut library = Self {
            place: Some(place),
            files,
            streaming,
            ..Self::default()
        };
        library.rebuild();
        library.unfold();
        library
    }

    pub(crate) fn place(&self) -> Option<&Place> {
        self.place.as_ref()
    }

    /// The opened folder, which outlives the tabs.
    pub(crate) fn root(&self) -> Option<&Path> {
        match &self.place {
            Some(Place::Folder(root)) => Some(root),
            _ => None,
        }
    }

    pub(crate) fn title(&self) -> String {
        match &self.place {
            Some(Place::Folder(folder) | Place::Files(Some(folder))) => folder
                .file_name()
                .unwrap_or(folder.as_os_str())
                .to_string_lossy()
                .into_owned(),
            Some(Place::Files(None)) => t!("library.place.selected_files").into(),
            Some(Place::Demos | Place::Woodlands) => t!("library.place.examples").into(),
            None => String::new(),
        }
    }

    pub(crate) fn location(&self) -> String {
        match &self.place {
            Some(Place::Folder(folder) | Place::Files(Some(folder))) => {
                folder.display().to_string()
            }
            Some(Place::Files(None)) => t!("library.place.different_folders").into(),
            Some(Place::Demos | Place::Woodlands) => t!("library.place.built_in").into(),
            None => String::new(),
        }
    }

    pub(crate) fn count(&self) -> Count {
        self.count
    }

    pub(crate) fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }

    /// Whether the folder was too large to list whole.
    pub(crate) fn is_incomplete(&self) -> bool {
        self.incomplete
    }

    /// The folder to scan and the token its result must bring to [`Self::finish_scan`], or
    /// `None` when there is nothing to scan or a scan already runs.
    pub(crate) fn begin_scan(&mut self) -> Option<(PathBuf, Arc<AtomicBool>)> {
        if self.scan.is_some() {
            self.outdated = true;
            return None;
        }
        let root = self.root()?.to_owned();
        self.outdated = false;
        let token = Arc::new(AtomicBool::new(false));
        self.scan = Some(Running(Arc::clone(&token)));
        Some((root, token))
    }

    /// Ends the scan `token` started. False when another library or scan replaced it.
    pub(crate) fn finish_scan(&mut self, token: &Arc<AtomicBool>) -> bool {
        let current = self
            .scan
            .as_ref()
            .is_some_and(|scan| Arc::ptr_eq(&scan.0, token));
        if current {
            self.scan = None;
        }
        current
    }

    /// Whether another scan has to follow the one that just ended.
    pub(crate) fn is_outdated(&self) -> bool {
        self.outdated
    }

    /// Whether `changes` added files to the opened folder or removed some that are listed. A
    /// folder too large to list whole does not tell, so only a refresh looks for new files there.
    pub(crate) fn misses(&self, changes: &Changes) -> bool {
        let Some(root) = self.root() else {
            return false;
        };
        let is_new =
            |file: &PathBuf| file.starts_with(root) && self.files.binary_search(file).is_err();
        let is_listed = |gone: &PathBuf| {
            let next = self.files.partition_point(|file| file < gone);
            self.files
                .get(next)
                .is_some_and(|file| file.starts_with(gone))
        };
        changes.unknown
            || (!self.incomplete && changes.files.iter().any(is_new))
            || changes.gone.iter().any(is_listed)
    }

    /// Lists what a scan found, keeping open folders open. True for the first scan.
    pub(crate) fn update(&mut self, found: Scan) -> bool {
        let first = !std::mem::replace(&mut self.scanned, true);
        self.incomplete = found.incomplete;
        if self.files != found.files {
            self.files = found.files;
            self.rebuild();
        }
        if first {
            self.unfold();
        }
        first
    }

    pub(crate) fn set_streaming(&mut self, streaming: bool) {
        if std::mem::replace(&mut self.streaming, streaming) != streaming {
            self.rebuild();
        }
    }

    /// Reuse the last scan, including the open folders, cursor and filter. Only worlds
    /// and the built-in region files have translated row labels.
    pub(crate) fn refresh_language(&mut self) {
        if self.count.worlds != 0 || self.place == Some(Place::Woodlands) {
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        let rows = match &self.place {
            None => Vec::new(),
            Some(Place::Folder(root)) => rows(Some(root), &self.files, self.streaming),
            Some(Place::Files(_)) => rows(common_folder(&self.files), &self.files, self.streaming),
            Some(Place::Demos) => demo_rows(),
            Some(Place::Woodlands) => woodlands_rows(self.streaming),
        };
        let worlds = rows
            .iter()
            .any(|row| matches!(row.item, Item::World { .. }));
        let mut tree = FileTree::new().key(TREE).build(rows.into_iter().map(|row| {
            let Row { id, label, item } = row;
            (id, Entry::Item { label, item })
        }));
        if self.place == Some(Place::Woodlands) {
            let key = |node: &Node| match &node.data {
                Some(Entry::Item { item, .. }) => {
                    let source = item.source();
                    Some((source.shader_world(), source.region()))
                }
                _ => None,
            };
            tree.sort_by(|a, b| key(a).cmp(&key(b)));
        } else if worlds {
            // Dimensions are named differently from their folders, which set the order so far.
            tree.sort_by(|a, b| {
                (a.data.is_some().cmp(&b.data.is_some()))
                    .then_with(|| natural_cmp(label(a), label(b)))
            });
        }

        let (mut folders, mut order) = (Vec::new(), Vec::new());
        walk(&tree, None, &mut folders, &mut order);
        let mut total = Count::default();
        let mut counts: HashMap<String, Count> = HashMap::with_capacity(folders.len());
        for id in &order {
            let Some(Entry::Item { item, .. }) = tree.get(id).and_then(|node| node.data.as_ref())
            else {
                continue;
            };
            total.add(item);
            let mut parent = tree.parent(id);
            while let Some(folder) = parent {
                match counts.get_mut(folder) {
                    Some(count) => count.add(item),
                    None => {
                        let mut count = Count::default();
                        count.add(item);
                        counts.insert(folder.to_owned(), count);
                    }
                }
                parent = tree.parent(folder);
            }
        }
        for (id, count) in counts {
            if let Some(node) = tree.get_mut(&id) {
                node.data = Some(Entry::Folder(count));
            }
        }

        let mut old = std::mem::replace(&mut self.tree, tree);
        // A filter opens folders of its own, which are not the ones to keep.
        old.clear_filter();
        for id in std::mem::replace(&mut self.folders, folders) {
            if !old.is_expanded(&id) || !self.tree.contains(&id) {
                continue;
            }
            // A chain of folders shown as one row splits when a folder in it gains a file.
            let mut at = id.clone();
            while let Some(parent) = self.tree.parent(&at).map(str::to_owned) {
                if !old.contains(&parent) {
                    self.tree.set_expanded(&parent, true);
                }
                at = parent;
            }
            self.tree.set_expanded(&id, true);
        }
        if let Some(id) = old.cursor().filter(|id| self.tree.contains(id)) {
            self.tree.select(id);
        }
        self.order = order;
        self.count = total;
        self.apply_filter();
    }

    /// Opens whole levels from the top for as long as every row fits in [`UNFOLDED_ROWS`].
    fn unfold(&mut self) {
        let mut level: Vec<String> = self.tree.children(None).map(str::to_owned).collect();
        let mut shown = level.len();
        loop {
            let below: Vec<String> = level
                .iter()
                .flat_map(|id| self.tree.children(Some(id)))
                .map(str::to_owned)
                .collect();
            shown += below.len();
            if below.is_empty() || shown > UNFOLDED_ROWS {
                return;
            }
            for id in &level {
                self.tree.set_expanded(id, true);
            }
            level = below;
        }
    }

    pub(crate) fn item(&self, id: &str) -> Option<&Item> {
        match &self.tree.get(id)?.data {
            Some(Entry::Item { item, .. }) => Some(item),
            _ => None,
        }
    }

    /// The only item, when there is just one.
    pub(crate) fn single(&self) -> Option<&Item> {
        match self.order.as_slice() {
            [id] => self.item(id),
            _ => None,
        }
    }

    /// Where a row is on disk.
    pub(crate) fn path(&self, id: &str) -> Option<PathBuf> {
        if let Some(item) = self.item(id) {
            return item.path().map(Path::to_owned);
        }
        let Some(Place::Folder(base) | Place::Files(Some(base))) = &self.place else {
            return None;
        };
        let mut below = id;
        while let Some(child) = self.tree.children(Some(below)).next() {
            below = child;
        }
        // An id can spell a folder differently than the disk does.
        let mut folders = self.item(below)?.path()?.ancestors();
        let folder = folders.find(|folder| self::id(Some(base), folder) == id)?;
        Some(folder.to_owned())
    }

    fn position(&self, source: &Source) -> Option<usize> {
        self.order
            .iter()
            .position(|id| self.item(id).is_some_and(|item| item.holds(source)))
    }

    /// The id of the row that opens `source`: its own, or its world's.
    pub(crate) fn find(&self, source: &Source) -> Option<&str> {
        self.position(source).map(|at| self.order[at].as_str())
    }

    /// The world that `source` streams as. Its row does not tell when its siblings are not
    /// listed.
    pub(crate) fn world_of(&self, source: &Source) -> Option<World> {
        source.region()?;
        let row = self.find(source).and_then(|id| self.item(id));
        (row.and_then(Item::world).cloned()).or_else(|| world::world_of(source))
    }

    /// Selects the row of `source` and unfolds the tree down to it, or selects nothing while
    /// the filter hides it. False when it has none.
    pub(crate) fn reveal(&mut self, source: &Source, tx: &mut Tx) -> bool {
        let Some(id) = self.find(source).map(str::to_owned) else {
            return false;
        };
        if !self.tree.is_match(&id) {
            // The tree would add the row to the matches.
            self.tree.clear_selection();
            return true;
        }
        self.tree.reveal(&id, tx)
    }

    /// Reveals the first matching item even when its folder is closed.
    pub(crate) fn reveal_first(&mut self, tx: &mut Tx) -> bool {
        if self.matched != 0
            && let Some(id) = self.order.iter().find(|id| self.tree.is_match(id))
        {
            return self.tree.reveal(id, tx);
        }
        self.tree.clear_selection();
        false
    }

    /// Selects the row of `source`, unless the filter hides it.
    pub(crate) fn select(&mut self, source: &Source) {
        if let Some(id) = self.find(source).map(str::to_owned)
            && self.tree.is_match(&id)
        {
            self.tree.expand_to(&id);
            self.tree.select(&id);
        }
    }

    /// The item before or after `source` among those the filter keeps.
    pub(crate) fn step(&self, source: &Source, delta: isize) -> Option<&Item> {
        let mut at = self.position(source)?;
        loop {
            at = at.checked_add_signed(delta.signum())?;
            let id = self.order.get(at)?;
            if self.tree.is_match(id) {
                return self.item(id);
            }
        }
    }

    /// The schematics in the rows between the first and the last of `shown`, top to bottom,
    /// then the ones up to `beyond` rows below and above, nearest first.
    pub(crate) fn schematics_around<'a>(
        &'a self,
        shown: &HashSet<String>,
        beyond: usize,
    ) -> impl Iterator<Item = &'a Source> + use<'a> {
        let rows = shown.iter().filter_map(|id| self.tree.visible_row(id));
        let ends = rows.fold(None, |ends: Option<(usize, usize)>, row| {
            Some(ends.map_or((row, row), |(top, end)| (top.min(row), end.max(row))))
        });
        ends.into_iter()
            .flat_map(move |(top, end)| {
                let below = end + 1..(end + 1 + beyond).min(self.tree.visible_len());
                let above = top.saturating_sub(beyond)..top;
                (top..=end).chain(below).chain(above.rev())
            })
            .filter_map(|row| match &self.tree.row(row)?.0.data {
                Some(Entry::Item {
                    item: Item::Schematic(source),
                    ..
                }) => Some(source),
                _ => None,
            })
    }

    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// Keeps the items whose path or name has every word of `query`, in any case.
    pub(crate) fn filter(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        if self.query != query {
            self.query = query;
            self.apply_filter();
        }
    }

    fn apply_filter(&mut self) {
        if self.query.is_empty() {
            self.tree.clear_filter();
            self.matched = self.order.len();
            return;
        }
        let words: Vec<&str> = self.query.split_whitespace().collect();
        let matched = std::cell::Cell::new(0);
        self.tree.filter(|node| {
            let Some(Entry::Item { label, .. }) = &node.data else {
                return false;
            };
            let in_path = word_matcher(&node.path);
            let in_label = word_matcher(label);
            let keep = words.iter().all(|word| in_path(word) || in_label(word));
            matched.set(matched.get() + usize::from(keep));
            keep
        });
        self.matched = matched.get();
    }

    pub(crate) fn matched(&self) -> usize {
        self.matched
    }

    /// Items the filter keeps, top to bottom.
    pub(crate) fn matches(&self) -> impl Iterator<Item = &Item> {
        self.order
            .iter()
            .filter(|id| self.tree.is_match(id))
            .filter_map(|id| self.item(id))
    }
}

/// Matches nonempty, lowercase words without allocating for ASCII names.
fn word_matcher(name: &str) -> impl Fn(&str) -> bool + '_ {
    let lower = (!name.is_ascii()).then(|| name.to_lowercase());
    move |word| match &lower {
        Some(lower) => lower.contains(word),
        None => name
            .as_bytes()
            .windows(word.len())
            .any(|part| part.eq_ignore_ascii_case(word.as_bytes())),
    }
}

fn walk(
    tree: &TreeModel<Node>,
    parent: Option<&str>,
    folders: &mut Vec<String>,
    items: &mut Vec<String>,
) {
    for id in tree.children(parent) {
        if tree.has_children(id) {
            folders.push(id.to_owned());
            walk(tree, Some(id), folders, items);
        } else {
            items.push(id.to_owned());
        }
    }
}

struct Row {
    /// The place in the tree, `/`-separated.
    id: String,
    label: String,
    item: Item,
}

/// Places every file below `base`, at its path. With `streaming`, two or more regions of a
/// dimension become one world: a row in place of its save folder when nothing else is in there,
/// or a row named after the dimension inside it.
fn rows(base: Option<&Path>, files: &[PathBuf], streaming: bool) -> Vec<Row> {
    let mut regions: HashMap<&Path, Vec<&PathBuf>> = HashMap::new();
    if streaming {
        for path in files {
            if let Some(folder) = region_folder(path) {
                regions.entry(folder).or_default().push(path);
            }
        }
        regions.retain(|_, members| members.len() >= 2);
    }
    let single = |path: &&PathBuf| region_folder(path).is_none_or(|at| !regions.contains_key(at));
    let worlds: Vec<(World, &Vec<&PathBuf>)> = regions
        .iter()
        .map(|(folder, members)| (World::Folder((*folder).to_owned()), members))
        .collect();
    let dimensions = || worlds.iter().filter_map(|(world, _)| world.dimension());

    let mut saves: HashMap<&Path, usize> = dimensions().map(|at| (at.save, 0)).collect();
    let mut names = HashMap::new();
    let mut hold = |path: &Path| {
        for ancestor in path.ancestors() {
            if let Some(count) = saves.get_mut(ancestor) {
                *count += 1;
            }
        }
    };
    for dimension in dimensions() {
        hold(dimension.save);
        *names
            .entry((dimension.save, dimension.name))
            .or_insert(0_usize) += 1;
    }
    let mut stems: HashMap<(&Path, &OsStr), usize> = HashMap::new();
    for path in files.iter().filter(single) {
        if !worlds.is_empty() {
            hold(path);
        }
        if let (Some(parent), Some(stem)) = (path.parent(), path.file_stem()) {
            *stems.entry((parent, stem)).or_default() += 1;
        }
    }

    let mut rows = Vec::with_capacity(files.len());
    for path in files.iter().filter(single) {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let source = Source::File(path.clone());
        let twins = (path.parent().zip(path.file_stem()))
            .and_then(|key| stems.get(&key))
            .is_some_and(|count| *count > 1);
        let label = if twins {
            name.to_string_lossy().into_owned()
        } else {
            source.title()
        };
        rows.push(Row {
            id: id(base, path),
            label,
            item: Item::Schematic(source),
        });
    }
    for (world, members) in &worlds {
        let (Some(dimension), Some(start)) = (world.dimension(), start(members)) else {
            continue;
        };
        let save = id(base, dimension.save);
        let alone = saves.get(dimension.save) == Some(&1);
        let inside = id(None, dimension.region);
        let twins = names.get(&(dimension.save, dimension.name)) > Some(&1);
        let label = if alone {
            world.title()
        } else if twins {
            let place = (dimension.region.strip_prefix("dimensions")).unwrap_or(dimension.region);
            let folder = place.parent().filter(|at| !at.as_os_str().is_empty());
            id(None, folder.unwrap_or(place))
        } else {
            dimension.name.display().into_owned()
        };
        rows.push(Row {
            id: if alone && !save.is_empty() {
                save
            } else {
                // The colons keep the row apart from the files and folders in the save.
                join(save, OsStr::new(&format!(":{}", inside.replace('/', ":"))))
            },
            label,
            item: Item::World {
                world: world.clone(),
                start: Source::File(start.clone()),
                regions: members.len(),
            },
        });
    }
    rows
}

/// The region nearest to the origin, where most worlds spawn.
fn start<'a>(regions: &[&'a PathBuf]) -> Option<&'a PathBuf> {
    regions.iter().copied().min_by_key(|path| {
        let (x, z) = region_coord(path).unwrap_or_default();
        let centre = |at: i32| (i128::from(at) * 2 + 1).pow(2);
        (centre(x) + centre(z), x, z)
    })
}

/// `path` relative to `base`, or empty when it is not below it. Different paths never look the
/// same: a byte that is not UTF-8 becomes a replacement character and its value, and a
/// replacement character in the name is doubled.
fn id(base: Option<&Path>, path: &Path) -> String {
    let below = match base {
        Some(base) => path.strip_prefix(base).unwrap_or(Path::new("")),
        None => path,
    };
    below
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            Component::Prefix(drive) => Some(drive.as_os_str()),
            _ => None,
        })
        .fold(String::new(), join)
}

fn join(mut folder: String, name: &OsStr) -> String {
    if !folder.is_empty() {
        folder.push('/');
    }
    for part in name.as_encoded_bytes().utf8_chunks() {
        for (index, text) in part.valid().split(char::REPLACEMENT_CHARACTER).enumerate() {
            if index > 0 {
                folder.extend([char::REPLACEMENT_CHARACTER; 2]);
            }
            folder.push_str(text);
        }
        for byte in part.invalid() {
            folder.push(char::REPLACEMENT_CHARACTER);
            folder.push_str(&format!("{byte:02X}"));
        }
    }
    folder
}

fn demo_rows() -> Vec<Row> {
    Demo::ALL
        .into_iter()
        .map(|demo| Row {
            id: demo.info().name.to_owned(),
            label: demo.info().name.to_owned(),
            item: Item::Schematic(Source::Demo(demo)),
        })
        .collect()
}

fn woodlands_rows(streaming: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    for dimension in resources::DIMENSIONS {
        let key = resources::dimension_key(dimension);
        let regions = resources::woodlands_regions(dimension);
        if streaming {
            rows.push(Row {
                id: key.into(),
                label: resources::dimension_name(dimension).into(),
                item: Item::World {
                    world: World::Woodlands(dimension),
                    start: Source::Woodlands(dimension, resources::woodlands_start(dimension)),
                    regions: regions.len(),
                },
            });
        } else {
            for &(x, z) in regions {
                let source = Source::Woodlands(dimension, (x, z));
                rows.push(Row {
                    id: format!("{key}:r.{x}.{z}"),
                    label: source.title(),
                    item: Item::Schematic(source),
                });
            }
        }
    }
    rows
}

/// The deepest folder that holds all of `files`. None when they are on different drives.
fn common_folder(files: &[PathBuf]) -> Option<&Path> {
    let mut common = files.first()?.parent()?;
    for path in files {
        while !path.starts_with(common) {
            common = common.parent()?;
        }
    }
    Some(common)
}

/// Supported files below a folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Scan {
    pub(crate) files: Vec<PathBuf>,
    /// Whether it stopped at [`MAX_ENTRIES`].
    pub(crate) incomplete: bool,
}

/// Lists the supported files at any depth below `root`. Links are followed, each folder is
/// read once, and folders below `root` that cannot be read are skipped.
pub(crate) fn scan(root: &Path, cancelled: &AtomicBool) -> Result<Scan, String> {
    let unreadable = |error| t!("library.error.read", path = root.display(), error = error);
    let mut scan = Scan::default();
    let mut read = 0_usize;
    let mut seen = HashSet::from([std::fs::canonicalize(root).map_err(unreadable)?]);
    let mut queue = VecDeque::from([root.to_owned()]);
    while let Some(folder) = queue.pop_front() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if folder == root => return Err(unreadable(error)),
            Err(_) => continue,
        };
        let mut folders = Vec::new();
        for entry in entries.filter_map(Result::ok) {
            read += 1;
            if read > MAX_ENTRIES || cancelled.load(Ordering::Relaxed) {
                scan.incomplete = true;
                break;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let kind = if kind.is_symlink() {
                match std::fs::metadata(&path) {
                    Ok(target) => target.file_type(),
                    Err(_) => continue,
                }
            } else {
                kind
            };
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() && formats::is_supported_path(&path) {
                scan.files.push(path);
            }
        }
        if scan.incomplete {
            break;
        }
        folders.sort();
        if folders.iter().any(|path| is_named(path, "region")) {
            folders.retain(|path| !holds_no_terrain(path));
        }
        for path in folders {
            if std::fs::canonicalize(&path).is_ok_and(|real| seen.insert(real)) {
                queue.push_back(path);
            }
        }
    }
    scan.files.sort();
    Ok(scan)
}

fn is_named(path: &Path, name: &str) -> bool {
    path.file_name()
        .is_some_and(|own| own.eq_ignore_ascii_case(name))
}

/// Beside `region`, these folders hold Anvil files without terrain.
fn holds_no_terrain(folder: &Path) -> bool {
    is_named(folder, "entities") || is_named(folder, "poi")
}

/// Whether [`scan`] leaves `file` out for the folder it is in.
pub(crate) fn is_beside_regions(file: &Path) -> bool {
    file.parent()
        .is_some_and(|folder| holds_no_terrain(folder) && folder.with_file_name("region").is_dir())
}

/// What a set of picked, dropped or forwarded paths asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Folder(PathBuf),
    /// Files to open, and the files to list with them.
    Files {
        open: Vec<PathBuf>,
        list: Vec<PathBuf>,
    },
}

/// One file lists its supported siblings; several list only each other. A folder counts when
/// no supported file comes with it.
pub(crate) fn resolve(paths: Vec<PathBuf>) -> Result<Request, String> {
    let folder = paths.iter().find(|path| path.is_dir()).cloned();
    let mut seen = HashSet::new();
    let mut open: Vec<PathBuf> = paths
        .into_iter()
        .filter(|path| formats::is_supported_path(path) && path.is_file())
        .filter(|path| seen.insert(path.clone()))
        .collect();
    open.sort_by(|a, b| natural_cmp(&file_name(a), &file_name(b)).then_with(|| a.cmp(b)));
    match (open.as_slice(), folder) {
        ([], Some(folder)) => Ok(Request::Folder(folder)),
        ([], None) => Err(t!("library.error.unsupported").into()),
        ([path], _) => Ok(Request::Files {
            list: siblings(path),
            open,
        }),
        _ => Ok(Request::Files {
            list: open.clone(),
            open,
        }),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Keeps `path` in its original spelling, alone if its folder cannot be listed.
pub(crate) fn siblings(path: &Path) -> Vec<PathBuf> {
    let folder = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let Ok(entries) = std::fs::read_dir(folder) else {
        return vec![path.to_owned()];
    };
    let name = path.file_name();
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|entry| !same_name(entry.file_name(), name))
        .filter(|entry| formats::is_supported_path(entry) && entry.is_file())
        .collect();
    files.push(path.to_owned());
    files.sort();
    files
}

/// Windows ignores case in names; other platforms keep names that differ in case apart.
fn same_name(left: Option<&OsStr>, right: Option<&OsStr>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) if cfg!(windows) => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempFolder(PathBuf);

    impl TempFolder {
        fn new(files: &[&str]) -> Self {
            let root = std::env::temp_dir().join(format!(
                "litematica-preview-library-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).unwrap();
            for file in files {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, []).unwrap();
            }
            Self(std::fs::canonicalize(root).unwrap())
        }

        fn scan(&self) -> Scan {
            scan(&self.0, &AtomicBool::new(false)).unwrap()
        }

        fn library(&self) -> Library {
            let mut library = Library::folder(self.0.clone(), true);
            library.update(self.scan());
            library
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Every visible row, indented by depth, as the sidebar labels it.
    fn shown(library: &Library) -> Vec<String> {
        (0..library.tree.visible_len())
            .map(|row| {
                let (node, row) = library.tree.row(row).unwrap();
                format!("{}{}", "  ".repeat(row.depth as usize), label(node))
            })
            .collect()
    }

    #[test]
    fn a_folder_lists_what_can_be_opened_at_every_depth() {
        let folder = TempFolder::new(&[
            "house10.schem",
            "house2.SCHEM",
            "notes.txt",
            "castles/keep.litematic",
            "castles/old/tower.nbt",
            "empty/readme.md",
            "a/b/c/deep.schem",
        ]);
        let library = folder.library();
        assert_eq!(
            shown(&library),
            [
                "a/b/c",
                "  deep",
                "castles",
                "  old",
                "    tower",
                "  keep",
                "house2",
                "house10",
            ]
        );
        assert_eq!(library.count().to_string(), "5 schematics");
        let castles = library.tree.get("castles").unwrap();
        assert!(matches!(&castles.data, Some(Entry::Folder(count)) if count.total() == 2));
    }

    #[test]
    fn demo_regions_keep_their_dimension_when_streaming_changes() {
        let mut library = Library::woodlands(false);
        let origins = resources::DIMENSIONS.map(|dimension| Source::Woodlands(dimension, (0, 0)));
        library.filter("r.0.0");
        assert!(library.matches().map(Item::source).eq(origins.iter()));

        library.filter("");
        library.set_streaming(true);
        for origin in &origins {
            let item = library.item(library.find(origin).unwrap()).unwrap();
            assert_eq!(item.world(), origin.world().as_ref());
            assert_eq!(item.source().shader_world(), origin.shader_world());
        }
    }

    #[test]
    fn a_dimension_is_one_row_named_after_its_save_or_itself() {
        let folder = TempFolder::new(&[
            "saves/Skyblock/region/r.0.0.mca",
            "saves/Skyblock/region/r.3.0.mca",
            "saves/Skyblock/entities/r.0.0.mca",
            "saves/Skyblock/poi/r.0.0.mca",
            "saves/Survival/region/r.-1.0.mca",
            "saves/Survival/region/r.-1.-1.mca",
            "saves/Survival/region/r.5.5.mca",
            "saves/Survival/DIM-1/region/r.0.0.mca",
            "saves/Survival/DIM-1/region/r.0.1.mca",
            "saves/Survival/dimensions/minecraft/the_end/region/r.0.0.mca",
            "saves/Survival/dimensions/minecraft/the_end/region/r.1.0.mca",
            "saves/Lone/region/r.0.0.mca",
        ]);
        let mut library = folder.library();
        assert_eq!(
            shown(&library),
            [
                "saves",
                "  Lone/region",
                "    r.0.0",
                "  Survival",
                "    Nether",
                "    Overworld",
                "    The End",
                "  Skyblock",
            ]
        );
        assert_eq!(library.count().to_string(), "1 schematic, 4 worlds");
        let start = |id: &str| library.item(id).unwrap().source().title();
        assert_eq!(start("saves/Survival/:region"), "r.-1.-1");
        let title = |id: &str| library.item(id).unwrap().world().unwrap().title();
        assert_eq!(title("saves/Skyblock"), "Skyblock");
        assert_eq!(title("saves/Survival/:DIM-1:region"), "Nether (Survival)");

        let region = folder.0.join("saves/Survival/region/r.5.5.mca");
        assert_eq!(
            library.find(&Source::File(region)),
            Some("saves/Survival/:region")
        );

        library.set_streaming(false);
        assert_eq!(library.count().to_string(), "10 schematics");
    }

    #[test]
    fn a_save_opened_by_itself_or_by_its_region_folder_is_one_world() {
        let folder = TempFolder::new(&["Survival/region/r.0.0.mca", "Survival/region/r.0.1.mca"]);
        for root in ["Survival", "Survival/region"] {
            let root = folder.0.join(root);
            let mut library = Library::folder(root.clone(), true);
            library.update(scan(&root, &AtomicBool::new(false)).unwrap());
            assert_eq!(shown(&library), ["Survival"]);
            assert!(library.single().unwrap().world().is_some());
        }
    }

    #[test]
    fn files_beside_a_world_keep_their_own_rows() {
        let folder = TempFolder::new(&[
            "Survival/region/r.0.0.mca",
            "Survival/region/r.0.1.mca",
            "Survival/region/loose.mca",
            "Survival/generated/minecraft/structures/hut.nbt",
        ]);
        assert_eq!(
            shown(&folder.library()),
            [
                "Survival",
                "  generated/minecraft/structures",
                "    hut",
                "  region",
                "    loose",
                "  Overworld",
            ]
        );
    }

    #[test]
    fn every_file_and_world_has_a_row() {
        let both = |folder: &str| [0, 1].map(|x| format!("{folder}/region/r.{x}.0.mca"));
        let cases: [(&[&str], &[&str], &[&str]); 6] = [
            (
                &["S/DIM-1"],
                &["S/DIM-1/example.schem", "hut.nbt"],
                &["S", "  DIM-1", "    example", "  Nether", "hut"],
            ),
            (
                &["S/dimensions/a/moon", "S/dimensions/b/moon"],
                &["S/moon/base.nbt"],
                &["S", "  moon", "    base", "  a/moon", "  b/moon"],
            ),
            (
                &["S/DIM-1", "S/dimensions/minecraft/the_nether"],
                &[],
                &["S", "  DIM-1", "  minecraft/the_nether"],
            ),
            (
                &["S"],
                &["S/region/extra.nbt", "S/region/old/r.nbt", "S/extra.nbt"],
                &[
                    "S",
                    "  region",
                    "    old",
                    "      r",
                    "    extra",
                    "  extra",
                    "  Overworld",
                ],
            ),
            (&["S", "S/backup"], &[], &["S", "  backup", "  Overworld"]),
            (&["S"], &["T/one.nbt"], &["T", "  one", "S"]),
        ];
        for (worlds, loose, expected) in cases {
            let mut files: Vec<String> = worlds.iter().flat_map(|world| both(world)).collect();
            files.extend(loose.iter().map(|file| file.to_string()));
            let folder = TempFolder::new(&files.iter().map(String::as_str).collect::<Vec<_>>());
            let library = folder.library();
            assert_eq!(shown(&library), expected);
            assert_eq!(library.count().total(), worlds.len() + loose.len());
            for row in 0..library.tree.visible_len() {
                let id = library.tree.visible_id(row).unwrap();
                assert!(library.path(id).unwrap().exists(), "{id}");
            }
        }
    }

    #[test]
    fn files_that_share_a_name_show_their_extension() {
        let folder = TempFolder::new(&["hut.nbt", "hut.schem", "mill.nbt", "old/mill.nbt"]);
        assert_eq!(
            shown(&folder.library()),
            ["old", "  mill", "hut.nbt", "hut.schem", "mill"]
        );
    }

    #[test]
    fn a_large_folder_starts_with_only_the_levels_that_fit() {
        let files: Vec<String> = (0..3)
            .flat_map(|a| (0..4).flat_map(move |b| (0..4).map(move |c| format!("{a}/{b}/{c}.nbt"))))
            .collect();
        let folder = TempFolder::new(&files.iter().map(String::as_str).collect::<Vec<_>>());
        // 3 + 12 rows fit, and the 48 files below them do not.
        assert_eq!(folder.library().tree.visible_len(), 15);
    }

    #[test]
    fn a_new_scan_keeps_open_folders_open_and_the_selection() {
        let folder = TempFolder::new(&["a/b/one.nbt", "c/two.nbt", "c/three.nbt"]);
        let mut library = folder.library();
        library.tree.set_expanded("c", false);
        let one = Source::File(folder.0.join("a/b/one.nbt"));
        assert!(library.reveal(&one, &mut Tx::default()));

        std::fs::write(folder.0.join("a/four.nbt"), []).unwrap();
        assert!(!library.update(folder.scan()), "not the first scan");
        assert_eq!(shown(&library), ["a", "  b", "    one", "  four", "c"]);
        assert_eq!(library.tree.cursor(), Some("a/b/one.nbt"));

        std::fs::remove_file(folder.0.join("a/four.nbt")).unwrap();
        library.update(folder.scan());
        assert_eq!(shown(&library), ["a/b", "  one", "c"]);
    }

    #[test]
    fn the_filter_matches_folders_and_limits_stepping() {
        let folder = TempFolder::new(&[
            "castles/keep.nbt",
            "castles/tower.nbt",
            "farms/iron.nbt",
            "farms/castle farm.nbt",
        ]);
        let mut library = folder.library();
        let at = |name: &str| Source::File(folder.0.join(name));
        let next = |library: &Library, from: &str, delta| {
            library
                .step(&at(from), delta)
                .map(|item| item.source().title())
        };
        assert_eq!(
            next(&library, "castles/tower.nbt", 1).as_deref(),
            Some("castle farm")
        );

        library.filter("  CASTLE k");
        assert_eq!(shown(&library), ["castles", "  keep"]);
        library.filter("castle");
        assert_eq!(library.matched(), 3);
        library.filter("castles");
        assert_eq!(next(&library, "castles/tower.nbt", 1), None);
        assert_eq!(
            next(&library, "castles/tower.nbt", -1).as_deref(),
            Some("keep")
        );
        assert!(library.reveal(&at("farms/iron.nbt"), &mut Tx::default()));
        assert_eq!(shown(&library), ["castles", "  keep", "  tower"]);
        assert_eq!((library.matched(), library.matches().count()), (2, 2));
        library.filter("");
        assert_eq!(library.matched(), 4);
    }

    #[test]
    fn the_filter_matches_mixed_case_paths_and_unicode_names() {
        let paths = ["Towers/Étage.nbt", "Towers/Steps.nbt", "hut.nbt"].map(PathBuf::from);
        let mut library = Library::files(paths.into(), false);
        library.filter("tower step");
        assert_eq!(shown(&library), ["Towers", "  Steps"]);
        library.filter("TOWER éta");
        assert_eq!(shown(&library), ["Towers", "  Étage"]);
    }

    #[test]
    fn schematics_on_screen_come_before_the_ones_just_beyond() {
        let folder = TempFolder::new(&["a.nbt", "b.nbt", "c.nbt", "d.nbt", "e.nbt", "f.nbt"]);
        let mut library = folder.library();
        let titles = |library: &Library, shown: &[&str], beyond| -> Vec<String> {
            let shown = shown.iter().map(|id| format!("{id}.nbt")).collect();
            library
                .schematics_around(&shown, beyond)
                .map(|source| source.title())
                .collect()
        };
        assert_eq!(
            titles(&library, &["d", "c"], 2),
            ["c", "d", "e", "f", "b", "a"]
        );
        assert_eq!(titles(&library, &["a", "gone"], 1), ["a", "b"]);
        assert!(titles(&library, &[], 2).is_empty());
        library.filter("d");
        assert_eq!(titles(&library, &["c", "d"], 2), ["d"]);
    }

    #[test]
    fn one_file_lists_its_siblings_and_several_list_only_each_other() {
        let folder = TempFolder::new(&["a.nbt", "b.nbt", "c.nbt", "sub/d.nbt", "notes.txt"]);
        let at = |name: &str| folder.0.join(name);
        assert_eq!(
            resolve(vec![at("b.nbt")]),
            Ok(Request::Files {
                open: vec![at("b.nbt")],
                list: vec![at("a.nbt"), at("b.nbt"), at("c.nbt")],
            })
        );
        let picked = vec![at("sub/d.nbt"), at("a.nbt"), at("notes.txt"), at("a.nbt")];
        let both = vec![at("a.nbt"), at("sub/d.nbt")];
        assert_eq!(
            resolve(picked),
            Ok(Request::Files {
                open: both.clone(),
                list: both.clone(),
            })
        );
        assert_eq!(
            shown(&Library::files(both, true)),
            ["sub", "  d", "a"],
            "files from several folders keep them apart"
        );
        assert_eq!(resolve(vec![at("sub")]), Ok(Request::Folder(at("sub"))));
        assert!(resolve(vec![at("notes.txt"), at("missing.nbt")]).is_err());
    }

    #[test]
    fn a_file_stays_listed_when_its_folder_is_gone() {
        let folder = TempFolder::new(&[]);
        let path = folder.0.join("gone/keep.nbt");
        assert_eq!(siblings(&path), [path]);
    }

    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_listed() {
        let folder = TempFolder::new(&["hut.nbt"]);
        let pipe = folder.0.join("pipe.nbt");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        std::os::unix::fs::symlink(&pipe, folder.0.join("link.nbt")).unwrap();
        assert_eq!(folder.scan().files, [folder.0.join("hut.nbt")]);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_once() {
        let folder = TempFolder::new(&["real/a.nbt"]);
        std::os::unix::fs::symlink(&folder.0, folder.0.join("real/loop")).unwrap();
        std::os::unix::fs::symlink(folder.0.join("real"), folder.0.join("twin")).unwrap();
        std::os::unix::fs::symlink(folder.0.join("real/a.nbt"), folder.0.join("b.nbt")).unwrap();
        let names: Vec<_> = folder
            .scan()
            .files
            .iter()
            .map(|path| path.strip_prefix(&folder.0).unwrap().to_owned())
            .collect();
        assert_eq!(names, [Path::new("b.nbt"), Path::new("real/a.nbt")]);
    }

    #[cfg(unix)]
    #[test]
    fn folders_that_are_not_utf8_stay_apart_and_lead_back_to_the_disk() {
        use std::os::unix::ffi::OsStrExt;

        let root = Path::new("/library");
        let folders = [b"A\xfe", b"A\xff"].map(|name| root.join(OsStr::from_bytes(name)));
        let mut library = Library::folder(root.to_owned(), true);
        library.update(Scan {
            files: folders.iter().map(|at| at.join("home.nbt")).collect(),
            incomplete: false,
        });
        assert_eq!(library.count().total(), 2);
        let rows: Vec<&str> = library.tree.children(None).collect();
        assert_eq!(rows.len(), 2);
        for (row, folder) in rows.into_iter().zip(folders) {
            assert_eq!(library.path(row), Some(folder));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_spells_out_a_byte_is_not_that_byte() {
        use std::os::unix::ffi::OsStrExt;

        let names: [&[u8]; 3] = [b"\xff.nbt", "\u{FFFD}FF.nbt".as_bytes(), b"FF.nbt"];
        let files = names.map(|name| Path::new("/builds").join(OsStr::from_bytes(name)));
        assert_eq!(Library::files(files.into(), true).count().total(), 3);
    }

    #[cfg(windows)]
    #[test]
    fn files_on_different_drives_stay_apart() {
        let library = |files: [&str; 2]| Library::files(files.map(PathBuf::from).into(), true);
        let apart = library([r"C:\builds\hut.nbt", r"D:\builds\hut.nbt"]);
        assert_eq!(apart.count().total(), 2);
        assert_eq!(shown(&apart), ["C:/builds", "  hut", "D:/builds", "  hut"]);
        let together = library([r"C:\hut.nbt", r"C:\old\mill.nbt"]);
        assert_eq!(shown(&together), ["old", "  mill", "hut"]);
    }

    /// APFS rejects these names, so this covers Linux only.
    #[cfg(target_os = "linux")]
    #[test]
    fn names_that_are_not_utf8_each_get_a_row() {
        use std::os::unix::ffi::OsStringExt;

        let folder = TempFolder::new(&[]);
        for byte in [0xe8, 0xe9] {
            let name = std::ffi::OsString::from_vec([b"caf".as_slice(), &[byte], b".nbt"].concat());
            std::fs::write(folder.0.join(name), []).unwrap();
        }
        let library = folder.library();
        assert_eq!(library.count().total(), 2);
        assert!(library.matches().all(|item| item.path().unwrap().is_file()));
    }

    #[test]
    fn a_stale_scan_is_ignored() {
        let mut library = Library::folder("first".into(), true);
        let (_, first) = library.begin_scan().unwrap();
        assert!(!library.is_outdated());
        assert!(library.begin_scan().is_none(), "one scan at a time");
        assert!(library.is_outdated(), "another one has to follow");
        library = Library::folder("second".into(), true);
        let (_, second) = library.begin_scan().unwrap();
        assert!(
            first.load(Ordering::Relaxed),
            "the old scan is told to stop"
        );
        assert!(!library.finish_scan(&first));
        assert!(library.finish_scan(&second));
        assert!(!library.is_outdated());
    }

    #[test]
    fn a_world_starts_near_the_origin_however_far_it_reaches() {
        let regions = [i32::MIN, 0, i32::MAX].map(|x| PathBuf::from(format!("r.{x}.{x}.mca")));
        let members: Vec<&PathBuf> = regions.iter().collect();
        assert_eq!(start(&members), Some(&regions[1]));
    }
}
