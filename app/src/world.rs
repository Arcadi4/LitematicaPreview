//! Minecraft dimension layout detection and the region streaming thread.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use litematica_preview_core::{
    PackAtlas, PreviewInfo, PreviewOptions, RegionSession, RegionSessionOptions, RegionStep,
};
use parking_lot::Mutex;

use crate::preferences::WorldSettings;
use crate::preview::{self, PackLayer};
use crate::render::context::LiveScene;
use crate::render::upload::UploadWindow;

/// One mesh chunk coordinate in the session's chunk grid.
type Coord = (i32, i32, i32);
type Column = (i32, i32);

const STEP_BUDGET: Duration = Duration::from_millis(8);
const INFO_INTERVAL: Duration = Duration::from_millis(200);
const WORLD_LAYERS: (i32, i32) = (-64, 319);
const CANCELLED: &str = "The region stream was cancelled.";

pub(crate) struct Layout {
    pub paths: Vec<PathBuf>,
    pub opened: usize,
    pub directory: PathBuf,
}

impl Layout {
    /// Centre of the opened region, used as the first streaming focus while
    /// the camera has no model to frame yet.
    pub(crate) fn opened_focus(&self) -> Option<[f32; 3]> {
        let (x, z) = region_coord(self.paths.get(self.opened)?)?;
        Some([x as f32 * 512.0 + 256.0, 64.0, z as f32 * 512.0 + 256.0])
    }
}

pub(crate) fn region_path(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("region"))
        && region_coord(path).is_some()
}

/// Some only for `<world>/region/r.<x>.<z>.mca` (case-insensitive) with at
/// least one sibling `r.<x>.<z>.mca`. This is the "Minecraft dimension"
/// pattern; a loose .mca or a renamed file stays a single-file preview.
pub(crate) fn detect(path: &Path) -> Option<Layout> {
    if !region_path(path) {
        return None;
    }
    let directory = path.parent()?;
    let mut paths: Vec<PathBuf> = fs::read_dir(directory)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            region_coord(&path)?;
            let kind = entry.file_type().ok()?;
            (kind.is_file() || (kind.is_symlink() && path.is_file())).then_some(path)
        })
        .collect();
    paths.sort_by_cached_key(|path| region_coord(path));
    if paths.len() < 2 {
        return None;
    }
    let opened = paths.iter().position(|entry| entry == path)?;
    Some(Layout {
        paths,
        opened,
        directory: directory.to_path_buf(),
    })
}

fn region_coord(path: &Path) -> Option<(i32, i32)> {
    let mut parts = path.file_name()?.to_str()?.split('.');
    if !parts.next()?.eq_ignore_ascii_case("r") {
        return None;
    }
    let x = parts.next()?.parse().ok()?;
    let z = parts.next()?.parse().ok()?;
    if !parts.next()?.eq_ignore_ascii_case("mca") || parts.next().is_some() {
        return None;
    }
    Some((x, z))
}

pub(crate) enum Event {
    Info {
        info: PreviewInfo,
        min_layer: i32,
        max_layer: i32,
        resident_bytes: usize,
    },
    Warning {
        message: String,
    },
    Failed {
        message: String,
    },
}

pub(crate) struct Streamer {
    commands: Sender<Command>,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

pub(crate) struct Start<'a> {
    pub load_id: u64,
    pub layout: Layout,
    pub settings: WorldSettings,
    pub layers: &'a [PackLayer],
    pub scene: Arc<Mutex<LiveScene>>,
    pub upload: Arc<UploadWindow>,
    pub dispatch: crate::app::Dispatch,
    pub focus: [f32; 3],
    pub forward: [f32; 3],
    pub chunk_size: u32,
    pub atlas_side: u32,
    pub thread_count: Option<u8>,
}

impl Streamer {
    pub(crate) fn start(start: Start<'_>) -> Result<Self, String> {
        let state = State {
            load_id: start.load_id,
            layout: start.layout,
            settings: start.settings.sanitized(),
            layers: start.layers.to_vec(),
            scene: start.scene,
            upload: start.upload,
            dispatch: start.dispatch,
            focus: start.focus,
            forward: start.forward,
            chunk_size: start.chunk_size,
            atlas_side: start.atlas_side,
            thread_count: start.thread_count,
        };
        let (commands, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let join = thread::Builder::new()
            .name("region-stream".into())
            .spawn(move || worker(&state, &receiver, &flag))
            .map_err(|error| format!("Could not start region streaming: {error}"))?;
        Ok(Self {
            commands,
            cancel,
            join: Some(join),
        })
    }

    pub(crate) fn set_view(&self, focus: [f32; 3], forward: [f32; 3]) {
        let _ = self.commands.send(Command::View { focus, forward });
    }

    pub(crate) fn set_settings(&self, settings: WorldSettings) {
        let _ = self.commands.send(Command::Settings(settings));
    }
}

impl Drop for Streamer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.commands.send(Command::Stop);
        let Some(join) = self.join.take() else {
            return;
        };
        // Reap off the UI thread: the worker may still be meshing a step.
        let _ = thread::Builder::new()
            .name("region-stream-reaper".into())
            .spawn(move || {
                let _ = join.join();
            });
    }
}

enum Command {
    View { focus: [f32; 3], forward: [f32; 3] },
    Settings(WorldSettings),
    Stop,
}

struct State {
    load_id: u64,
    layout: Layout,
    settings: WorldSettings,
    layers: Vec<PackLayer>,
    scene: Arc<Mutex<LiveScene>>,
    upload: Arc<UploadWindow>,
    dispatch: crate::app::Dispatch,
    focus: [f32; 3],
    forward: [f32; 3],
    chunk_size: u32,
    atlas_side: u32,
    thread_count: Option<u8>,
}

fn worker(state: &State, commands: &Receiver<Command>, cancel: &AtomicBool) {
    if let Err(message) = stream(state, commands, cancel)
        && !cancel.load(Ordering::Relaxed)
    {
        emit(state, Event::Failed { message });
    }
}

fn emit(state: &State, event: Event) {
    let load_id = state.load_id;
    let dispatch = state.dispatch.clone();
    dispatch.update(move |s, _| s.stream_event(load_id, event));
}

fn stream(state: &State, commands: &Receiver<Command>, cancel: &AtomicBool) -> Result<(), String> {
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(CANCELLED.to_string())
        } else {
            Ok(())
        }
    };
    // The pack cache and the pack resolved from it must outlive the session.
    let mut packs = preview::PackCache::new();
    let pack = packs.resolve(&state.layers, &check)?;
    // Atlas packing has no cancellation hook; it is the only phase that cannot stop early.
    let atlas = PackAtlas::build(pack, state.atlas_side.min(preview::MAX_ATLAS_SIDE))?;
    if state
        .layout
        .directory
        .parent()
        .is_some_and(|root| root.join("entities").is_dir())
    {
        emit(
            state,
            Event::Warning {
                message: "Entities stored in the dimension's entities directory are not previewed."
                    .into(),
            },
        );
    }
    let mut settings = state.settings.clone();
    let mut budget = budget_bytes(&settings);
    let options = RegionSessionOptions {
        preview: PreviewOptions {
            memory_limit_mb: None,
            chunk_size: Some(state.chunk_size as u16),
            thread_count: state.thread_count,
            speed_first: state.thread_count.is_some(),
        },
        limits: preview::stream_decode_limits(),
    };
    let mut session =
        RegionSession::open_columns(&state.layout.paths, pack, atlas, options, &check).map_err(
            |error| {
                format!(
                    "Could not open the region files in {}: {error}",
                    state.layout.directory.display()
                )
            },
        )?;
    check()?;

    let mut focus = if state.focus.iter().all(|value| value.is_finite()) {
        state.focus
    } else {
        [0.0; 3]
    };
    let mut forward = state.forward;
    let mut wanted = desired(focus, forward, settings.block_radius(), state.chunk_size);
    let mut last_base = focus_column(focus, state.chunk_size);
    let mut admission = Admission::new(state.chunk_size, wanted.nearest.len());
    let (min, max) = initial_bounds(focus, settings.block_radius());
    state.scene.lock().prepare(min, max);
    if let Some(texture) = session.take_atlas() {
        state
            .scene
            .lock()
            .upload_texture(&texture)
            .map_err(|error| error.to_string())?;
    }

    let mut last_info = Instant::now()
        .checked_sub(INFO_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut last_warning: Option<String> = None;
    let mut seen_geometry = false;
    let mut settings_dirty = false;
    let mut reconcile_due = true;
    let mut info_dirty = false;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut stop = false;
        let mut view_dirty = false;
        let idle = session.pending() == 0 && !reconcile_due && admission.complete();
        if idle {
            let received = if info_dirty {
                let wait = INFO_INTERVAL.saturating_sub(last_info.elapsed());
                commands.recv_timeout(wait).map_err(Some)
            } else {
                commands.recv().map_err(|_| None)
            };
            match received {
                Ok(command) => {
                    stop |= apply_command(
                        command,
                        &mut focus,
                        &mut forward,
                        &mut settings,
                        &mut view_dirty,
                        &mut settings_dirty,
                    );
                }
                Err(Some(std::sync::mpsc::RecvTimeoutError::Timeout)) => {
                    if maybe_info(state, &session, &mut last_info, seen_geometry) {
                        info_dirty = false;
                    }
                    continue;
                }
                Err(_) => return Ok(()),
            }
        }
        while let Ok(command) = commands.try_recv() {
            stop |= apply_command(
                command,
                &mut focus,
                &mut forward,
                &mut settings,
                &mut view_dirty,
                &mut settings_dirty,
            );
        }
        if stop {
            return Ok(());
        }
        if settings_dirty {
            budget = budget_bytes(&settings);
        }
        if settings_dirty || view_dirty {
            let base = focus_column(focus, state.chunk_size);
            if settings_dirty || base != last_base {
                wanted = desired(focus, forward, settings.block_radius(), state.chunk_size);
                admission.limit = wanted.nearest.len();
                last_base = base;
                reconcile_due = true;
            }
            settings_dirty = false;
        }
        if reconcile_due {
            admission.cursor = 0;
            session.set_requests(&[]);
            info_dirty |= admission.trim(&mut session, &state.scene, &wanted.nearest, budget);
            reconcile_due = false;
        }
        if session.pending() == 0 && !admission.complete() {
            admission.request_next(&mut session, &wanted.nearest);
        }

        let deadline = Instant::now() + STEP_BUDGET;
        while session.pending() > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            match session.step(&check) {
                Ok(RegionStep::Batch(batch)) => {
                    if let Some(coord) = batch.chunk_coord {
                        admission.loaded(coord);
                    }
                    seen_geometry = true;
                    info_dirty = true;
                    attach(state, &batch, &check)?;
                }
                Ok(RegionStep::Empty(coord)) => {
                    admission.loaded(coord);
                    info_dirty = true;
                }
                Ok(RegionStep::Idle) => break,
                Err(error) => {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    return Err(error);
                }
            }
            if resident_bytes(&session) > budget
                && (admission.limit > 1 || admission.order.len() > 1)
            {
                reconcile_due = true;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        drain_warnings(state, &mut session, &mut last_warning);
        if info_dirty && maybe_info(state, &session, &mut last_info, seen_geometry) {
            info_dirty = false;
        }
        if !seen_geometry && session.pending() == 0 && admission.complete() {
            return Err("The region files contain no visible chunks around the camera.".into());
        }
    }
}

fn apply_command(
    command: Command,
    focus: &mut [f32; 3],
    forward: &mut [f32; 3],
    settings: &mut WorldSettings,
    view_dirty: &mut bool,
    settings_dirty: &mut bool,
) -> bool {
    match command {
        Command::View {
            focus: next,
            forward: next_forward,
        } => {
            if next.iter().all(|value| value.is_finite()) {
                *view_dirty |= *focus != next;
                *focus = next;
            }
            if next_forward.iter().all(|value| value.is_finite()) {
                *view_dirty |= *forward != next_forward;
                *forward = next_forward;
            }
            false
        }
        Command::Settings(next) => {
            let next = next.sanitized();
            if next.render_distance != settings.render_distance
                || next.memory_mb != settings.memory_mb
            {
                *settings = next;
                *settings_dirty = true;
            }
            false
        }
        Command::Stop => true,
    }
}

// Empty slices also occupy the session's coordinate index and mesh table.
const ENTRY_BYTES: usize = 256;

fn resident_bytes(session: &RegionSession<'_>) -> usize {
    session
        .resident_bytes()
        .saturating_add(session.resident().len() * ENTRY_BYTES)
}

fn attach(
    state: &State,
    batch: &litematica_preview_core::MeshBatch,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let bytes = batch
        .textures
        .iter()
        .fold(batch.geometry.len(), |size, texture| {
            size.saturating_add(texture.pixels.len())
        });
    let permit = state.upload.acquire(bytes, check)?;
    check()?;
    state
        .scene
        .lock()
        .attach(batch, permit)
        .map_err(|error| error.to_string())
}

fn drain_warnings(state: &State, session: &mut RegionSession<'_>, last: &mut Option<String>) {
    for message in session.take_warnings() {
        if last.as_deref() == Some(message.as_str()) {
            continue;
        }
        *last = Some(message.clone());
        emit(state, Event::Warning { message });
    }
}

fn maybe_info(
    state: &State,
    session: &RegionSession<'_>,
    last: &mut Instant,
    seen_geometry: bool,
) -> bool {
    if last.elapsed() < INFO_INTERVAL {
        return false;
    }
    let info = session.info();
    if info.part_count == 0 && !seen_geometry {
        return false;
    }
    *last = Instant::now();
    let (min_layer, max_layer) = session.layer_range().unwrap_or(WORLD_LAYERS);
    emit(
        state,
        Event::Info {
            info,
            min_layer,
            max_layer,
            resident_bytes: resident_bytes(session),
        },
    );
    true
}

/// Both the memory limit and the cursor count horizontal columns, never Y slices.
struct Admission {
    limit: usize,
    cursor: usize,
    strip: Vec<Coord>,
    requests: Vec<Coord>,
    order: Vec<Column>,
}

impl Admission {
    fn new(chunk_size: u32, limit: usize) -> Self {
        Self {
            limit,
            cursor: 0,
            strip: vertical_strip(chunk_size),
            requests: Vec::new(),
            order: Vec::new(),
        }
    }

    fn loaded(&mut self, (x, y, z): Coord) {
        if y == self.strip[0].1 {
            self.order.push((x, z));
        }
    }

    fn trim(
        &mut self,
        session: &mut RegionSession<'_>,
        scene: &Mutex<LiveScene>,
        nearest: &[Column],
        budget: usize,
    ) -> bool {
        let excess = resident_bytes(session).saturating_sub(budget);
        if excess == 0 {
            return false;
        }
        let victims = self.evict(nearest, excess, |coord| {
            session
                .is_resident(coord)
                .then(|| session.geometry_bytes(coord) + ENTRY_BYTES)
        });
        if victims.is_empty() {
            return false;
        }
        session.release(&victims);
        scene.lock().remove_batches(&victims);
        true
    }

    fn evict(
        &mut self,
        nearest: &[Column],
        mut excess: usize,
        size: impl Fn(Coord) -> Option<usize>,
    ) -> Vec<Coord> {
        let admitted = &nearest[..self.limit];
        let wanted: HashSet<_> = admitted.iter().copied().collect();
        let mut releases = Vec::new();
        let mut drop_column = |(x, z): Column| {
            for &(_, y, _) in &self.strip {
                let coord = (x, y, z);
                if let Some(bytes) = size(coord) {
                    excess = excess.saturating_sub(bytes);
                    releases.push(coord);
                }
            }
            excess == 0
        };
        let mut removed = HashSet::new();
        let mut enough = false;
        for &column in &self.order {
            if !wanted.contains(&column) {
                removed.insert(column);
                if drop_column(column) {
                    enough = true;
                    break;
                }
            }
        }
        // Only reduce the visible radius after exhausting the off-view cache.
        while !enough && self.limit > 1 {
            self.limit -= 1;
            let column = nearest[self.limit];
            removed.insert(column);
            enough = drop_column(column);
        }
        self.order.retain(|column| !removed.contains(column));
        releases
    }

    fn complete(&self) -> bool {
        self.cursor == self.limit
    }

    fn request_next(&mut self, session: &mut RegionSession<'_>, nearest: &[Column]) {
        // Bound pending work when the camera crosses a column during a large load.
        const WINDOW: usize = 64;
        self.requests.clear();
        for &(x, z) in &nearest[self.cursor..self.limit] {
            self.cursor += 1;
            self.requests.extend(
                self.strip
                    .iter()
                    .map(|&(_, y, _)| (x, y, z))
                    .filter(|&coord| !session.is_resident(coord)),
            );
            if self.requests.len() >= WINDOW * self.strip.len() {
                break;
            }
        }
        session.set_requests(&self.requests);
    }
}

struct Desired {
    nearest: Vec<Column>,
}

fn desired(focus: [f32; 3], forward: [f32; 3], radius: f32, chunk_size: u32) -> Desired {
    let size = chunk_size.max(1) as f32;
    let (bx, bz) = focus_column(focus, chunk_size);
    let radius = ((radius / size).ceil().max(1.0)) as i32;
    let limit = (radius as f32 * size).powi(2);
    let mut near = Vec::new();
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            let coord = (bx + dx, bz + dz);
            let x = (coord.0 as f32 + 0.5) * size - focus[0];
            let z = (coord.1 as f32 + 0.5) * size - focus[2];
            let squared = x * x + z * z;
            if squared <= limit {
                let ahead = x * forward[0] + z * forward[2];
                let score = if dx == 0 && dz == 0 {
                    f32::NEG_INFINITY
                } else {
                    squared - ahead.max(0.0) * size * 2.0
                };
                near.push((coord, score));
            }
        }
    }
    near.sort_unstable_by(|(a, left), (b, right)| left.total_cmp(right).then_with(|| a.cmp(b)));
    Desired {
        nearest: near.into_iter().map(|(coord, _)| coord).collect(),
    }
}

pub(crate) fn focus_column(focus: [f32; 3], chunk_size: u32) -> Column {
    let size = chunk_size as f32;
    (
        (focus[0] / size).floor() as i32,
        (focus[2] / size).floor() as i32,
    )
}

fn vertical_strip(chunk_size: u32) -> Vec<Coord> {
    let size = chunk_size as i32;
    let bottom = WORLD_LAYERS.0.div_euclid(size);
    let top = WORLD_LAYERS.1.div_euclid(size);
    let mut strip: Vec<_> = (bottom..=top).map(|y| (0, y, 0)).collect();
    strip.sort_by_key(|&(_, y, _)| (y - 64 / size).abs());
    strip
}

pub(crate) fn initial_bounds([x, y, z]: [f32; 3], radius: f32) -> ([f32; 3], [f32; 3]) {
    let height = radius.min(64.0);
    (
        [x - radius, y - height, z - radius],
        [x + radius, y + height, z + radius],
    )
}

fn budget_bytes(settings: &WorldSettings) -> usize {
    let megabytes = settings.memory_mb.max(WorldSettings::MIN_MEMORY_MB);
    (megabytes as usize).saturating_mul(1024 * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "litematica-preview-world-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn region_file(directory: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(directory).unwrap();
        let path = directory.join(name);
        fs::write(&path, []).unwrap();
        path
    }

    #[test]
    fn detects_and_sorts_region_files() {
        let root = temp_dir("sorted");
        let region = root.join("region");
        let first = region_file(&region, "r.0.0.mca");
        let second = region_file(&region, "r.1.0.mca");
        let layout = detect(&second).expect("two region files make a layout");
        assert_eq!(layout.paths, vec![first.clone(), second.clone()]);
        assert_eq!(layout.opened, 1);
        assert_eq!(layout.directory, region);
        assert_eq!(detect(&first).expect("the sibling opens too").opened, 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_single_region_file_is_not_a_layout() {
        let root = temp_dir("single");
        let region = root.join("region");
        let only = region_file(&region, "r.0.0.mca");
        assert!(detect(&only).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_non_region_parent_is_not_a_layout() {
        let root = temp_dir("parent");
        let directory = root.join("schematics");
        let first = region_file(&directory, "r.0.0.mca");
        region_file(&directory, "r.1.0.mca");
        assert!(detect(&first).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn eviction_is_fifo_outside_the_view_then_farthest_first_inside() {
        let mut admission = Admission::new(32, 2);
        let nearest = [(0, 0), (1, 0)];
        for x in [0, 4, 3, 1] {
            admission.loaded((x, 2, 0));
        }
        let size = |(_, y, _)| matches!(y, 1 | 2).then_some(10);
        assert!(admission.evict(&nearest, 1, size).iter().all(|c| c.0 == 4));
        assert_eq!(admission.order, [(0, 0), (3, 0), (1, 0)]);
        let released = admission.evict(&nearest, 21, size);
        assert_eq!(released, [(3, 2, 0), (3, 1, 0), (1, 2, 0), (1, 1, 0)]);
        assert_eq!(admission.order, [(0, 0)]);
        assert_eq!(admission.limit, 1);
    }

    #[test]
    fn render_distance_is_independent_of_altitude() {
        let focus = [16.0, 16.0, 16.0];
        let radius = WorldSettings::default().block_radius();
        assert_eq!(radius, 8.0 * WorldSettings::COLUMN_BLOCKS as f32);
        let desired = desired(focus, [0.0, 0.0, -1.0], radius, 32);
        for y in [-1024.0, 64.0, 4096.0] {
            let other = super::desired([16.0, y, 16.0], [0.0, 0.0, -1.0], radius, 32);
            assert_eq!(other.nearest, desired.nearest);
        }
        assert!(!desired.nearest.contains(&(0, -5)));
        assert!(!desired.nearest.contains(&(0, 5)));
        let ahead = desired.nearest.iter().position(|c| *c == (0, -4)).unwrap();
        let behind = desired.nearest.iter().position(|c| *c == (0, 4)).unwrap();
        assert!(
            ahead < behind,
            "forward chunks prefetch before their mirror"
        );
    }

    #[test]
    fn every_mesh_size_covers_the_entire_world_height() {
        for size in crate::preferences::PreviewSettings::CHUNK_SIZES {
            let strip = vertical_strip(size);
            let size = size as i32;
            assert_eq!(strip[0].1, 64 / size);
            for y in -64_i32..=319 {
                assert!(strip.contains(&(0, y.div_euclid(size), 0)));
            }
        }
    }

    #[test]
    fn uppercase_names_detect() {
        let root = temp_dir("uppercase");
        let region = root.join("REGION");
        let first = region_file(&region, "R.0.0.MCA");
        region_file(&region, "r.1.0.mca");
        let layout = detect(&first).expect("case-insensitive region files detect");
        assert_eq!(layout.paths.len(), 2);
        assert_eq!(layout.opened, 0);
        let _ = fs::remove_dir_all(root);
    }
}
