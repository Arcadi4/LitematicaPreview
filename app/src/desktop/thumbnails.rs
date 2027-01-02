//! Pictures of schematics for the sidebar and the tabs.
//!
//! [`Thumbnails::want`] names what is on screen, the most important first. One worker answers in
//! two rounds: pictures already on disk for all of it, then the missing ones, drawn one by one.
//! Asking again reorders what is left without stopping the picture being drawn.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use litematica_preview_core::PreviewOptions;
use nucleation::formats::limits::DecodeLimits;
use parking_lot::{Condvar, Mutex};
use rune::wgpu;

use crate::desktop::browse_thumbnail::{
    FileVersion, THUMBNAIL_SIDE, ThumbnailCache, ThumbnailSource, store_source_thumbnail_checked,
};
use crate::desktop::preview::{self, PackCache, PreviewRequest};
use crate::desktop::source::Source;
use litematica_render::context::{RenderError, ThumbnailRenderer};

/// Sources asked for at once, and answers kept before the ones out of sight the longest are
/// dropped.
const KEPT: usize = 256;
/// Files whose fingerprints the worker remembers before it starts over.
const KNOWN: usize = 4096;

// A build past any of these gets no picture. They stop one picture after a second or two.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CELLS: usize = 32 * 1024 * 1024;
const MAX_GEOMETRY_BYTES: usize = 96 * 1024 * 1024;

/// Where the window keeps its device. Rune can only replace a device nobody holds, so the
/// worker borrows it for as long as it has something to draw.
type GpuSlot = Box<dyn Fn() -> Option<(wgpu::Device, wgpu::Queue)> + Send>;

pub(crate) struct Thumbnails {
    kept: HashMap<Source, Thumbnail>,
    /// Counts uses of thumbnails, so that no two were last seen at the same time.
    clock: u64,
    /// Counts calls to [`Self::recheck`].
    checks: u64,
    queue: Arc<Queue>,
}

struct Thumbnail {
    /// None for a source that has no picture.
    image: Option<rune::Image>,
    version: Option<FileVersion>,
    /// The [`Thumbnails::checks`] it was compared with the file in.
    check: u64,
    seen: u64,
}

/// What the worker found out about one source.
pub(crate) struct Answer {
    source: Source,
    check: u64,
    found: Found,
}

enum Found {
    /// The file is still the version the viewer has.
    Same,
    Picture(FileVersion, Vec<u8>),
    /// No picture until the file changes, or without a version, until the next look at it.
    Nothing(Option<FileVersion>),
}

impl Thumbnails {
    pub(crate) fn new() -> Self {
        Self {
            kept: HashMap::new(),
            clock: 0,
            checks: 0,
            queue: Arc::default(),
        }
    }

    /// Starts the worker. It calls `deliver` from its own thread with what belongs in
    /// [`Self::finish`].
    pub(crate) fn start(
        &self,
        gpu: GpuSlot,
        packs: PackCache,
        cache_dir: PathBuf,
        deliver: impl Fn(Answer) + Send + 'static,
    ) {
        let queue = Arc::clone(&self.queue);
        std::thread::Builder::new()
            .name("thumbnails".into())
            .spawn(move || {
                let Ok(cache) = ThumbnailCache::from_path(cache_dir) else {
                    return;
                };
                Worker {
                    queue,
                    gpu,
                    packs,
                    cache,
                    known: HashMap::new(),
                    renderer: None,
                }
                .run(deliver);
            })
            .expect("Unable to start the thumbnail worker");
    }

    /// Draws on the device that is now in the slot, also what failed on the last one.
    pub(crate) fn gpu_changed(&mut self) {
        self.kept.retain(|_, kept| kept.image.is_some());
        self.queue.state.lock().has_gpu = true;
        self.queue.wake.notify_one();
    }

    pub(crate) fn get(&self, source: &Source) -> Option<&rune::Image> {
        self.kept.get(source)?.image.as_ref()
    }

    /// Asks for pictures of the first [`KEPT`] of `sources` in place of what was asked for
    /// before. While `paused`, only pictures already on disk arrive.
    pub(crate) fn want<'a>(&mut self, sources: impl Iterator<Item = &'a Source>, paused: bool) {
        let mut asked = HashSet::new();
        let mut wanted = Vec::new();
        let sources = sources.filter(|source| has_picture(source) && asked.insert(*source));
        for source in sources.take(KEPT) {
            let mut held = None;
            if let Some(kept) = self.kept.get_mut(source) {
                self.clock += 1;
                kept.seen = self.clock;
                if kept.check == self.checks {
                    continue;
                }
                held = kept.version;
            }
            wanted.push(Wanted {
                source: source.clone(),
                check: self.checks,
                held,
                missed: false,
            });
        }
        if self.kept.len() > KEPT {
            let mut seen: Vec<u64> = self.kept.values().map(|kept| kept.seen).collect();
            let spare = seen.len() - KEPT;
            let oldest = *seen.select_nth_unstable(spare).1;
            self.kept.retain(|_, kept| kept.seen >= oldest);
        }
        self.queue.replace(wanted, paused);
    }

    /// Compares every file with its picture the next time it is wanted.
    pub(crate) fn recheck(&mut self) {
        self.checks += 1;
    }

    /// Takes an answer from the worker. True when it changes what is drawn.
    pub(crate) fn finish(&mut self, answer: Answer, images: &rune::ImageCache) -> bool {
        let Answer {
            source,
            check,
            found,
        } = answer;
        let (image, version) = match found {
            Found::Same => {
                if let Some(kept) = self.kept.get_mut(&source) {
                    kept.check = check;
                }
                return false;
            }
            Found::Picture(version, png) => {
                (Some(images.load(Arc::<[u8]>::from(png))), Some(version))
            }
            Found::Nothing(version) => (None, version),
        };
        let has_image = image.is_some();
        self.clock += 1;
        let before = self.kept.insert(
            source,
            Thumbnail {
                image,
                version,
                check,
                seen: self.clock,
            },
        );
        has_image || before.is_some_and(|before| before.image.is_some())
    }

    /// What the worker has yet to answer, in order.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> Vec<Source> {
        let state = self.queue.state.lock();
        state
            .wanted
            .iter()
            .map(|next| next.source.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn has_answer(&self, source: &Source) -> bool {
        self.kept.contains_key(source)
    }
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        self.queue.stopped.store(true, Ordering::Release);
        // Taking the lock keeps the worker from falling asleep between its check and this wake.
        drop(self.queue.state.lock());
        self.queue.wake.notify_one();
    }
}

/// Regions are parts of whole worlds, which have an icon instead.
fn has_picture(source: &Source) -> bool {
    match source {
        Source::File(path) => !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mca")),
        Source::Demo(_) => true,
        Source::Woodlands(..) => false,
    }
}

#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    wake: Condvar,
    paused: AtomicBool,
    stopped: AtomicBool,
}

#[derive(Default)]
struct State {
    wanted: Vec<Wanted>,
    has_gpu: bool,
}

#[derive(Clone)]
struct Wanted {
    source: Source,
    /// The [`Thumbnails::checks`] it was asked in. An answer from an earlier one may be about
    /// an older file.
    check: u64,
    /// The version the viewer has an answer for.
    held: Option<FileVersion>,
    /// Whether it has to be drawn, because no picture is on disk.
    missed: bool,
}

impl Wanted {
    fn request(&self) -> (&Source, u64) {
        (&self.source, self.check)
    }
}

enum Task {
    Look(Wanted),
    Draw(Wanted),
}

impl Queue {
    fn replace(&self, mut wanted: Vec<Wanted>, paused: bool) {
        let mut state = self.state.lock();
        let old = std::mem::take(&mut state.wanted);
        let missed: HashSet<_> = (old.iter().filter(|old| old.missed))
            .map(Wanted::request)
            .collect();
        for next in &mut wanted {
            next.missed = missed.contains(&next.request());
        }
        state.wanted = wanted;
        self.paused.store(paused, Ordering::Release);
        drop(state);
        self.wake.notify_one();
    }

    /// Something to do, or None once the viewer is gone. Without `wait`, also None when there
    /// is nothing to do yet.
    fn next(&self, wait: bool) -> Option<Task> {
        let mut state = self.state.lock();
        loop {
            if self.stopped.load(Ordering::Acquire) {
                return None;
            }
            if let Some(next) = state.wanted.iter().find(|next| !next.missed) {
                return Some(Task::Look(next.clone()));
            }
            if state.has_gpu
                && !self.paused.load(Ordering::Acquire)
                && let Some(next) = state.wanted.first()
            {
                return Some(Task::Draw(next.clone()));
            }
            if !wait {
                return None;
            }
            self.wake.wait(&mut state);
        }
    }

    fn mark(&self, wanted: &Wanted, missed: bool) {
        let mut state = self.state.lock();
        if let Some(next) =
            (state.wanted.iter_mut()).find(|next| next.request() == wanted.request())
        {
            next.missed = missed;
        }
    }

    fn done(&self, wanted: &Wanted) {
        self.state
            .lock()
            .wanted
            .retain(|next| next.request() != wanted.request());
    }

    /// Stops a drawing that is in the way of a file being opened.
    fn check(&self) -> Result<(), String> {
        match self.paused.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) {
            true => Err("Cancelled".into()),
            false => Ok(()),
        }
    }
}

/// What the worker learned about one version of a file.
struct Known {
    version: FileVersion,
    /// None when it cannot be drawn.
    content: Option<ThumbnailSource>,
}

struct Worker {
    queue: Arc<Queue>,
    gpu: GpuSlot,
    packs: PackCache,
    cache: ThumbnailCache,
    known: HashMap<Source, Known>,
    renderer: Option<(wgpu::Device, ThumbnailRenderer)>,
}

impl Worker {
    fn run(mut self, deliver: impl Fn(Answer)) {
        loop {
            let ready = self.queue.next(false).or_else(|| {
                self.renderer = None;
                self.queue.next(true)
            });
            let Some(task) = ready else {
                return;
            };
            let (wanted, found) = match task {
                Task::Look(wanted) => {
                    let found = self.look(&wanted);
                    if found.is_none() {
                        self.queue.mark(&wanted, true);
                    }
                    (wanted, found)
                }
                Task::Draw(wanted) => {
                    let found = self.draw(&wanted);
                    (wanted, found)
                }
            };
            if let Some(found) = found {
                self.queue.done(&wanted);
                deliver(Answer {
                    source: wanted.source,
                    check: wanted.check,
                    found,
                });
            }
        }
    }

    /// None when the picture has to be drawn.
    fn look(&mut self, wanted: &Wanted) -> Option<Found> {
        let source = &wanted.source;
        let Ok(Some(version)) = source.version() else {
            return Some(Found::Nothing(None));
        };
        if wanted.held == Some(version) {
            return Some(Found::Same);
        }
        if (self.known.get(source)).is_none_or(|known| known.version != version) {
            let known = if version.size() > MAX_FILE_BYTES {
                Known {
                    version,
                    content: None,
                }
            } else {
                match ThumbnailSource::open(source.clone()) {
                    Ok(Some(content)) => Known {
                        version: content.version(),
                        content: Some(content),
                    },
                    Ok(None) => return Some(Found::Nothing(None)),
                    Err(_) => Known {
                        version,
                        content: None,
                    },
                }
            };
            if self.known.len() >= KNOWN {
                self.known.clear();
            }
            self.known.insert(source.clone(), known);
        }
        let known = &self.known[source];
        let Some(content) = &known.content else {
            return Some(Found::Nothing(Some(known.version)));
        };
        let png = self.cache.lookup(content.key())?;
        Some(Found::Picture(known.version, png))
    }

    /// None when it was interrupted, has no device, or the file has to be looked at again.
    fn draw(&mut self, wanted: &Wanted) -> Option<Found> {
        let source = &wanted.source;
        let Some((device, queue)) = (self.gpu)() else {
            self.renderer = None;
            let mut state = self.queue.state.lock();
            state.has_gpu = (self.gpu)().is_some();
            return None;
        };
        let version = source.version().ok().flatten();
        let known = (self.known.get_mut(source)).filter(|known| Some(known.version) == version);
        let Some((known, content)) = known.and_then(|known| {
            let content = known.content.clone()?;
            Some((known, content))
        }) else {
            self.queue.mark(wanted, false);
            return None;
        };
        if (self.renderer.as_ref()).is_none_or(|(drawn_on, _)| *drawn_on != device) {
            let renderer = ThumbnailRenderer::from_device(&device, &queue);
            self.renderer = Some((device, renderer));
        }
        let (_, renderer) = self.renderer.as_mut()?;
        let check = || self.queue.check();
        let gpu_failed = Cell::new(false);
        let png = catch_unwind(AssertUnwindSafe(|| {
            picture(source, renderer, &self.packs, &gpu_failed, check)
        }));
        let Ok(png) = png else {
            self.renderer = None;
            known.content = None;
            return Some(Found::Nothing(Some(known.version)));
        };
        renderer.reset();
        match png {
            Ok(png) => match store_source_thumbnail_checked(&self.cache, &content, &png, check) {
                Ok(false) => {
                    self.queue.mark(wanted, false);
                    None
                }
                // A picture that cannot be saved can still be shown.
                Ok(true) | Err(_) => Some(Found::Picture(known.version, png)),
            },
            Err(_) if check().is_err() => None,
            Err(_) if gpu_failed.get() => Some(Found::Nothing(None)),
            Err(_) => {
                known.content = None;
                Some(Found::Nothing(Some(known.version)))
            }
        }
    }
}

fn picture(
    source: &Source,
    renderer: &mut ThumbnailRenderer,
    packs: &PackCache,
    gpu_failed: &Cell<bool>,
    check: impl Fn() -> Result<(), String> + Copy,
) -> Result<Vec<u8>, String> {
    let request = PreviewRequest {
        source,
        layers: &[],
        options: PreviewOptions {
            chunk_size: Some(32),
            ..PreviewOptions::default()
        },
        limits: DecodeLimits {
            max_input_bytes: MAX_FILE_BYTES as usize,
            max_volume: MAX_CELLS,
            ..preview::decode_limits()
        },
        max_texture_side: renderer.max_texture_side(),
        solid: false,
        rules: None,
    };
    let failed = |error: RenderError| {
        gpu_failed.set(true);
        error.to_string()
    };
    renderer.reset();
    let renderer = RefCell::new(renderer);
    let mut geometry = 0;
    let metadata = preview::decode(
        request,
        packs,
        check,
        |min, max| {
            renderer.borrow_mut().prepare(min, max);
            Ok(())
        },
        |_, _| Ok(()),
        |batch| {
            geometry += batch.geometry.len();
            if geometry > MAX_GEOMETRY_BYTES {
                return Err(t!("thumbnails.build_too_large").into());
            }
            (renderer.borrow_mut())
                .attach_checked(&batch, check)
                .map_err(failed)
        },
        |_, _, _| (),
    )?;
    let renderer = renderer.into_inner();
    renderer.finish(&metadata.info());
    renderer
        .begin_capture_checked(THUMBNAIL_SIDE, check)
        .and_then(|capture| capture.finish())
        .map_err(failed)?
        .png_bytes()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::*;

    /// Thumbnails with their worker, and a folder for files and the cache.
    struct Bench {
        thumbnails: Thumbnails,
        gpu: Arc<Mutex<Option<(wgpu::Device, wgpu::Queue)>>>,
        answers: Receiver<Answer>,
        images: rune::ImageCache,
        root: PathBuf,
    }

    impl Bench {
        /// Without a device in the slot.
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "litematica-preview-pictures-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let (send, answers) = channel();
            let thumbnails = Thumbnails::new();
            let gpu = Arc::new(Mutex::new(None));
            let slot = Arc::clone(&gpu);
            thumbnails.start(
                Box::new(move || slot.lock().clone()),
                PackCache::new(),
                root.join("cache"),
                move |answer| {
                    let _ = send.send(answer);
                },
            );
            Self {
                thumbnails,
                gpu,
                answers,
                images: rune::ImageCache::new(Arc::new(|| ())),
                root,
            }
        }

        fn install(&mut self, gpu: &rune::Gpu) {
            *self.gpu.lock() = Some((gpu.device.clone(), gpu.queue.clone()));
            self.thumbnails.gpu_changed();
        }

        fn copy(&self, fixture: &str, name: &str) -> Source {
            let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures");
            let path = self.root.join(name);
            std::fs::copy(fixtures.join(fixture), &path).unwrap();
            path.into()
        }

        /// The next answer, by name and whether it is a picture.
        fn answer(&mut self) -> (String, bool) {
            let answer = (self.answers)
                .recv_timeout(Duration::from_secs(60))
                .expect("the worker answers");
            let source = answer.source.clone();
            self.thumbnails.finish(answer, &self.images);
            (source.title(), self.thumbnails.get(&source).is_some())
        }

        fn is_idle(&self) -> bool {
            (self.answers)
                .recv_timeout(Duration::from_millis(50))
                .is_err()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn answer(source: &Source, check: u64) -> Answer {
        Answer {
            source: source.clone(),
            check,
            found: Found::Nothing(None),
        }
    }

    /// The text of a structure with two blocks, declared to be this big.
    fn structure(size: &str) -> String {
        let text = include_str!("../../../fixtures/formats/Structure.snbt");
        assert!(text.contains("size:[4,2,2]"));
        text.replace("size:[4,2,2]", &format!("size:{size}"))
    }

    #[test]
    fn saved_pictures_come_before_drawn_ones_and_the_order_can_change() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut bench = Bench::new();
        let saved = bench.copy("formats/Structure.nbt", "saved.nbt");
        bench.thumbnails.want([&saved].into_iter(), false);
        assert!(bench.is_idle(), "there is no device yet");
        bench.install(&gpu);
        assert_eq!(bench.answer(), ("saved".into(), true));

        let twin = bench.copy("formats/Structure.nbt", "twin.nbt");
        let first = bench.copy("formats/Sponge.schem", "first.schem");
        let second = bench.copy("formats/Classic.schematic", "second.schematic");
        // A file is loading, so nothing is drawn.
        bench
            .thumbnails
            .want([&first, &second, &twin].into_iter(), true);
        assert_eq!(bench.answer(), ("twin".into(), true));
        assert!(bench.is_idle());

        bench.thumbnails.want([&second, &first].into_iter(), false);
        assert_eq!(bench.answer(), ("second".into(), true));
        assert_eq!(bench.answer(), ("first".into(), true));
        bench
            .thumbnails
            .want([&second, &first, &twin].into_iter(), false);
        assert!(bench.is_idle(), "nothing is asked for twice");

        // The device was released, and nothing says so until the next picture.
        *bench.gpu.lock() = None;
        let third = bench.copy("formats/Bedrock.mcstructure", "third.mcstructure");
        bench.thumbnails.want([&third].into_iter(), false);
        assert!(bench.is_idle());
        bench.install(&gpu);
        assert_eq!(bench.answer(), ("third".into(), true));
    }

    #[test]
    fn worlds_and_big_or_broken_builds_get_no_picture_and_hold_nothing_up() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut bench = Bench::new();
        bench.install(&gpu);
        let write = |name: &str, bytes: &[u8]| {
            let path = bench.root.join(name);
            std::fs::write(&path, bytes).unwrap();
            Source::from(path)
        };
        let region = write("r.0.0.mca", &[0; 8192]);
        let heavy = write("heavy.nbt", &vec![0; MAX_FILE_BYTES as usize + 1]);
        let wide = write("wide.snbt", structure("[512,512,512]").as_bytes());
        let broken = write("broken.schem", b"not a schematic");
        let small = write("small.snbt", structure("[8,8,8]").as_bytes());
        let all = [&region, &heavy, &wide, &broken, &small];

        bench.thumbnails.want(all.into_iter(), false);
        let answers: Vec<_> = (0..4).map(|_| bench.answer()).collect();
        assert_eq!(
            answers,
            [
                ("heavy".into(), false),
                ("wide".into(), false),
                ("broken".into(), false),
                ("small".into(), true)
            ]
        );
        bench.thumbnails.want(all.into_iter(), false);
        assert!(bench.is_idle(), "a failure is remembered");
    }

    #[test]
    fn a_changed_file_gets_a_new_picture_after_a_recheck() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut bench = Bench::new();
        bench.install(&gpu);
        let path = bench.root.join("build.nbt");
        std::fs::write(&path, b"not yet a schematic").unwrap();
        let source = Source::from(path);
        let want = |bench: &mut Bench| {
            bench.thumbnails.recheck();
            bench.thumbnails.want([&source].into_iter(), false);
            bench.answer().1
        };
        assert!(!want(&mut bench));
        bench.copy("formats/Structure.nbt", "build.nbt");
        assert!(want(&mut bench));
        let version = bench.thumbnails.kept[&source].version;
        assert!(want(&mut bench), "an unchanged file keeps its picture");
        assert!(bench.thumbnails.kept[&source].version == version);
        std::fs::remove_file(bench.root.join("build.nbt")).unwrap();
        assert!(!want(&mut bench));
    }

    #[test]
    fn an_answer_from_before_a_recheck_does_not_settle_it() {
        let mut thumbnails = Thumbnails::new();
        let images = rune::ImageCache::new(Arc::new(|| ()));
        let source = Source::from(PathBuf::from("build.nbt"));
        thumbnails.want([&source].into_iter(), false);
        let Some(Task::Look(early)) = thumbnails.queue.next(false) else {
            panic!("the worker has something to look at");
        };
        thumbnails.queue.mark(&early, true);

        thumbnails.recheck();
        thumbnails.want([&source].into_iter(), false);
        thumbnails.queue.done(&early);
        thumbnails.finish(answer(&source, early.check), &images);
        assert!(thumbnails.waiting().contains(&source));
        let Some(Task::Look(late)) = thumbnails.queue.next(false) else {
            panic!("the file is looked at again before anything is drawn");
        };

        thumbnails.queue.done(&late);
        thumbnails.finish(answer(&source, late.check), &images);
        thumbnails.want([&source].into_iter(), false);
        assert!(thumbnails.waiting().is_empty());
    }

    #[test]
    fn more_tabs_than_fit_leave_room_for_what_is_on_screen() {
        let mut thumbnails = Thumbnails::new();
        let images = rune::ImageCache::new(Arc::new(|| ()));
        let sources: Vec<Source> = (0..KEPT * 3)
            .map(|n| PathBuf::from(format!("{n}.nbt")).into())
            .collect();
        let (rows, tabs) = sources.split_at(20);
        for rows in [&rows[..10], &rows[10..]] {
            let wanted = || rows.iter().chain(tabs);
            thumbnails.want(wanted(), false);
            assert_eq!(thumbnails.waiting()[..rows.len()], *rows);
            for source in thumbnails.waiting() {
                thumbnails.finish(answer(&source, 0), &images);
            }
            thumbnails.want(wanted(), false);
            assert!(
                thumbnails.waiting().is_empty(),
                "nothing is dropped and redone"
            );
            assert_eq!(thumbnails.kept.len(), KEPT);
            assert!(rows.iter().all(|row| thumbnails.kept.contains_key(row)));
        }
    }

    #[test]
    fn the_answers_out_of_sight_the_longest_are_dropped() {
        let mut thumbnails = Thumbnails::new();
        let images = rune::ImageCache::new(Arc::new(|| ()));
        let sources: Vec<Source> = (0..KEPT + 40)
            .map(|n| PathBuf::from(format!("{n}.nbt")).into())
            .collect();
        // The first one stays on screen while the others scroll by.
        for screen in sources[1..].chunks(20) {
            let screen = || sources[..1].iter().chain(screen);
            thumbnails.want(screen(), false);
            for source in screen() {
                thumbnails.finish(answer(source, 0), &images);
            }
        }
        thumbnails.want([].into_iter(), false);
        assert!(thumbnails.kept.contains_key(&sources[0]));
        assert!(!thumbnails.kept.contains_key(&sources[1]));
        assert!(thumbnails.kept.contains_key(sources.last().unwrap()));
        assert_eq!(thumbnails.kept.len(), KEPT);
    }
}
