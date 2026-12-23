use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rune::{Drag, Key, KeyEvent, Live, Phase, Tx, Waker, WheelEvent, wgpu};

use crate::browse::{self, BrowseSelection};
use crate::browse_thumbnail::{FileVersion, ThumbnailCache, ThumbnailSource, file_version};
use crate::loader::Loader;
use crate::preferences::{Action, Preferences};
use crate::preview::{self, Metadata, PreviewRequest};
use crate::render::camera::Camera;
use crate::render::capture::CaptureJob;
use crate::render::context::{LiveScene, ThumbnailRenderer};
use crate::section::{self, Bounds, Edge, LayerRange};
use crate::texture_packs::{TexturePack, TexturePackLibrary};
use crate::world::{self, Event};
use crate::{formats, preferences_ui, preview_image, resources, update};

pub(crate) const VIEWPORT: &str = "schematic-viewport";
/// Siblings on each side of the selection whose thumbnails are rendered.
const THUMBNAIL_RADIUS: usize = 4;
/// Thumbnails kept resident; past it the ones farthest from the selection are dropped.
const RESIDENT_THUMBNAILS: usize = 64;
/// The sibling indices whose thumbnails are rendered: [`THUMBNAIL_RADIUS`] either side of
/// `index`, shifted in at either end so the window keeps its width while the list is longer.
fn thumbnail_range(len: usize, index: usize) -> Range<usize> {
    let span = (THUMBNAIL_RADIUS * 2 + 1).min(len);
    let start = index.saturating_sub(THUMBNAIL_RADIUS).min(len - span);
    start..start + span
}
/// Seconds a notice toast stays up before it dismisses itself.
const NOTICE_SECONDS: f64 = 5.0;
/// Minimum interval between camera updates sent to the region worker.
const STREAM_VIEW_INTERVAL: f64 = 1.0 / 30.0;
const STREAM_VIEW_BLOCKS: f64 = 8.0;
pub(crate) const ZOOM_STEP: f32 = 0.88;

type Handler = Box<dyn FnOnce(&mut App, &mut Tx) -> bool + Send>;

#[derive(Clone, Copy)]
struct StreamView {
    at: f64,
    focus: [f64; 3],
    eye: [f64; 3],
    forward: [f32; 3],
    aspect: f32,
    span: f32,
    orthographic: bool,
}

impl StreamView {
    fn new(camera: &Camera, at: f64) -> Self {
        Self {
            at,
            focus: camera.focus(),
            eye: camera.eye64(),
            forward: camera.forward(),
            aspect: camera.aspect(),
            span: camera.span(),
            orthographic: camera.is_orthographic(),
        }
    }

    fn request(self, camera: &Camera) -> world::View {
        world::View {
            focus: self.focus,
            eye: self.eye,
            forward: self.forward,
            frustum: camera.frustum(),
        }
    }

    fn changed(self, next: Self) -> bool {
        let dx = next.focus[0] - self.focus[0];
        let dz = next.focus[2] - self.focus[2];
        world::focus_column(next.focus) != world::focus_column(self.focus)
            || dx * dx + dz * dz >= STREAM_VIEW_BLOCKS * STREAM_VIEW_BLOCKS
            || self
                .eye
                .iter()
                .zip(next.eye)
                .any(|(a, b)| (a - b).abs() >= STREAM_VIEW_BLOCKS)
            || crate::render::math::dot3(self.forward, next.forward) < 5.0_f32.to_radians().cos()
            || self.aspect != next.aspect
            || self.span != next.span
            || self.orthographic != next.orthographic
    }
}

#[derive(Clone, PartialEq, Eq)]
enum CacheKey {
    File(PathBuf),
    World(PathBuf),
}

impl CacheKey {
    fn for_path(path: &Path, streaming: bool) -> Self {
        if streaming && world::region_path(path) {
            Self::World(path.parent().unwrap().to_owned())
        } else {
            Self::File(path.to_owned())
        }
    }

    fn version(&self) -> Result<FileVersion, String> {
        match self {
            Self::File(path) => source_version(path),
            Self::World(directory) => world::source_version(directory),
        }
    }
}

fn source_version(path: &Path) -> Result<FileVersion, String> {
    file_version(path)
        .map_err(|error| format!("Unable to inspect {}: {error}", path.display()))?
        .ok_or_else(|| format!("{} was not found.", path.display()))
}

struct ParkedPreview {
    key: CacheKey,
    source: Option<FileVersion>,
    noticed: Option<Option<FileVersion>>,
    scene: Arc<Mutex<LiveScene>>,
    preview: Preview,
    streamer: Option<world::Streamer>,
    load_id: u64,
    loading: bool,
    visible: bool,
    started: Option<Instant>,
    cost: Duration,
    priority: f64,
    warning: Option<String>,
    bytes: usize,
}

impl ParkedPreview {
    fn reprice(&mut self, inflation: f64) {
        const MIB: usize = 1 << 20;
        let size = self.bytes.max(MIB) as f64 / MIB as f64;
        self.priority = inflation + self.cost.as_secs_f64() / size;
    }
}

/// Everything the window owns on Rune's GPU device, shared with the compositor so a device
/// release drops it before Rune makes a replacement device.
#[derive(Default)]
pub(crate) struct GpuResources {
    handles: Option<(wgpu::Device, wgpu::Queue)>,
    factory: Option<LiveScene>,
    scene: Option<Arc<Mutex<LiveScene>>>,
    parked: VecDeque<ParkedPreview>,
    inflation: f64,
}

impl GpuResources {
    pub(crate) fn install(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        factory: LiveScene,
    ) {
        self.handles = Some((device.clone(), queue.clone()));
        self.factory = Some(factory);
        self.scene = None;
        self.parked.clear();
        self.inflation = 0.0;
    }

    fn take_parked(&mut self, key: &CacheKey) -> Option<ParkedPreview> {
        let index = self.parked.iter().position(|entry| entry.key == *key)?;
        self.parked.remove(index)
    }

    fn park(&mut self, mut entry: ParkedPreview) {
        entry.reprice(self.inflation);
        self.parked.push_back(entry);
        self.trim_parked();
    }

    /// Drops a load that finishes in the background. False once it belongs to the active tab.
    fn discard_loading(&mut self, load_id: u64) -> bool {
        self.parked
            .iter()
            .position(|entry| entry.loading && entry.load_id == load_id)
            .and_then(|index| self.parked.remove(index))
            .is_some()
    }

    fn trim_parked(&mut self) {
        let budget = crate::memory::parked_budget();
        self.parked
            .retain(|entry| entry.loading || entry.bytes <= budget);
        let mut bytes: u64 = self.parked.iter().map(|entry| entry.bytes as u64).sum();
        while bytes > budget as u64 {
            let (index, _) = self
                .parked
                .iter()
                .enumerate()
                .filter(|(_, entry)| !entry.loading)
                .min_by(|(_, a), (_, b)| a.priority.total_cmp(&b.priority))
                .unwrap();
            let evicted = self.parked.remove(index).unwrap();
            self.inflation = evicted.priority;
            bytes -= evicted.bytes as u64;
        }
    }

    pub(crate) fn device_queue(&self) -> Option<(wgpu::Device, wgpu::Queue)> {
        self.handles.clone()
    }

    pub(crate) fn factory(&self) -> Option<&LiveScene> {
        self.factory.as_ref()
    }

    pub(crate) fn factory_mut(&mut self) -> Option<&mut LiveScene> {
        self.factory.as_mut()
    }

    pub(crate) fn scene(&self) -> Option<Arc<Mutex<LiveScene>>> {
        self.scene.clone()
    }

    pub(crate) fn set_scene(&mut self, scene: Option<Arc<Mutex<LiveScene>>>) {
        self.scene = scene;
    }
}

#[derive(Clone)]
pub(crate) struct Dispatch {
    send: Sender<Handler>,
    wake: Waker,
}

impl Dispatch {
    pub(crate) fn update(&self, f: impl FnOnce(&mut App, &mut Tx) -> bool + Send + 'static) {
        if self.send.send(Box::new(f)).is_ok() {
            (self.wake)();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Viewer,
    Preferences,
    TexturePacks,
}

pub(crate) struct Tab {
    pub id: u64,
    pub tab_token: String,
    pub path: PathBuf,
    pub camera: Camera,
    pub interacted: bool,
    /// Whether the first preview payload has framed this tab.
    pub loaded: bool,
    /// Inclusive source block layers in the loaded schematic.
    pub layers: Option<(i32, i32)>,
    nearby: Arc<Nearby>,
    nearby_index: usize,
}

impl Tab {
    fn apply_bounds(&mut self, min: [f32; 3], max: [f32; 3]) {
        if self.interacted {
            self.camera.update_model_bounds(min, max);
        } else {
            self.camera.set_model_bounds(min, max);
        }
    }

    fn finish_file(&mut self, metadata: &Metadata) {
        self.loaded = true;
        self.layers = Some((metadata.min_layer, metadata.max_layer));
        let bounds = Bounds {
            min: metadata.min_layer,
            max: metadata.max_layer,
        };
        let section = self.camera.section().unwrap_or_else(|| bounds.all());
        self.camera.set_section(bounds.section(section));
        self.apply_bounds(metadata.min, metadata.max);
    }
}

struct Nearby {
    paths: Vec<PathBuf>,
    directory: Option<PathBuf>,
    /// Region files by directory, kept from path names alone so redraws never touch disk.
    groups: Vec<browse::RegionGroup>,
}

impl Nearby {
    fn new(paths: Vec<PathBuf>) -> Self {
        let directory = paths
            .first()
            .and_then(|path| path.parent())
            .filter(|parent| paths.iter().all(|path| path.parent() == Some(*parent)))
            .map(Path::to_path_buf);
        let groups = browse::region_groups(&paths);
        Self {
            paths,
            directory,
            groups,
        }
    }
}

#[derive(Default)]
pub(crate) enum Preview {
    #[default]
    None,
    Loading(&'static str, u64, u64),
    Ready(Metadata),
    Failed(String),
}

pub(crate) enum Capture {
    Copy,
    Save(PathBuf),
}

pub(crate) struct App {
    pub(crate) preferences: Preferences,
    pub(crate) preferences_path: PathBuf,
    pub(crate) update_mode: update::Mode,
    pub(crate) update_state: update::State,
    pub(crate) recording: Option<Action>,
    pub(crate) reset_confirming: bool,
    pub(crate) notice: Option<String>,
    pub(crate) reduced_motion: Cell<bool>,
    /// The notice on screen and the poll clock time it appeared, which starts its timeout.
    notice_shown: Option<(String, f64)>,
    pub(crate) preferences_section: preferences_ui::PreferencesSection,
    pub(crate) sidebar: rune_kit::shell::PaneState,
    /// Region group directories the user expanded; collapsed is the default.
    expanded_groups: HashSet<PathBuf>,
    pub(crate) browse_rows: Vec<browse::BrowseRow>,
    browse_direction: isize,
    pub(crate) page: Page,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: Option<u64>,
    pub(crate) preview: Preview,
    streamer: Option<world::Streamer>,
    active_key: Option<CacheKey>,
    source: Option<FileVersion>,
    pub(crate) source_changed: bool,
    /// The change last reported for this preview, so a closed notice stays closed until the
    /// next one. A version of `None` means the file is gone.
    noticed: Option<Option<FileVersion>>,
    scene_visible: bool,
    cacheable: bool,
    mesh_settings: (bool, u32),
    projections: [bool; 2],
    /// Streaming switch at the last load, so toggling it reloads the tab.
    world_enabled: bool,
    /// Last view sent to the worker.
    stream_view: Option<StreamView>,
    pub(crate) scene_size: Option<(u32, u32)>,
    pub(crate) capture: Option<Capture>,
    pub(crate) packs: Vec<TexturePack>,
    pub(crate) pack_busy: bool,
    pub(crate) choosing: bool,
    pub(crate) dropping: bool,
    pub(crate) spectator: bool,
    pub(crate) grid: bool,
    pub(crate) section_drag: Option<section::Drag>,
    pub(crate) section_hover: bool,
    /// The rail's drawn rect, read by drag handlers for a stable y mapping.
    pub(crate) section_rail: Live<[f32; 4]>,
    section_wheel_accum: f32,
    pub(crate) drag_previous: [f32; 2],
    drag_height: f64,
    pub(crate) look_previous: Option<[f32; 2]>,
    pub(crate) demos: Vec<PathBuf>,
    pub(crate) world_demo_dir: PathBuf,
    pub(crate) thumbnails: HashMap<PathBuf, rune::Image>,
    pub(crate) gpu: Arc<Mutex<GpuResources>>,
    /// Parsed texture packs shared by both loaders and every region stream.
    parsed_packs: preview::PackCache,
    loader: Loader,
    loader_job: Option<u64>,
    /// Files whose scenes outgrew the parked budget, so they are not preloaded again.
    oversized: HashMap<PathBuf, FileVersion>,
    thumbnail_loader: Loader,
    thumbnail_pending: Vec<PathBuf>,
    thumbnail_job: u64,
    images: Option<rune::ImageCache>,
    pub(crate) logo: Option<rune::Image>,
    cache_dir: PathBuf,
    pack_library: TexturePackLibrary,
    send: Sender<Handler>,
    receive: Receiver<Handler>,
    dispatch: Option<Dispatch>,
    pending_paths: Vec<PathBuf>,
    next_tab: u64,
    next_load: u64,
    load_id: u64,
    load_started: Option<Instant>,
    load_cost: Duration,
    last_poll: Option<f64>,
    movement: HashSet<Action>,
    started: bool,
    auto_check_pending: bool,
    update_choice: (bool, update::Source),
    update_epoch: u64,
}

impl App {
    pub(crate) fn new() -> Self {
        let paths = directories::BaseDirs::new();
        let data_dir = paths
            .as_ref()
            .map(|paths| paths.data_local_dir().join("dev.litematica.preview"))
            .unwrap_or_else(|| std::env::temp_dir().join("litematica-preview"));
        let cache_dir = paths
            .as_ref()
            .map(|paths| paths.cache_dir().join("dev.litematica.preview"))
            .unwrap_or_else(|| data_dir.join("cache"));
        let preferences_path = data_dir.join("preferences.json");
        let (preferences, mut notice) = match Preferences::load(&preferences_path) {
            Ok(value) => (value, None),
            Err(error) => (Preferences::default(), Some(error)),
        };
        let pack_library = TexturePackLibrary::new(data_dir.join("Texture Packs"));
        let packs = pack_library
            .state()
            .map(|state| state.packs)
            .unwrap_or_else(|error| {
                notice = Some(error);
                Vec::new()
            });
        let (send, receive) = mpsc::channel();
        let parsed_packs = preview::PackCache::new();
        let auto_check_pending = preferences.auto_update && !cfg!(debug_assertions);
        let update_choice = (preferences.auto_update, preferences.update_source);
        let world_enabled = preferences.world.enabled;
        let mesh_settings = (
            preferences.preview.chunking_enabled,
            preferences.preview.chunk_size,
        );
        Self {
            projections: [
                preferences.schematic_orthographic,
                preferences.world_orthographic,
            ],
            preferences,
            preferences_path,
            update_mode: update::Mode::current(),
            update_state: update::State::Idle,
            recording: None,
            reset_confirming: false,
            notice,
            reduced_motion: Cell::new(false),
            notice_shown: None,
            page: Page::Viewer,
            tabs: Vec::new(),
            active: None,
            preview: Preview::None,
            streamer: None,
            active_key: None,
            source: None,
            source_changed: false,
            noticed: None,
            scene_visible: false,
            cacheable: true,
            mesh_settings,
            world_enabled,
            stream_view: None,
            scene_size: None,
            preferences_section: preferences_ui::PreferencesSection::default(),
            sidebar: rune_kit::shell::PaneState::new(216.0).range(176.0, 320.0),
            expanded_groups: HashSet::new(),
            browse_rows: Vec::new(),
            browse_direction: 1,
            capture: None,
            packs,
            pack_busy: false,
            choosing: false,
            dropping: false,
            spectator: false,
            grid: false,
            section_drag: None,
            section_hover: false,
            section_rail: Live::new([0.0; 4]),
            section_wheel_accum: 0.0,
            drag_previous: [0.0; 2],
            drag_height: 0.0,
            look_previous: None,
            demos: Vec::new(),
            world_demo_dir: cache_dir.join("demos/Woodlands/region"),
            thumbnails: HashMap::new(),
            gpu: Arc::new(Mutex::new(GpuResources::default())),
            loader: Loader::new(parsed_packs.clone()),
            loader_job: None,
            oversized: HashMap::new(),
            thumbnail_loader: Loader::new(parsed_packs.clone()),
            thumbnail_pending: Vec::new(),
            thumbnail_job: 0,
            parsed_packs,
            images: None,
            logo: None,
            cache_dir,
            pack_library,
            send,
            receive,
            dispatch: None,
            next_tab: 0,
            next_load: 0,
            load_id: 0,
            load_started: None,
            load_cost: Duration::ZERO,
            last_poll: None,
            pending_paths: Vec::new(),
            movement: HashSet::new(),
            started: false,
            auto_check_pending,
            update_choice,
            update_epoch: 0,
        }
    }

    pub(crate) fn setup(&mut self, wake: Waker) {
        let images = rune::ImageCache::new(wake.clone());
        self.logo = Some(images.load(resources::APP_ICON));
        self.images = Some(images);
        self.dispatch = Some(Dispatch {
            send: self.send.clone(),
            wake,
        });
    }

    pub(crate) fn request_frame(&self) {
        if let Some(dispatch) = &self.dispatch {
            dispatch.update(|_, _| true);
        }
    }

    pub(crate) fn queue_open(&mut self, path: PathBuf) {
        self.pending_paths.push(path);
    }

    pub(crate) fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Ok(apply) = self.receive.try_recv() {
            changed |= apply(self, tx);
        }
        if !self.started && self.dispatch.is_some() {
            self.started = true;
            self.pending_paths.extend(crate::initial_paths());
            let demos_dir = self.cache_dir.join("demos/schematics");
            self.background(
                move || resources::demos(&demos_dir),
                |s, result, _| match result {
                    Ok(demos) => s.demos = demos,
                    Err(error) => s.notice = Some(error),
                },
            );
            if self.auto_check_pending && self.update_mode == update::Mode::SelfUpdate {
                self.auto_check_pending = false;
                self.check_update();
                changed = true;
            }
        }
        if self.dispatch.is_some() && !self.pending_paths.is_empty() {
            let paths = std::mem::take(&mut self.pending_paths);
            self.open_paths(paths);
            changed = true;
        }
        changed |= self.expire_notice(now, tx);
        let dt = self
            .last_poll
            .replace(now)
            .map_or(0.0, |last| (now - last).clamp(0.0, 0.1));
        tx.set_pointer_mode(if self.spectator {
            rune::PointerMode::locked()
        } else {
            rune::PointerMode::FREE
        });
        if self.spectator {
            let [dx, dy] = tx.take_raw_pointer_motion();
            if dx != 0.0 || dy != 0.0 {
                self.look_camera(dx, dy);
                changed = true;
            }
            let _ = tx.take_raw_pointer_buttons();
        }
        if self.spectator
            && (!self.movement.is_empty()
                || self.active_tab().is_some_and(|tab| tab.camera.coasting()))
        {
            use Action::*;
            let axis = |plus, minus| {
                f32::from(self.movement.contains(&plus)) - f32::from(self.movement.contains(&minus))
            };
            let (forward, right, up) = (
                axis(FlyForward, FlyBackward),
                axis(FlyRight, FlyLeft),
                axis(FlyUp, FlyDown),
            );
            if let Some(camera) = self.camera_mut() {
                camera.fly_move(forward, right, up, dt as f32);
                changed = true;
            }
            tx.wake_after(std::time::Duration::from_millis(16));
        }
        if let Some(camera) = self.active_tab_mut().map(|tab| &mut tab.camera) {
            changed |= camera.advance(now);
            if camera.is_animating() {
                tx.wake_after(std::time::Duration::from_millis(16));
            }
        }
        if self.streamer.is_some()
            && let Some(tab) = self.active_tab()
            && (tab.loaded || tab.interacted)
        {
            let camera = &tab.camera;
            let next = StreamView::new(camera, now);
            let due = match self.stream_view {
                None => true,
                Some(sent) => {
                    let changed = sent.changed(next);
                    let elapsed = now - sent.at;
                    if changed && elapsed < STREAM_VIEW_INTERVAL {
                        tx.wake_after(std::time::Duration::from_secs_f64(
                            STREAM_VIEW_INTERVAL - elapsed,
                        ));
                    }
                    changed && elapsed >= STREAM_VIEW_INTERVAL
                }
            };
            if due {
                if let Some(streamer) = &self.streamer {
                    streamer.set_view(next.request(camera));
                }
                self.stream_view = Some(next);
            }
        }
        changed
    }

    fn expire_notice(&mut self, now: f64, tx: &mut Tx) -> bool {
        let Some(notice) = &self.notice else {
            self.notice_shown = None;
            return false;
        };
        let since = match &self.notice_shown {
            Some((shown, since)) if shown == notice => *since,
            _ => {
                self.notice_shown = Some((notice.clone(), now));
                now
            }
        };
        let left = since + NOTICE_SECONDS - now;
        if left > 0.0 {
            tx.wake_after(std::time::Duration::from_secs_f64(left));
            return false;
        }
        self.notice = None;
        self.notice_shown = None;
        tx.animated();
        true
    }

    fn background<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        apply: impl FnOnce(&mut App, Result<T, String>, &mut Tx) + Send + 'static,
    ) {
        let Some(dispatch) = self.dispatch.clone() else {
            return;
        };
        if let Err(error) = std::thread::Builder::new()
            .name("preview-task".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                    .unwrap_or_else(|_| Err("The background task stopped unexpectedly.".into()));
                dispatch.update(move |s, tx| {
                    // Rune lands commits no input caused at once; these answer the user's action.
                    tx.animated();
                    apply(s, result, tx);
                    true
                });
            })
        {
            self.notice = Some(format!("Could not start the background task: {error}"));
        }
    }

    pub(crate) fn set_gpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let mut factory = LiveScene::new(device, queue);
        factory.set_lighting(self.preferences.lighting.frame());
        self.gpu.lock().install(device, queue, factory);
        self.reap_loader();
        if self.active.is_some() {
            self.begin_preview();
        }
    }

    /// Whether the viewer shows a streamed world instead of a whole schematic.
    pub(crate) fn streaming(&self) -> bool {
        self.streamer.is_some()
    }

    pub(crate) fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|tab| Some(tab.id) == self.active)
    }

    pub(crate) fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| Some(tab.id) == self.active)
    }

    pub(crate) fn camera_mut(&mut self) -> Option<&mut Camera> {
        let tab = self.active_tab_mut()?;
        tab.interacted = true;
        Some(&mut tab.camera)
    }

    fn pick(&self, point: [f32; 2]) -> Option<[f64; 3]> {
        let stream = self.streamer.as_ref()?;
        let (origin, ray) = self.active_tab()?.camera.ray(point);
        stream.pick(origin, ray)
    }

    pub(crate) fn start_drag(&mut self, point: [f32; 2], panning: bool) {
        self.drag_previous = point;
        if self.spectator || self.streamer.is_none() {
            return;
        }
        let Some(tab) = self.active_tab() else { return };
        let center = tab.camera.viewport_center();
        self.drag_height = tab.camera.focus()[1];
        if panning {
            if let Some(hit) = self.pick(point) {
                self.drag_height = hit[1];
            }
        } else if let Some(hit) = self.pick(center)
            && let Some(camera) = self.camera_mut()
        {
            camera.anchor_orbit(hit);
        }
    }

    /// Drag the active camera by a mouse delta; `panning` moves the model instead of orbiting.
    pub(crate) fn drag_camera(&mut self, dx: f32, dy: f32, panning: bool) {
        let sign = self.mouse_sign();
        let from = self.drag_previous;
        let height = self.drag_height;
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if panning && camera.is_world() {
            camera.pan_ground(from, [from[0] + dx * sign, from[1] + dy * sign], height);
            self.ground_pivot(height);
        } else if panning {
            camera.pan(dx * sign, dy * sign);
        } else {
            camera.orbit(dx * sign, dy * sign);
        }
    }

    /// Turn the active spectator camera by a mouse-look delta in pixels.
    pub(crate) fn look_camera(&mut self, dx: f32, dy: f32) {
        let sign = self.mouse_sign();
        if let Some(camera) = self.camera_mut() {
            camera.fly_look(dx * sign, dy * sign);
        }
    }

    pub(crate) fn zoom_at(&mut self, point: [f32; 2], factor: f32) {
        let hit = self.pick(point);
        let Some(camera) = self.camera_mut() else {
            return;
        };
        let height = hit.map_or(camera.focus()[1], |hit| hit[1]);
        camera.zoom_at(factor, point, hit);
        if camera.is_world() {
            self.ground_pivot(height);
        }
    }

    /// Keeps the pivot on the terrain at the view centre, where loading and shadows are centred.
    fn ground_pivot(&mut self, height: f64) {
        let Some(tab) = self.active_tab() else { return };
        let hit = self.pick(tab.camera.viewport_center());
        if let Some(camera) = self.camera_mut() {
            camera.ground_pivot(hit, height);
        }
    }

    pub(crate) fn wheel_camera(&mut self, wheel: &WheelEvent) {
        let sign = self.scroll_sign() as f32;
        if self.spectator {
            if !wheel.momentum
                && let Some(camera) = self.camera_mut()
            {
                let steps = wheel
                    .ticks
                    .unwrap_or_else(|| wheel.unrouted_dy.unwrap_or(wheel.dy) / 48.0);
                camera.adjust_speed(steps * sign);
            }
        } else {
            self.zoom_at([wheel.x, wheel.y], Camera::wheel_factor(-wheel.dy * sign));
        }
    }

    /// Wheel direction multiplier. Rune reports wheel-up as a positive delta, matching
    /// Windows scrolling: zooming in and stepping layers up.
    fn scroll_sign(&self) -> i32 {
        if self.preferences.invert_scroll {
            -1
        } else {
            1
        }
    }

    fn mouse_sign(&self) -> f32 {
        if self.preferences.invert_mouse {
            -1.0
        } else {
            1.0
        }
    }

    pub(crate) fn fit_camera(&mut self, tx: &mut Tx) {
        self.stop_flying();
        self.resolve_home(false);
        let projection = self.projection();
        let reduced = self.reduced_motion.get();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        camera.set_orthographic(projection);
        if reduced {
            camera.fit();
        } else {
            camera.animate_fit(tx.clock());
            tx.wake_after(std::time::Duration::from_millis(16));
        }
    }

    pub(crate) fn zoom_camera(&mut self, factor: f32, tx: &mut Tx) {
        self.stop_flying();
        let reduced = self.reduced_motion.get();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if reduced {
            camera.zoom(factor);
        } else {
            camera.animate_zoom(factor, tx.clock());
            tx.wake_after(std::time::Duration::from_millis(16));
        }
    }

    pub(crate) fn open_dialog(&mut self, tx: &mut Tx) {
        if self.choosing {
            return;
        }
        self.choosing = true;
        tx.open_files(
            rune::FileDialogOptions {
                title: "Open Minecraft schematics".into(),
                ..Default::default()
            }
            .filter("Minecraft schematics", formats::EXTENSIONS),
            |s: &mut App, result, _| match result {
                Ok(Some(paths)) => {
                    let many = paths.len() > 1;
                    s.background(
                        move || {
                            browse::selection_for_picked(paths)
                                .map(|selection| Some((selection, many)))
                        },
                        |s, result, tx| {
                            s.choosing = false;
                            s.apply_selection(result, tx);
                        },
                    );
                }
                Ok(None) => s.choosing = false,
                Err(error) => {
                    s.choosing = false;
                    s.notice = Some(error.to_string());
                }
            },
        );
    }

    pub(crate) fn open_folder(&mut self, tx: &mut Tx) {
        if self.choosing {
            return;
        }
        self.choosing = true;
        tx.open_folder(
            rune::FileDialogOptions {
                title: "Open schematic folder".into(),
                ..Default::default()
            },
            |s: &mut App, result, _| match result {
                Ok(Some(folder)) => s.background(
                    move || {
                        browse::selection_for_directory(&folder).map(|value| Some((value, false)))
                    },
                    |s, result, tx| {
                        s.choosing = false;
                        s.apply_selection(result, tx);
                    },
                ),
                Ok(None) => s.choosing = false,
                Err(error) => {
                    s.choosing = false;
                    s.notice = Some(error.to_string());
                }
            },
        );
    }

    pub(crate) fn open_world_demo(&mut self) {
        let region = self.world_demo_dir.clone();
        self.background(
            move || {
                let path = resources::world_demo(&region, false)?;
                browse::selection_for_picked(vec![path]).map(|value| Some((value, false)))
            },
            |s, result, tx| s.apply_selection(result, tx),
        );
    }

    pub(crate) fn open_paths(&mut self, paths: Vec<PathBuf>) {
        self.background(
            move || {
                if paths.len() == 1 && paths[0].is_dir() {
                    return browse::selection_for_directory(&paths[0])
                        .map(|value| Some((value, false)));
                }
                let paths: Vec<_> = paths
                    .into_iter()
                    .filter(|path| formats::is_supported_path(path) && path.is_file())
                    .collect();
                if paths.is_empty() {
                    return Err("Choose a supported schematic file.".into());
                }
                let many = paths.len() > 1;
                browse::selection_for_picked(paths).map(|value| Some((value, many)))
            },
            |s, result, tx| s.apply_selection(result, tx),
        );
    }

    fn apply_selection(
        &mut self,
        result: Result<Option<(BrowseSelection, bool)>, String>,
        tx: &mut Tx,
    ) {
        let (selection, many) = match result {
            Ok(Some(value)) => value,
            Ok(None) => return,
            Err(error) => {
                self.notice = Some(error);
                return;
            }
        };
        let nearby = Arc::new(Nearby::new(selection.paths));
        let mut selected = None;
        if many {
            for index in 0..nearby.paths.len() {
                let id = self.add_tab(index, Arc::clone(&nearby));
                if index == selection.index {
                    selected = Some(id);
                }
            }
        }
        let id = selected.unwrap_or_else(|| self.add_tab(selection.index, nearby));
        self.activate(id, tx);
    }

    fn new_camera(&self) -> Camera {
        let mut camera = Camera::new();
        camera.set_orthographic(self.preferences.schematic_orthographic);
        camera.set_grid(self.grid);
        camera
    }

    fn add_tab(&mut self, index: usize, nearby: Arc<Nearby>) -> u64 {
        let path = &nearby.paths[index];
        if let Some(tab) = self.tabs.iter_mut().find(|tab| &tab.path == path) {
            tab.nearby = nearby;
            tab.nearby_index = index;
            return tab.id;
        }
        let id = self.next_tab;
        self.next_tab += 1;
        let camera = self.new_camera();
        self.tabs.push(Tab {
            id,
            tab_token: id.to_string(),
            path: path.clone(),
            camera,
            interacted: false,
            loaded: false,
            layers: None,
            nearby,
            nearby_index: index,
        });
        id
    }

    pub(crate) fn activate(&mut self, id: u64, tx: &mut Tx) {
        self.page = Page::Viewer;
        if self.active != Some(id) {
            self.switch_preview(id);
        }
        self.refresh_browser();
        tx.scroll_into_view_in("tab-strip", format!("tab-{id}"));
        if let Some(key) = self.browse_selection_key() {
            tx.scroll_into_view_in("schematic-browser", key);
        }
        tx.focus(VIEWPORT, false);
    }

    pub(crate) fn close_tab(&mut self, id: u64, tx: &mut Tx) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let path = self.tabs.remove(index).path;
        let region = self.preferences.world.enabled && world::region_path(&path);
        let shared_world = region
            && self
                .tabs
                .iter()
                .any(|tab| tab.path.parent() == path.parent() && world::region_path(&tab.path));
        {
            let mut gpu = self.gpu.lock();
            if region && !shared_world {
                gpu.take_parked(&CacheKey::World(path.parent().unwrap().to_owned()));
            }
            gpu.take_parked(&CacheKey::File(path));
        }
        self.reap_loader();
        if self.active == Some(id) {
            self.cacheable &= shared_world && self.streamer.is_some();
            if let Some(next) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                self.activate(next.id, tx);
            } else {
                self.active = None;
                self.clear_parked();
                self.browse_rows.clear();
                self.begin_preview();
            }
        }
    }

    pub(crate) fn home(&mut self) {
        self.tabs.clear();
        self.clear_parked();
        self.active = None;
        self.expanded_groups.clear();
        self.browse_rows.clear();
        self.page = Page::Viewer;
        self.begin_preview();
    }

    pub(crate) fn nearby(&self) -> Option<(&[PathBuf], usize)> {
        let tab = self.active_tab()?;
        Some((&tab.nearby.paths, tab.nearby_index))
    }

    pub(crate) fn nearby_directory(&self) -> Option<&Path> {
        self.active_tab()?.nearby.directory.as_deref()
    }

    /// Region groups for the active tab when streaming is enabled, otherwise none.
    pub(crate) fn nearby_groups(&self) -> &[browse::RegionGroup] {
        if !self.preferences.world.enabled {
            return &[];
        }
        self.active_tab()
            .map_or(&[], |tab| tab.nearby.groups.as_slice())
    }

    pub(crate) fn region_group_expanded(&self, directory: &Path) -> bool {
        self.expanded_groups.contains(directory)
    }

    /// Expands or collapses a region group.
    pub(crate) fn toggle_region_group(&mut self, directory: PathBuf) {
        if !self.expanded_groups.remove(&directory) {
            self.expanded_groups.insert(directory);
        }
        self.refresh_browser();
    }

    fn refresh_browser(&mut self) {
        let groups = self.nearby_groups();
        if !groups.is_empty()
            && let Some((paths, _)) = self.nearby()
        {
            self.browse_rows = browse::layout(paths, groups, |dir| self.region_group_expanded(dir));
        } else {
            self.browse_rows.clear();
        }
    }

    /// The sidebar row to reveal for the selection: its file row when shown, or its
    /// collapsed group row.
    pub(crate) fn browse_selection_key(&self) -> Option<String> {
        let (_, index) = self.nearby()?;
        if let Some(group) = self
            .nearby_groups()
            .iter()
            .find(|group| group.members.binary_search(&index).is_ok())
            && !self.region_group_expanded(&group.directory)
        {
            return Some(browse::group_key(group));
        }
        Some(format!("browse-{index}"))
    }

    /// The sibling range whose thumbnails are rendered: [`THUMBNAIL_RADIUS`] either side of the
    /// selection, shifted in at either end instead of shrinking.
    pub(crate) fn thumbnail_window(&self) -> Option<&[PathBuf]> {
        let (paths, index) = self.nearby()?;
        Some(&paths[thumbnail_range(paths.len(), index)])
    }

    pub(crate) fn browse_at(&mut self, index: usize, tx: &mut Tx) {
        if let Some(tab) = self.active_tab()
            && index < tab.nearby.paths.len()
        {
            let id = self.add_tab(index, Arc::clone(&tab.nearby));
            self.activate(id, tx);
        }
    }

    fn browse_step(&mut self, delta: isize, tx: &mut Tx) -> bool {
        self.browse_direction = delta.signum();
        let Some((paths, index)) = self.nearby() else {
            return false;
        };
        if paths.len() <= 1 {
            return false;
        }
        if let Some(next) = index.checked_add_signed(delta)
            && next < paths.len()
        {
            self.browse_at(next, tx);
        }
        true
    }

    fn fresh_load(&mut self) -> u64 {
        self.next_load += 1;
        self.next_load
    }

    fn reap_loader(&mut self) {
        if let Some(id) = self.loader_job
            && id != self.load_id
            && !self
                .gpu
                .lock()
                .parked
                .iter()
                .any(|entry| entry.loading && entry.load_id == id)
        {
            self.loader.cancel();
            self.loader_job = None;
        }
    }

    fn clear_parked(&mut self) {
        self.gpu.lock().parked.clear();
        self.oversized.clear();
        self.reap_loader();
    }

    pub(crate) fn fail_preview(&mut self, message: String) {
        self.stop_flying();
        self.load_id = self.fresh_load();
        self.reap_loader();
        self.active_key = None;
        self.source = None;
        self.source_changed = false;
        self.scene_visible = false;
        self.streamer = None;
        self.stream_view = None;
        self.gpu.lock().set_scene(None);
        self.preview = Preview::Failed(message);
        self.request_frame();
    }

    fn park_preview(&mut self) {
        if !self.cacheable || self.active.is_none() {
            return;
        }
        let loading = self.loader_job == Some(self.load_id);
        let bytes = match &self.preview {
            Preview::Ready(metadata) => metadata.byte_length,
            Preview::Loading(..) if loading || self.streamer.is_some() => 0,
            _ => return,
        };
        let Some(key) = self.active_key.take() else {
            return;
        };
        let mut gpu = self.gpu.lock();
        let Some(scene) = gpu.scene.take() else {
            return;
        };
        if let Some(streamer) = &self.streamer {
            streamer.set_paused(true);
        }
        let visible = scene.lock().has_visible_batch();
        gpu.park(ParkedPreview {
            key,
            source: self.source.take(),
            // A notice left open comes back with its preview.
            noticed: self.noticed.take().filter(|_| !self.source_changed),
            load_id: self.load_id,
            loading,
            visible,
            started: self.load_started,
            cost: self.load_cost,
            priority: 0.0,
            warning: None,
            scene,
            preview: std::mem::take(&mut self.preview),
            streamer: self.streamer.take(),
            bytes,
        });
    }

    fn switch_preview(&mut self, id: u64) {
        self.stop_flying();
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let key = CacheKey::for_path(&tab.path, self.preferences.world.enabled);
        if self.streamer.is_some() && self.active_key.as_ref() == Some(&key) {
            self.active = Some(id);
            self.reset_preview_view();
            self.focus_world();
            self.check_source();
            return;
        }
        let cached = {
            let mut gpu = self.gpu.lock();
            gpu.take_parked(&key).or_else(|| match key {
                CacheKey::World(_) => gpu.take_parked(&CacheKey::File(tab.path.clone())),
                CacheKey::File(_) => None,
            })
        };
        self.park_preview();
        self.active = Some(id);
        self.start_preview(cached);
    }

    fn begin_preview(&mut self) {
        self.start_preview(None);
    }

    fn reset_preview_view(&mut self) {
        self.stream_view = None;
        for tab in &mut self.tabs {
            tab.camera.settle_motion();
        }
        self.stop_flying();
        self.scene_size = None;
        self.capture = None;
        self.section_drag = None;
        self.section_hover = false;
        self.section_wheel_accum = 0.0;
    }

    fn start_preview(&mut self, cached: Option<ParkedPreview>) {
        self.reset_preview_view();
        self.source_changed = false;
        self.noticed = None;
        self.cacheable = true;
        if let Some(entry) = cached {
            self.restore_preview(entry);
            return;
        }
        self.load_id = self.fresh_load();
        self.reap_loader();
        self.load_started = None;
        self.load_cost = Duration::ZERO;
        self.active_key = None;
        self.source = None;
        self.scene_visible = false;
        self.streamer = None;
        self.preview = Preview::None;
        self.gpu.lock().set_scene(None);
        let Some(tab) = self.active_tab_mut() else {
            self.cancel_thumbnails();
            return;
        };
        tab.layers = None;
        tab.loaded = false;
        let path = tab.path.clone();
        if self.preferences.world.enabled && world::region_path(&path) {
            self.cancel_thumbnails();
            self.preview = Preview::Loading("Loading region", 0, 0);
            let load_id = self.load_id;
            let region = path.clone();
            self.background(
                move || Ok(world::detect(&region)),
                move |s, layout, _| {
                    if s.load_id != load_id {
                        return;
                    }
                    match layout {
                        Ok(Some(layout)) => s.begin_stream(layout),
                        Ok(None) => s.load_file(path),
                        Err(error) => s.fail_preview(error),
                    }
                },
            );
            return;
        }
        self.load_file(path);
    }

    fn load_file(&mut self, path: PathBuf) {
        let orthographic = self.preferences.schematic_orthographic;
        if let Some(tab) = self.active_tab_mut()
            && tab.camera.is_world()
        {
            tab.interacted = false;
            tab.camera.set_orthographic(orthographic);
        }
        self.preview = Preview::Loading("Opening schematic", 0, 0);
        self.active_key = Some(CacheKey::File(path.clone()));
        self.submit_file(path, false);
        self.queue_placeholder();
    }

    fn restore_preview(&mut self, entry: ParkedPreview) {
        self.load_id = entry.load_id;
        self.reap_loader();
        self.active_key = Some(entry.key);
        // A paused world does no work, so an unfinished load resumes from the cost it had.
        self.load_started = if entry.streamer.is_some() {
            entry.started.map(|_| {
                let now = Instant::now();
                now.checked_sub(entry.cost).unwrap_or(now)
            })
        } else {
            entry.started
        };
        self.load_cost = entry.cost;
        self.source = entry.source;
        self.noticed = entry.noticed;
        self.scene_visible = entry.visible;
        if entry.warning.is_some() {
            self.notice = entry.warning;
        }
        {
            let mut scene = entry.scene.lock();
            scene.set_lighting(self.preferences.lighting.frame());
            if entry.loading {
                self.scene_visible = scene.has_visible_batch();
            }
            if let Some(tab) = self.active_tab_mut()
                && !tab.loaded
                && entry.streamer.is_none()
            {
                if let Preview::Ready(metadata) = &entry.preview {
                    tab.finish_file(metadata);
                } else if let Some((min, max)) = scene.model_bounds() {
                    tab.apply_bounds(min, max);
                }
            }
        }
        self.gpu.lock().set_scene(Some(entry.scene));
        self.preview = entry.preview;
        self.streamer = entry.streamer;
        if let Some(streamer) = &self.streamer {
            streamer.set_settings(self.preferences.world.clone());
            streamer.set_paused(false);
            self.focus_world();
        } else if matches!(self.preview, Preview::Ready(_)) {
            self.queue_thumbnails();
            self.schedule_preload();
        }
        if !entry.loading {
            self.check_source();
        }
    }

    pub(crate) fn check_source(&mut self) {
        let Some(key) = &self.active_key else {
            return;
        };
        if self.active.is_none() || self.source.is_none() {
            return;
        }
        let id = self.load_id;
        let key = key.clone();
        self.background(
            move || key.version(),
            move |s, result, _| s.apply_source_check(id, result.ok()),
        );
    }

    fn apply_source_check(&mut self, id: u64, version: Option<FileVersion>) {
        if self.load_id == id
            && self.source != version
            && self.noticed.replace(version) != Some(version)
        {
            self.source_changed = true;
        }
    }

    pub(crate) fn reload_source(&mut self) {
        self.begin_preview();
    }

    pub(crate) fn placeholder(&self) -> Option<&rune::Image> {
        if self.scene_visible || !matches!(self.preview, Preview::Loading(..) | Preview::None) {
            return None;
        }
        self.thumbnails.get(&self.active_tab()?.path)
    }

    fn schedule_preload(&mut self) {
        if self.loader_job.is_some() || self.dispatch.is_none() {
            return;
        }
        let Some((paths, index)) = self.nearby() else {
            return;
        };
        let Some(candidate) = index
            .checked_add_signed(self.browse_direction)
            .and_then(|next| paths.get(next))
        else {
            return;
        };
        if candidate == &paths[index]
            || (self.preferences.world.enabled && world::region_path(candidate))
            || self
                .gpu
                .lock()
                .parked
                .iter()
                .any(|entry| matches!(&entry.key, CacheKey::File(path) if path == candidate))
        {
            return;
        }
        self.submit_file(candidate.clone(), true);
    }

    fn submit_file(&mut self, path: PathBuf, preload: bool) {
        let Some(dispatch) = self.dispatch.clone() else {
            return;
        };
        let Some(forked) = self.gpu.lock().factory().map(LiveScene::fork) else {
            return;
        };
        let scene = Arc::new(Mutex::new(forked));
        let options = self.preferences.preview_options();
        let (max_texture_side, upload) = {
            let scene = scene.lock();
            (
                scene.max_texture_side(),
                scene.upload_window(usize::from(options.thread_count.unwrap_or(1))),
            )
        };
        let library = self.pack_library.clone();
        let started = Instant::now();
        let load_id = if preload {
            self.fresh_load()
        } else {
            self.load_id
        };
        {
            let mut gpu = self.gpu.lock();
            gpu.parked.retain(|entry| !entry.loading);
            if preload {
                gpu.park(ParkedPreview {
                    key: CacheKey::File(path.clone()),
                    scene: Arc::clone(&scene),
                    preview: Preview::Loading("Opening schematic", 0, 0),
                    source: None,
                    noticed: None,
                    streamer: None,
                    load_id,
                    loading: true,
                    visible: false,
                    started: Some(started),
                    cost: Duration::ZERO,
                    priority: 0.0,
                    bytes: 0,
                    warning: None,
                });
            } else {
                self.load_started = Some(started);
                gpu.set_scene(Some(Arc::clone(&scene)));
            }
        }
        self.loader_job = Some(load_id);
        let gpu = Arc::clone(&self.gpu);
        let rejected = self.oversized.get(&path).copied();
        // The window owns the scene, so a busy loader cannot hold on to a lost device.
        let scene = Arc::downgrade(&scene);
        self.loader.submit(move |packs, current| {
            let check = || current();
            let scene = || {
                scene
                    .upgrade()
                    .ok_or_else(|| String::from("The preview was closed."))
            };
            let sources = source_version(&path)
                .and_then(|version| library.layers().map(|layers| (version, layers)));
            let (version, layers) = match sources {
                Ok(sources) => sources,
                Err(error) => {
                    if check().is_ok() {
                        dispatch.update(move |s, _| s.finish_load(load_id, Err(error)));
                    }
                    return;
                }
            };
            if rejected == Some(version) && gpu.lock().discard_loading(load_id) {
                let error = Err("The preview does not fit the cache.".into());
                dispatch.update(move |s, _| s.finish_load(load_id, error));
                return;
            }
            let request = PreviewRequest {
                path: &path,
                layers: &layers,
                options,
                max_texture_side,
                solid: true,
            };
            let mut first_visible = true;
            let mut total = 0_usize;
            let mut oversized = None;
            let result = preview::decode(
                request,
                packs,
                check,
                |min, max| {
                    scene()?.lock().prepare(min, max);
                    dispatch.update(move |s, _| {
                        if s.load_id != load_id {
                            return false;
                        }
                        if let Some(tab) = s.active_tab_mut() {
                            tab.apply_bounds(min, max);
                        }
                        true
                    });
                    Ok(())
                },
                |batch| {
                    let bytes = batch
                        .textures
                        .iter()
                        .fold(batch.geometry.len(), |size, texture| {
                            size.saturating_add(texture.pixels.len())
                        });
                    total = total.saturating_add(bytes);
                    if total > crate::memory::parked_budget() && gpu.lock().discard_loading(load_id)
                    {
                        oversized = Some(version);
                        return Err("The preview does not fit the cache.".into());
                    }
                    let permit = upload.acquire(bytes, &check)?;
                    check()?;
                    scene()?
                        .lock()
                        .attach(&batch, permit)
                        .map_err(|error| error.to_string())?;
                    if first_visible && !batch.parts.is_empty() {
                        first_visible = false;
                        dispatch.update(move |s, _| {
                            if s.load_id != load_id {
                                return false;
                            }
                            s.scene_visible = true;
                            true
                        });
                    }
                    Ok(())
                },
                |phase, have, total| {
                    dispatch.update(move |s, _| {
                        if s.load_id != load_id {
                            return false;
                        }
                        s.preview = Preview::Loading(phase, have, total);
                        true
                    });
                },
            );
            if let Some(version) = oversized {
                let path = path.clone();
                dispatch.update(move |s, _| {
                    s.oversized.insert(path, version);
                    false
                });
            }
            let result = result.and_then(|metadata| {
                upload.drain(&check)?;
                scene()?.lock().finish(&metadata.info());
                Ok((metadata, version))
            });
            if check().is_err() {
                return;
            }
            dispatch.update(move |s, _| s.finish_load(load_id, result));
        });
    }

    fn finish_load(&mut self, id: u64, result: Result<(Metadata, FileVersion), String>) -> bool {
        if self.loader_job == Some(id) {
            self.loader_job = None;
        }
        if self.load_id == id {
            match result {
                Ok((metadata, version)) => {
                    self.source = Some(version);
                    self.load_cost = self.load_started.take().unwrap().elapsed();
                    self.scene_visible = true;
                    if let Some(tab) = self.active_tab_mut() {
                        tab.finish_file(&metadata);
                    }
                    self.preview = Preview::Ready(metadata);
                    self.queue_thumbnails();
                    self.schedule_preload();
                }
                Err(error) => self.fail_preview(error),
            }
            return true;
        }
        let mut gpu = self.gpu.lock();
        let Some(index) = gpu
            .parked
            .iter()
            .position(|entry| entry.load_id == id && entry.loading)
        else {
            return false;
        };
        if let Ok((metadata, version)) = result {
            let inflation = gpu.inflation;
            let entry = &mut gpu.parked[index];
            entry.loading = false;
            entry.visible = true;
            entry.source = Some(version);
            entry.bytes = metadata.byte_length;
            entry.cost = entry.started.take().unwrap().elapsed();
            entry.preview = Preview::Ready(metadata);
            entry.reprice(inflation);
            gpu.trim_parked();
        } else {
            gpu.parked.remove(index);
        }
        drop(gpu);
        self.reap_loader();
        false
    }

    fn projection(&self) -> bool {
        if self.streamer.is_some() {
            self.preferences.world_orthographic
        } else {
            self.preferences.schematic_orthographic
        }
    }

    fn resolve_home(&mut self, initial: bool) {
        if let Some([x, _, z]) = self.active_tab().and_then(|tab| tab.camera.home())
            && let Some(y) = self.streamer.as_ref().and_then(|s| s.surface_y(x, z))
            && let Some(tab) = self.active_tab_mut()
        {
            tab.camera.set_home_height(y, initial);
        }
    }

    fn focus_world(&mut self) {
        self.stream_view = None;
        let radius = self.preferences.world.block_radius();
        let ortho = self.preferences.world_orthographic;
        let ready = matches!(self.preview, Preview::Ready(_));
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let mut unframed = None;
        if !tab.camera.is_world()
            && let Some(focus) = world::region_focus(&tab.path)
        {
            tab.interacted = false;
            tab.camera.set_world(focus, radius, ortho);
            unframed = Some((tab.id, tab.path.clone(), focus));
        }
        // Terrain that is already resident sends no event to finish this tab's setup.
        tab.loaded |= ready;
        if !tab.interacted {
            self.resolve_home(true);
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let view = StreamView::new(&tab.camera, 0.0).request(&tab.camera);
        if let Some(streamer) = &self.streamer {
            streamer.set_view(view);
        }
        if let Some((id, path, centre)) = unframed {
            self.background(
                move || Ok(world::start_focus(&path)),
                move |s, focus, _| {
                    if let Ok(Some(focus)) = focus
                        && focus != centre
                    {
                        s.reframe_region(id, focus);
                    }
                },
            );
        }
    }

    /// Moves a region tab nobody has touched yet to terrain that exists.
    fn reframe_region(&mut self, id: u64, focus: [f32; 3]) {
        let radius = self.preferences.world.block_radius();
        let ortho = self.preferences.world_orthographic;
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        if tab.interacted || !tab.camera.is_world() {
            return;
        }
        tab.camera.set_world(focus, radius, ortho);
        if self.streamer.is_some() && self.active == Some(id) {
            self.focus_world();
        }
    }

    pub(crate) fn world_fog(&self) -> bool {
        self.streamer.is_some() && self.preferences.world.fog
    }

    fn begin_stream(&mut self, layout: world::Layout) {
        self.load_started = Some(Instant::now());
        self.active_key = Some(CacheKey::World(layout.directory.clone()));
        self.preview = Preview::Loading("Loading region", 0, 0);
        let forked = self.gpu.lock().factory().map(LiveScene::fork);
        let (Some(forked), Some(dispatch)) = (forked, self.dispatch.clone()) else {
            return;
        };
        let layers = match self.pack_library.layers() {
            Ok(layers) => layers,
            Err(error) => {
                self.fail_preview(error);
                return;
            }
        };
        let load_id = self.load_id;
        let scene = Arc::new(Mutex::new(forked));
        let atlas_side = scene.lock().max_texture_side().min(preview::MAX_ATLAS_SIDE);
        let upload = scene.lock().upload_window(3);
        self.gpu.lock().set_scene(Some(Arc::clone(&scene)));
        let radius = self.preferences.world.block_radius();
        let ortho = self.preferences.world_orthographic;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if !tab.camera.is_world() {
            tab.interacted = false;
            tab.camera.set_world(layout.focus, radius, ortho);
        }
        let view = StreamView::new(&tab.camera, 0.0).request(&tab.camera);
        let options = self.preferences.preview_options();
        let start = world::Start {
            load_id,
            layout,
            settings: self.preferences.world.clone(),
            layers: &layers,
            scene: &scene,
            upload,
            dispatch,
            view,
            atlas_side,
            thread_count: options.thread_count,
            packs: self.parsed_packs.clone(),
        };
        match world::Streamer::start(start) {
            Ok(streamer) => self.streamer = Some(streamer),
            Err(error) => self.fail_preview(error),
        }
    }

    pub(crate) fn stream_event(&mut self, load_id: u64, event: Event) -> bool {
        if self
            .streamer
            .as_ref()
            .is_none_or(|stream| stream.load_id != load_id)
        {
            let mut gpu = self.gpu.lock();
            if let Some(index) = gpu.parked.iter().position(|entry| entry.load_id == load_id) {
                match event {
                    Event::Failed { .. } => {
                        gpu.parked.remove(index);
                    }
                    Event::Paused { resident_bytes } => {
                        let inflation = gpu.inflation;
                        let entry = &mut gpu.parked[index];
                        entry.bytes = resident_bytes;
                        entry.reprice(inflation);
                        gpu.trim_parked();
                    }
                    Event::Warning { message } => gpu.parked[index].warning = Some(message),
                    Event::Source(version) => gpu.parked[index].source = Some(version),
                    Event::Info { .. } => {}
                }
            }
            drop(gpu);
            self.reap_loader();
            return false;
        }
        match event {
            Event::Paused { .. } => false,
            Event::Source(version) => {
                self.source = Some(version);
                false
            }
            Event::Info {
                info,
                min_layer,
                max_layer,
                resident_bytes,
                settled,
            } => {
                if let Some(started) = self.load_started {
                    self.load_cost = started.elapsed();
                    if settled {
                        self.load_started = None;
                    }
                }
                self.scene_visible |= info.part_count > 0;
                let metadata = Metadata {
                    block_count: info.block_count,
                    block_entity_count: info.block_entity_count,
                    triangle_count: info.triangle_count,
                    min: info.min,
                    max: info.max,
                    min_layer,
                    max_layer,
                    geometry_byte_length: resident_bytes,
                    byte_length: resident_bytes,
                    texture_count: info.texture_count,
                    part_count: info.part_count,
                };
                let bounded = info.part_count > 0
                    && info
                        .min
                        .iter()
                        .chain(info.max.iter())
                        .all(|value| value.is_finite());
                if self.active_tab().is_some_and(|tab| !tab.interacted) {
                    self.resolve_home(true);
                }
                if let Some(tab) = self.active_tab_mut() {
                    tab.loaded = true;
                }
                if bounded {
                    let scene = self.gpu.lock().scene();
                    if let Some(scene) = scene {
                        scene.lock().update_scene_bounds(&info);
                    }
                }
                self.preview = Preview::Ready(metadata);
                true
            }
            Event::Warning { message, .. } => {
                self.notice = Some(message);
                true
            }
            Event::Failed { message, .. } => {
                self.fail_preview(message);
                true
            }
        }
    }

    fn cancel_thumbnails(&mut self) {
        self.thumbnail_loader.cancel();
        self.thumbnail_job += 1;
        self.thumbnail_pending.clear();
    }

    fn queue_placeholder(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if self.thumbnails.contains_key(&tab.path) {
            self.cancel_thumbnails();
        } else {
            self.submit_thumbnails(vec![tab.path.clone()], None);
        }
    }

    fn queue_thumbnails(&mut self) {
        self.trim_thumbnails();
        let Some(window) = self.thumbnail_window() else {
            return;
        };
        let groups = self.nearby_groups();
        let paths: Vec<PathBuf> = window
            .iter()
            .filter(|path| !self.thumbnails.contains_key(*path))
            .filter(|path| {
                !(world::region_path(path)
                    && groups
                        .iter()
                        .any(|group| path.parent() == Some(group.directory.as_path())))
            })
            .cloned()
            .collect();
        if paths
            .iter()
            .all(|path| self.thumbnail_pending.contains(path))
        {
            return;
        }
        let handles = self.gpu.lock().device_queue();
        if handles.is_some() {
            self.submit_thumbnails(paths, handles);
        }
    }

    fn submit_thumbnails(
        &mut self,
        paths: Vec<PathBuf>,
        handles: Option<(wgpu::Device, wgpu::Queue)>,
    ) {
        let Some(dispatch) = self.dispatch.clone() else {
            return;
        };
        let directory = self.cache_dir.clone();
        self.thumbnail_job += 1;
        let token = self.thumbnail_job;
        self.thumbnail_pending.clone_from(&paths);
        self.thumbnail_loader.submit(move |packs, current| {
            let cache = ThumbnailCache::from_path(directory);
            let lookup_only = handles.is_none();
            let finish = || {
                dispatch.update(move |s, _| {
                    if s.thumbnail_job == token {
                        s.thumbnail_pending.clear();
                        if lookup_only
                            && s.streamer.is_none()
                            && matches!(s.preview, Preview::Ready(_))
                        {
                            s.queue_thumbnails();
                        }
                    }
                    false
                });
            };
            let Ok(cache) = cache else {
                return finish();
            };
            let mut renderer = None;
            for path in paths {
                if current().is_err() {
                    break;
                }
                let Ok(Some(source)) = ThumbnailSource::open_checked(&path, current) else {
                    continue;
                };
                let png = cache.lookup(source.key()).or_else(|| {
                    let (device, queue) = handles.as_ref()?;
                    let renderer = renderer
                        .get_or_insert_with(|| ThumbnailRenderer::from_device(device, queue));
                    thumbnail(&source, &path, renderer, packs, &cache, current).ok()
                });
                if let Some(png) = png {
                    dispatch.update(move |s, _| {
                        if s.thumbnail_job == token {
                            s.thumbnail_pending.retain(|pending| pending != &path);
                        }
                        let Some(images) = &s.images else {
                            return false;
                        };
                        if s.active_tab()
                            .is_none_or(|tab| !tab.nearby.paths.contains(&path))
                        {
                            return false;
                        }
                        s.thumbnails
                            .insert(path, images.load(Arc::<[u8]>::from(png)));
                        true
                    });
                }
            }
            finish();
        });
    }

    /// Keeps thumbnails for the active tab's siblings, dropping those farthest from the
    /// selection once more than [`RESIDENT_THUMBNAILS`] are held.
    fn trim_thumbnails(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let nearby = Arc::clone(&tab.nearby);
        let index = tab.nearby_index;
        let streaming = self.preferences.world.enabled;
        self.thumbnails.retain(|path, _| {
            nearby.paths.contains(path)
                && !(streaming
                    && world::region_path(path)
                    && nearby
                        .groups
                        .iter()
                        .any(|group| path.parent() == Some(group.directory.as_path())))
        });
        let excess = self.thumbnails.len().saturating_sub(RESIDENT_THUMBNAILS);
        if excess == 0 {
            return;
        }
        let mut farthest: Vec<(usize, PathBuf)> = self
            .thumbnails
            .keys()
            .filter_map(|path| {
                nearby
                    .paths
                    .iter()
                    .position(|candidate| candidate == path)
                    .map(|at| (at.abs_diff(index), path.clone()))
            })
            .collect();
        farthest.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in farthest.into_iter().take(excess) {
            self.thumbnails.remove(&path);
        }
    }

    pub(crate) fn finish_capture(&mut self, capture: Capture, job: CaptureJob) {
        self.background(
            move || {
                let image = job.finish().map_err(|error| error.to_string())?;
                match capture {
                    Capture::Copy => image.png_bytes().map(Some),
                    Capture::Save(path) => preview_image::save(&image, path).map(|_| None),
                }
            },
            |s, result, tx| match result {
                Ok(Some(png)) => {
                    if let Some(png) = rune::ClipboardImage::from_png(png) {
                        tx.copy_rich(rune::ClipboardContent::default().with_image(png));
                        s.notice = Some("Preview image copied.".into());
                    }
                }
                Ok(None) => s.notice = Some("Preview image saved.".into()),
                Err(error) => s.notice = Some(error),
            },
        );
    }

    pub(crate) fn save_image(&mut self, tx: &mut Tx) {
        if !matches!(self.preview, Preview::Ready(_)) {
            return;
        }
        let name = self
            .active_tab()
            .map_or_else(|| "Schematic".into(), |tab| title(&tab.path));
        tx.save_file(
            rune::FileDialogOptions {
                title: "Save preview image".into(),
                file_name: Some(format!("{name}.png")),
                ..Default::default()
            }
            .filter("PNG or JPEG", &["png", "jpg", "jpeg"]),
            |s: &mut App, result, _| match result {
                Ok(Some(path)) => s.capture = Some(Capture::Save(path)),
                Ok(None) => (),
                Err(error) => s.notice = Some(error.to_string()),
            },
        );
    }

    pub(crate) fn toggle_grid(&mut self) {
        self.grid = !self.grid;
        for tab in &mut self.tabs {
            tab.camera.set_grid(self.grid);
        }
    }

    fn section_bounds(&self) -> Option<Bounds> {
        let (min, max) = self.active_tab()?.layers?;
        (min <= max).then_some(Bounds { min, max })
    }

    pub(crate) fn section(&self) -> Option<LayerRange> {
        self.active_tab()?.camera.section()
    }

    fn apply_section(&mut self, section: Option<LayerRange>) {
        if let Some(tab) = self.active_tab_mut() {
            tab.camera.set_section(section);
        }
    }

    pub(crate) fn set_section(&mut self, range: LayerRange) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        self.apply_section(bounds.section(range));
    }

    pub(crate) fn reset_section(&mut self) {
        self.apply_section(None);
        self.section_drag = None;
    }

    pub(crate) fn adjust_section_edge(&mut self, edge: Edge, delta: i32) {
        self.move_section_edge(edge, |current, _| current.edge(edge) + delta);
    }

    pub(crate) fn limit_section_edge(&mut self, edge: Edge, to_max: bool) {
        self.move_section_edge(edge, |current, bounds| match (edge, to_max) {
            (Edge::High, true) => bounds.max,
            (Edge::High, false) => current.low,
            (Edge::Low, true) => current.high,
            (Edge::Low, false) => bounds.min,
        });
    }

    pub(crate) fn set_section_edge(&mut self, edge: Edge, value: i32) {
        self.move_section_edge(edge, |_, _| value);
    }

    fn move_section_edge(&mut self, edge: Edge, target: impl FnOnce(LayerRange, Bounds) -> i32) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let current = self.section().unwrap_or_else(|| bounds.all());
        self.set_section(current.with_edge(edge, target(current, bounds), bounds));
    }

    pub(crate) fn step_section(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        self.apply_section(bounds.step(self.section(), delta));
    }

    pub(crate) fn section_drag(&mut self, drag: &mut Drag, tx: &mut Tx) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let [_, rail_y, _, rail_h] = self.section_rail.get();
        if rail_h <= 0.0 {
            return;
        }
        let y = (drag.window_point()[1] - rail_y).clamp(0.0, rail_h);
        match drag.phase {
            Phase::Down => {
                if drag.clicks == 2 {
                    self.reset_section();
                } else {
                    let state = section::Drag::start(self.section(), y, bounds, rail_h);
                    if let Some(edge) = state.edge() {
                        tx.focus(
                            match edge {
                                Edge::High => "section-high",
                                Edge::Low => "section-low",
                            },
                            false,
                        );
                    }
                    self.section_drag = Some(state);
                }
            }
            Phase::Move => {
                if let Some(state) = self.section_drag {
                    self.set_section(state.range(y, bounds));
                }
            }
            Phase::Up => {
                let cancelled = drag.cancelled();
                let restored = self.section_drag.and_then(section::Drag::from);
                self.section_drag = None;
                if cancelled {
                    self.apply_section(restored);
                }
            }
        }
        tx.instant();
    }

    pub(crate) fn section_wheel(&mut self, wheel: &WheelEvent) -> bool {
        if self.section_bounds().is_none() {
            return false;
        }
        if wheel.momentum {
            return true;
        }
        let dy = wheel.unrouted_dy.unwrap_or(wheel.dy);
        if dy == 0.0 {
            return false;
        }
        let sign = self.scroll_sign();
        let steps = if let Some(ticks) = wheel.ticks {
            (ticks * sign as f32).round() as i32
        } else {
            self.section_wheel_accum += dy;
            let steps = (self.section_wheel_accum / 24.0).trunc() as i32;
            self.section_wheel_accum -= steps as f32 * 24.0;
            steps * sign
        };
        if steps != 0 {
            self.step_section(steps * if wheel.mods.shift { 8 } else { 1 });
        }
        true
    }

    pub(crate) fn toggle_flying(&mut self, tx: &mut Tx) {
        if self.spectator {
            self.stop_flying();
        } else if matches!(self.preview, Preview::Ready(_)) {
            let fov = self.preferences.fov;
            let sensitivity = self.preferences.sensitivity;
            let Some(camera) = self.camera_mut() else {
                return;
            };
            camera.set_sensitivity(sensitivity);
            camera.enter_flight(fov);
            tx.set_pointer_mode(rune::PointerMode::locked());
            self.spectator = true;
            self.look_previous = None;
            tx.focus(VIEWPORT, false);
        }
    }

    pub(crate) fn stop_flying(&mut self) {
        if !self.spectator {
            return;
        }
        let streamer = self.streamer.as_ref();
        if let Some(tab) = self.tabs.iter_mut().find(|tab| Some(tab.id) == self.active) {
            tab.camera
                .leave_flight(|eye, forward| streamer?.pick(eye, forward));
        }
        self.spectator = false;
        self.movement.clear();
        self.look_previous = None;
    }

    pub(crate) fn open_page(&mut self, page: Page) {
        self.stop_flying();
        self.page = page;
        self.recording = None;
        self.reset_confirming = false;
    }

    pub(crate) fn set_ambient_light(&mut self, value: f32) {
        self.preferences.lighting.set_ambient(value);
        self.lighting_changed();
    }

    pub(crate) fn set_sunlight(&mut self, value: f32) {
        self.preferences.lighting.set_sunlight(value);
        self.lighting_changed();
    }

    pub(crate) fn set_light_azimuth(&mut self, degrees: f32) {
        self.preferences.lighting.set_azimuth(degrees);
        self.lighting_changed();
    }

    pub(crate) fn set_light_elevation(&mut self, degrees: f32) {
        self.preferences.lighting.set_elevation(degrees);
        self.lighting_changed();
    }

    pub(crate) fn reset_lighting(&mut self) {
        self.preferences.lighting = Default::default();
        self.lighting_changed();
    }

    fn lighting_changed(&mut self) {
        let lighting = self.preferences.lighting.frame();
        let scene = self.gpu.lock().scene();
        if let Some(scene) = scene {
            scene.lock().set_lighting(lighting);
        }
        if let Some(factory) = self.gpu.lock().factory_mut() {
            factory.set_lighting(lighting);
        }
        self.save_preferences();
        self.request_frame();
    }

    fn apply_preview_preferences(&mut self) {
        let projections = [
            self.preferences.schematic_orthographic,
            self.preferences.world_orthographic,
        ];
        for tab in &mut self.tabs {
            let world = tab.camera.is_world();
            if world {
                tab.camera
                    .set_world_radius(self.preferences.world.block_radius());
            }
            let index = usize::from(world);
            if projections[index] != self.projections[index] {
                tab.camera.set_orthographic(projections[index]);
            }
        }
        self.projections = projections;
        if let Some(streamer) = &self.streamer {
            streamer.set_settings(self.preferences.world.clone());
        }
        let enabled = self.preferences.world.enabled;
        let mesh = (
            self.preferences.preview.chunking_enabled,
            self.preferences.preview.chunk_size,
        );
        let chunks_changed = std::mem::replace(&mut self.mesh_settings, mesh) != mesh;
        if chunks_changed && self.streamer.is_none() {
            self.cacheable = false;
        }
        let toggled = std::mem::replace(&mut self.world_enabled, enabled) != enabled;
        if chunks_changed {
            self.oversized.clear();
        }
        if toggled || chunks_changed {
            self.gpu.lock().parked.retain(|entry| match &entry.key {
                CacheKey::World(_) => !toggled,
                CacheKey::File(path) => !chunks_changed && !(toggled && world::region_path(path)),
            });
            self.reap_loader();
        }
        if toggled {
            // A region opened alone sits at its own origin, so its framing never fits the world.
            let camera = self.new_camera();
            for tab in &mut self.tabs {
                if world::region_path(&tab.path) {
                    tab.camera = camera.clone();
                    tab.interacted = false;
                    tab.loaded = false;
                    tab.layers = None;
                }
            }
            self.refresh_browser();
            if self.streamer.is_some()
                || self
                    .active_tab()
                    .is_some_and(|tab| world::region_path(&tab.path))
            {
                self.begin_preview();
            }
        }
    }

    pub(crate) fn save_preferences(&mut self) {
        self.apply_preview_preferences();
        let next = (self.preferences.auto_update, self.preferences.update_source);
        if std::mem::replace(&mut self.update_choice, next) != next {
            self.update_epoch += 1;
            if !matches!(
                self.update_state,
                update::State::Installing | update::State::Installed
            ) {
                self.update_state = update::State::Idle;
            }
        }
        if let Err(error) = self.preferences.save(&self.preferences_path) {
            self.notice = Some(error);
        }
    }

    pub(crate) fn check_update(&mut self) {
        use update::{Mode, State};
        if matches!(self.update_state, State::Checking | State::Installing) {
            return;
        }
        if self.update_mode == Mode::AppImage {
            self.update_state = State::Checking;
            self.background(update::appimage_update, |s, result, _| {
                s.update_state = result.map_or_else(State::Failed, |()| State::Idle);
            });
        } else if self.update_mode == Mode::SelfUpdate && self.preferences.auto_update {
            self.update_state = State::Checking;
            let source = self.preferences.update_source;
            let epoch = self.update_epoch;
            self.background(
                move || update::check(source),
                move |s, result, _| {
                    if s.update_epoch == epoch {
                        s.update_state = match result {
                            Ok(Some(release)) => State::Available(release),
                            Ok(None) => State::Current,
                            Err(error) => State::Failed(error),
                        };
                    }
                },
            );
        }
    }

    pub(crate) fn install_update(&mut self) {
        use update::{Mode, State};
        if self.update_mode != Mode::SelfUpdate || !self.preferences.auto_update {
            return;
        }
        let State::Available(release) = &self.update_state else {
            return;
        };
        let release = release.clone();
        self.update_state = State::Installing;
        self.background(
            move || update::install(&release),
            |s, result, _| {
                s.update_state = result.map_or_else(State::Failed, |()| State::Installed);
            },
        );
    }

    pub(crate) fn show_texture_picker(&mut self, tx: &mut Tx) {
        tx.open_file(
            rune::FileDialogOptions {
                title: "Import a Minecraft resource pack".into(),
                ..Default::default()
            }
            .filter("Resource pack ZIP", &["zip"]),
            |s: &mut App, result, _| match result {
                Ok(Some(path)) => s.change_packs(move |library| {
                    let bytes = std::fs::read(&path)
                        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
                    let name = title(&path);
                    library.import(&name, &bytes, |bytes| {
                        preview::validate_texture_pack(&name, bytes)
                    })?;
                    Ok(())
                }),
                Ok(None) => (),
                Err(error) => s.notice = Some(error.to_string()),
            },
        );
    }

    pub(crate) fn change_packs(
        &mut self,
        work: impl FnOnce(&TexturePackLibrary) -> Result<(), String> + Send + 'static,
    ) {
        if self.pack_busy {
            return;
        }
        self.pack_busy = true;
        let library = self.pack_library.clone();
        self.background(
            move || {
                work(&library)?;
                library.state().map(|state| state.packs)
            },
            |s, result, _| {
                s.pack_busy = false;
                match result {
                    Ok(packs) => {
                        s.packs = packs;
                        s.clear_parked();
                        s.begin_preview();
                    }
                    Err(error) => s.notice = Some(error),
                }
            },
        );
    }

    pub(crate) fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        use Action::*;
        if self.recording.is_some() {
            return preferences_ui::recording_key(self, event, tx);
        }
        if event.is_command('o') && !event.mods.alt {
            if event.mods.shift {
                self.open_folder(tx);
            } else {
                self.open_dialog(tx);
            }
            return true;
        }
        if event.is_command('w')
            && self.page == Page::Viewer
            && let Some(id) = self.active
        {
            self.close_tab(id, tx);
            return true;
        }
        if event.is_command(',') {
            self.open_page(Page::Preferences);
            return true;
        }
        if self.page != Page::Viewer {
            if matches!(event.key, Key::Escape) {
                self.open_page(Page::Viewer);
                return true;
            }
            return false;
        }
        if self.active.is_none() {
            return false;
        }
        let bound = |action| self.preferences.binding(action).matches(event, tx);
        if self.spectator {
            if bound(FlyExit) {
                self.stop_flying();
                tx.set_pointer_mode(rune::PointerMode::FREE);
                return true;
            }
            for action in [FlyForward, FlyBackward, FlyLeft, FlyRight, FlyUp, FlyDown] {
                if bound(action) {
                    if self.movement.is_empty() {
                        self.last_poll = Some(tx.clock());
                    }
                    self.movement.insert(action);
                    return true;
                }
            }
            return false;
        }
        if bound(ToggleSpectator) {
            self.toggle_flying(tx);
            return true;
        }
        if matches!(event.key, Key::Escape) && matches!(self.preview, Preview::Loading(..)) {
            if let Some(id) = self.active {
                self.close_tab(id, tx);
            }
            return true;
        }
        if bound(Fit) {
            self.fit_camera(tx);
            return true;
        }
        if bound(ZoomIn) || bound(ZoomOut) {
            let factor = if bound(ZoomIn) {
                ZOOM_STEP
            } else {
                ZOOM_STEP.recip()
            };
            self.zoom_camera(factor, tx);
            return true;
        }
        if tx.focused().is_some_and(|key| key != VIEWPORT) {
            return false;
        }
        if bound(LayerUp) || bound(LayerDown) {
            let step = if event.mods.shift { 8 } else { 1 };
            self.step_section(if bound(LayerUp) { step } else { -step });
            return true;
        }
        if !event.mods.shift && !event.mods.alt && !event.mods.cmd && !event.mods.ctrl {
            if matches!(event.key, Key::Left) && self.browse_step(-1, tx) {
                return true;
            }
            if matches!(event.key, Key::Right) && self.browse_step(1, tx) {
                return true;
            }
        }
        for (action, dx, dy) in [
            (OrbitLeft, -18.0, 0.0),
            (OrbitRight, 18.0, 0.0),
            (OrbitUp, 0.0, -18.0),
            (OrbitDown, 0.0, 18.0),
        ] {
            if self.preferences.binding(action).matches(event, tx) {
                if let Some(camera) = self.camera_mut() {
                    camera.arrow(dx, dy, event.mods.shift);
                }
                return true;
            }
        }
        false
    }
    pub(crate) fn key_up(&mut self, event: &KeyEvent, _: &mut Tx) -> bool {
        let before = self.movement.len();
        self.movement
            .retain(|action| !self.preferences.binding(*action).matches_release(event));
        self.movement.len() != before
    }
}

fn thumbnail(
    source: &ThumbnailSource,
    path: &Path,
    renderer: &mut ThumbnailRenderer,
    packs: &preview::PackCache,
    cache: &ThumbnailCache,
    current: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    use crate::browse_thumbnail::THUMBNAIL_SIDE;
    use std::cell::RefCell;
    let check = || current();
    let max_texture_side = renderer.max_texture_side();
    renderer.reset();
    let work = RefCell::new(renderer);
    let request = PreviewRequest {
        path,
        layers: &[],
        options: Default::default(),
        max_texture_side,
        solid: false,
    };
    let metadata = preview::decode(
        request,
        packs,
        check,
        |min, max| {
            work.borrow_mut().prepare(min, max);
            Ok(())
        },
        |batch| {
            work.borrow_mut()
                .attach_checked(&batch, check)
                .map_err(|e| e.to_string())
        },
        |_, _, _| (),
    )?;
    let renderer = work.into_inner();
    renderer.drain_checked(check).map_err(|e| e.to_string())?;
    renderer.finish(&metadata.info());
    let capture = renderer
        .begin_capture_checked(THUMBNAIL_SIDE, check)
        .map_err(|e| e.to_string())?;
    let png = capture.finish().map_err(|e| e.to_string())?.png_bytes()?;
    if !crate::browse_thumbnail::store_source_thumbnail_checked(cache, source, &png, check)? {
        return Err("The schematic changed while building its thumbnail.".into());
    }
    Ok(png)
}

pub(crate) fn title(path: &Path) -> String {
    path.file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn app_with_layers(min: i32, max: i32) -> App {
        let mut app = App::new();
        let path = PathBuf::from("/tmp/section-test.schematic");
        let nearby = Arc::new(Nearby::new(vec![path.clone()]));
        let mut camera = Camera::new();
        camera.set_model_bounds([-0.5; 3], [15.5; 3]);
        app.tabs.push(Tab {
            id: 0,
            tab_token: "0".into(),
            path,
            camera,
            interacted: false,
            loaded: true,
            layers: Some((min, max)),
            nearby,
            nearby_index: 0,
        });
        app.active = Some(0);
        app
    }

    fn metadata(bytes: usize) -> Metadata {
        Metadata {
            block_count: 64,
            block_entity_count: 0,
            triangle_count: 128,
            min: [-0.5; 3],
            max: [15.5; 3],
            min_layer: 0,
            max_layer: 63,
            geometry_byte_length: 0,
            byte_length: bytes,
            texture_count: 1,
            part_count: 1,
        }
    }

    fn ready_app(section: Option<LayerRange>) -> App {
        let mut app = app_with_layers(0, 63);
        app.tabs[0].camera.set_section(section);
        app.preview = Preview::Ready(metadata(0));
        app.next_tab = 1;
        app.load_id = app.fresh_load();
        app.active_key = Some(CacheKey::File(app.tabs[0].path.clone()));
        app
    }

    fn runtime(app: App) -> Runtime<App> {
        Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0))
    }

    fn camera_projection(app: &App) -> [f32; 16] {
        app.active_tab()
            .expect("a tab is active")
            .camera
            .frame_camera(false)
            .view_projection
    }

    fn projections_match(a: [f32; 16], b: [f32; 16]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    fn version() -> FileVersion {
        source_version(&std::env::current_exe().unwrap()).unwrap()
    }

    fn parked(factory: &LiveScene, id: u64, bytes: usize, seconds: u64) -> ParkedPreview {
        ParkedPreview {
            key: CacheKey::File(format!("{id}.nbt").into()),
            source: Some(version()),
            noticed: None,
            scene: Arc::new(Mutex::new(factory.fork())),
            preview: Preview::Ready(metadata(bytes)),
            streamer: None,
            load_id: id,
            visible: true,
            loading: false,
            started: None,
            cost: Duration::from_secs(seconds),
            priority: 0.0,
            warning: None,
            bytes,
        }
    }

    #[test]
    fn oversized_scene_does_not_displace_smaller_scenes() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let mut resources = GpuResources::default();
        let budget = crate::memory::parked_budget();
        for id in 1..=3 {
            resources.park(parked(&factory, id, budget / 3, 1));
        }
        resources.park(parked(&factory, 4, budget + 1, 100));
        let ids: Vec<_> = resources.parked.iter().map(|entry| entry.load_id).collect();
        assert_eq!(ids, [1, 2, 3]);
    }

    #[test]
    fn eviction_prefers_cheaper_reloads_in_either_park_order() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let bytes = crate::memory::parked_budget() / 2;
        for order in [[1, 2], [2, 1]] {
            let mut resources = GpuResources::default();
            for id in order {
                resources.park(parked(&factory, id, bytes, id));
            }
            resources.park(parked(&factory, 3, bytes, 3));
            let ids: Vec<_> = resources.parked.iter().map(|entry| entry.load_id).collect();
            assert_eq!(ids, [2, 3]);
        }
    }

    #[test]
    fn switching_tabs_restores_scene_and_section_without_a_new_load() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(Some(LayerRange::new(3, 9)));
        app.source = Some(version());
        let id = app.load_id;
        let other = app.add_tab(0, Arc::new(Nearby::new(vec!["other.nbt".into()])));
        let scene = Arc::new(Mutex::new(LiveScene::new(&gpu.device, &gpu.queue)));
        scene.lock().prepare([0.0; 3], [15.0; 3]);
        app.gpu.lock().set_scene(Some(Arc::clone(&scene)));
        app.switch_preview(other);
        assert!(app.gpu.lock().scene().is_none());
        let next = app.next_load;
        app.switch_preview(0);
        assert!(Arc::ptr_eq(&scene, &app.gpu.lock().scene().unwrap()));
        assert!(matches!(app.preview, Preview::Ready(_)));
        assert_eq!(app.tabs[0].layers, Some((0, 63)));
        assert_eq!(app.tabs[0].camera.section(), Some(LayerRange::new(3, 9)));
        assert_eq!(app.load_id, id);
        assert_eq!(app.next_load, next);
        assert_eq!(app.loader_job, None);
    }

    #[test]
    fn parked_load_finishes_and_frames_a_new_tab_without_reloading() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(None);
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let id = app.fresh_load();
        let mut entry = parked(&factory, id, 0, 0);
        entry.preview = Preview::Loading("Opening schematic", 0, 0);
        entry.loading = true;
        entry.visible = false;
        entry.source = None;
        entry.started = Some(Instant::now());
        let path = PathBuf::from(format!("{id}.nbt"));
        app.gpu.lock().park(entry);
        app.loader_job = Some(id);
        let version = version();
        assert!(!app.finish_load(id + 1, Ok((metadata(123), version))));
        assert_eq!(app.loader_job, Some(id));
        assert!(app.gpu.lock().parked[0].loading);
        assert!(!app.finish_load(id, Ok((metadata(456), version))));
        assert_eq!(app.loader_job, None);
        {
            let gpu = app.gpu.lock();
            let entry = &gpu.parked[0];
            assert!(!entry.loading && entry.visible);
            assert!(matches!(entry.preview, Preview::Ready(_)));
            assert!(entry.source == Some(version));
            assert_eq!(entry.bytes, 456);
        }
        let tab = app.add_tab(0, Arc::new(Nearby::new(vec![path])));
        app.switch_preview(tab);
        assert_eq!(app.load_id, id);
        assert!(app.active_tab().unwrap().loaded);
        assert_eq!(app.active_tab().unwrap().layers, Some((0, 63)));
    }

    #[test]
    fn a_background_load_can_be_discarded_until_its_tab_opens() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let mut resources = GpuResources::default();
        for id in [1, 2] {
            let mut entry = parked(&factory, id, 0, 0);
            entry.loading = true;
            resources.park(entry);
        }
        assert!(resources.discard_loading(1));
        assert!(!resources.discard_loading(1));
        resources
            .take_parked(&CacheKey::File("2.nbt".into()))
            .unwrap();
        assert!(!resources.discard_loading(2));
    }

    #[test]
    fn closing_the_last_tab_releases_cached_previews() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(None);
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        app.gpu.lock().park(parked(&factory, 2, 1, 1));
        app.close_tab(0, &mut Tx::default());
        assert!(app.gpu.lock().parked.is_empty());
    }

    #[test]
    fn toggling_streaming_reframes_region_tabs_and_keeps_schematics() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(None);
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let region = PathBuf::from("world/region/r.0.1.mca");
        for (id, key) in [
            (2, CacheKey::File("2.nbt".into())),
            (3, CacheKey::File(region.clone())),
            (4, CacheKey::World("world/region".into())),
        ] {
            let mut entry = parked(&factory, id, 1, 1);
            entry.key = key;
            app.gpu.lock().park(entry);
        }
        app.add_tab(0, Arc::new(Nearby::new(vec![region])));
        app.tabs[1].camera.set_model_bounds([500.0; 3], [600.0; 3]);
        app.tabs[1].interacted = true;
        app.tabs[1].finish_file(&metadata(0));
        app.preferences.world.enabled ^= true;
        app.apply_preview_preferences();

        assert!(app.tabs[0].loaded && matches!(app.preview, Preview::Ready(_)));
        assert!(!app.tabs[1].loaded && app.tabs[1].layers.is_none());
        let ids: Vec<_> = app.gpu.lock().parked.iter().map(|e| e.load_id).collect();
        assert_eq!(ids, [2]);
        app.tabs[1].finish_file(&metadata(0));
        assert_eq!(app.tabs[1].camera.look_target(), [7.5; 3]);
    }

    #[test]
    fn changed_source_only_prompts_for_the_checked_load() {
        let mut app = ready_app(None);
        app.source = Some(version());
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::write(&path, b"changed").unwrap();
        let changed = source_version(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let previous = app.load_id;
        app.load_id = app.fresh_load();
        app.apply_source_check(previous, Some(changed));
        assert!(!app.source_changed);
        app.apply_source_check(app.load_id, Some(changed));
        assert!(app.source_changed);
    }

    #[test]
    fn a_closed_change_notice_returns_only_for_the_next_change() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let mut app = ready_app(None);
        app.source = Some(version());
        app.active_key = Some(CacheKey::File("shown.nbt".into()));
        app.cacheable = true;
        app.gpu
            .lock()
            .set_scene(Some(Arc::new(Mutex::new(factory.fork()))));
        let saved = |len| Some(version().merge(FileVersion::with_len(len)));
        let check = |app: &mut App, version| {
            app.apply_source_check(app.load_id, version);
            std::mem::take(&mut app.source_changed)
        };
        assert!(check(&mut app, saved(1)));
        assert!(!check(&mut app, saved(1)), "closed, then focused again");

        app.park_preview();
        let entry = app.gpu.lock().parked.pop_back().unwrap();
        app.start_preview(Some(entry));
        assert!(!check(&mut app, saved(1)), "closed, then shown again");
        assert!(check(&mut app, saved(2)), "saved again");
        assert!(check(&mut app, None), "deleted");
        assert!(!check(&mut app, None));

        app.source_changed = true;
        app.park_preview();
        let entry = app.gpu.lock().parked.pop_back().unwrap();
        app.start_preview(Some(entry));
        assert!(check(&mut app, None), "left open");
    }

    #[test]
    fn chunk_change_invalidates_only_file_cache_and_keeps_active_preview() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(None);
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let mut world = parked(&factory, 3, 1, 1);
        world.key = CacheKey::World("region".into());
        app.gpu.lock().park(world);
        app.gpu.lock().park(parked(&factory, 2, 1, 1));
        app.gpu
            .lock()
            .set_scene(Some(Arc::new(Mutex::new(factory))));
        let id = app.load_id;
        app.preferences.preview.chunk_size ^= 1;
        app.apply_preview_preferences();
        assert_eq!(app.load_id, id);
        assert!(matches!(app.preview, Preview::Ready(_)));
        app.park_preview();
        let gpu = app.gpu.lock();
        assert_eq!(gpu.parked.len(), 1);
        assert!(matches!(gpu.parked[0].key, CacheKey::World(_)));
    }

    #[test]
    fn inverted_mouse_input_reverses_orbit_pan_and_look() {
        for panning in [false, true] {
            let mut plain = ready_app(None);
            plain.drag_camera(40.0, 25.0, panning);
            let mut inverted = ready_app(None);
            inverted.preferences.set_invert_mouse(true);
            inverted.drag_camera(40.0, 25.0, panning);
            let mut opposite = ready_app(None);
            opposite.drag_camera(-40.0, -25.0, panning);

            assert!(projections_match(
                camera_projection(&inverted),
                camera_projection(&opposite)
            ));
            assert!(!projections_match(
                camera_projection(&plain),
                camera_projection(&inverted)
            ));
        }

        let mut plain = ready_app(None);
        plain.look_camera(30.0, 20.0);
        let mut inverted = ready_app(None);
        inverted.preferences.set_invert_mouse(true);
        inverted.look_camera(30.0, 20.0);
        let mut opposite = ready_app(None);
        opposite.look_camera(-30.0, -20.0);

        assert!(projections_match(
            camera_projection(&inverted),
            camera_projection(&opposite)
        ));
        assert!(!projections_match(
            camera_projection(&plain),
            camera_projection(&inverted)
        ));
    }

    #[test]
    fn wheel_zoom_defaults_to_the_windows_direction() {
        // Rune reports wheel-up as a positive delta.
        let mut wheel_up = ready_app(None);
        wheel_up.preferences.set_invert_scroll(false);
        scroll(&mut wheel_up, 120.0);
        let mut zoomed_in = ready_app(None);
        zoomed_in.tabs[0].camera.zoom((-0.12_f32).exp());
        assert!(projections_match(
            camera_projection(&wheel_up),
            camera_projection(&zoomed_in)
        ));
        assert!(!projections_match(
            camera_projection(&wheel_up),
            camera_projection(&ready_app(None))
        ));

        let mut wheel_down = ready_app(None);
        wheel_down.preferences.set_invert_scroll(false);
        scroll(&mut wheel_down, -120.0);
        let mut zoomed_out = ready_app(None);
        zoomed_out.tabs[0].camera.zoom((0.12_f32).exp());
        assert!(projections_match(
            camera_projection(&wheel_down),
            camera_projection(&zoomed_out)
        ));
    }

    #[test]
    fn inverted_mouse_scroll_zooms_the_opposite_way() {
        let mut wheel_up = ready_app(None);
        wheel_up.preferences.set_invert_scroll(false);
        scroll(&mut wheel_up, 120.0);
        let mut inverted_down = ready_app(None);
        inverted_down.preferences.set_invert_scroll(true);
        scroll(&mut inverted_down, -120.0);
        let mut inverted_up = ready_app(None);
        inverted_up.preferences.set_invert_scroll(true);
        scroll(&mut inverted_up, 120.0);

        assert!(projections_match(
            camera_projection(&wheel_up),
            camera_projection(&inverted_down)
        ));
        assert!(!projections_match(
            camera_projection(&wheel_up),
            camera_projection(&inverted_up)
        ));
    }

    #[test]
    fn right_drag_pans_the_camera_like_the_middle_button() {
        use rune::PointerButton;

        fn projection_after(button: PointerButton) -> [f32; 16] {
            let mut rt = runtime(ready_app(None));
            rt.frame(0.0);
            let (x, y) = rt.find(VIEWPORT).expect("the viewport is drawn");
            rt.pointer_move(x, y);
            if button == PointerButton::Secondary {
                rt.secondary_down(x, y);
            } else {
                rt.button_down(x, y, button);
            }
            rt.frame(0.0);
            rt.pointer_move(x + 40.0, y + 25.0);
            rt.frame(0.0);
            let projection = camera_projection(&rt.state);
            if button == PointerButton::Secondary {
                rt.secondary_up(x + 40.0, y + 25.0);
            } else {
                rt.button_up(x + 40.0, y + 25.0, button);
            }
            rt.frame(0.0);
            projection
        }

        let orbit = projection_after(PointerButton::Primary);
        let middle = projection_after(PointerButton::Middle);
        let right = projection_after(PointerButton::Secondary);
        assert!(
            projections_match(middle, right),
            "a right drag must pan like the middle button"
        );
        assert!(
            !projections_match(orbit, middle),
            "panning must move the camera differently than orbiting"
        );
    }

    fn scroll(app: &mut App, dy: f32) {
        let [x, y] = app.active_tab().unwrap().camera.viewport_center();
        app.wheel_camera(&WheelEvent::new(0.0, dy).at(x, y));
    }

    #[test]
    fn spectator_scroll_changes_speed_without_zooming_or_moving_the_eye() {
        let mut app = ready_app(None);
        let mut tx = Tx::default();
        app.toggle_flying(&mut tx);
        let before = camera_projection(&app);
        let initial = app.tabs[0].camera.flight_speed();
        let mut wheel = WheelEvent::new(0.0, 120.0);
        wheel.ticks = Some(3.0);
        app.preferences.set_invert_scroll(false);
        app.wheel_camera(&wheel);
        assert_eq!(app.tabs[0].camera.flight_speed(), 2.0 * initial);
        assert!(projections_match(before, camera_projection(&app)));
        app.preferences.set_invert_scroll(true);
        app.wheel_camera(&wheel);
        assert_eq!(app.tabs[0].camera.flight_speed(), initial);
    }

    #[test]
    fn a_region_generated_only_in_a_corner_opens_even_from_an_empty_view() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let region = root.join("region");
        let opened = resources::world_demo(&region, true).unwrap();
        let mut bytes = std::fs::read(&opened).unwrap();
        for (chunk, location) in bytes[..4096].as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if chunk % 32 >= 4 || chunk / 32 < 28 {
                *location = [0; 4];
            }
        }
        std::fs::write(&opened, bytes).unwrap();
        let sibling = region.join("r.0.0.mca");
        std::fs::write(&sibling, [0; 8192]).unwrap();
        assert_eq!(world::start_focus(&opened), Some([568.0, 64.0, 456.0]));
        assert_eq!(world::start_focus(&sibling), world::region_focus(&sibling));

        let nearby = Arc::new(Nearby::new(vec![opened, sibling]));
        for empty_view in [false, true] {
            let mut app = App::new();
            app.preferences.world = Default::default();
            app.preferences.world.enabled = true;
            app.world_enabled = true;
            app.started = true;
            app.setup(Arc::new(|| ()));
            app.set_gpu(&gpu.device, &gpu.queue);
            let sparse = app.add_tab(0, Arc::clone(&nearby));
            if empty_view {
                app.tabs[0]
                    .camera
                    .set_world([768.0, 64.0, 256.0], 384.0, true);
            }
            app.switch_preview(sparse);
            let start = Instant::now();
            while !matches!(app.preview, Preview::Ready(_)) || app.load_started.is_some() {
                if let Preview::Failed(error) = &app.preview {
                    panic!("empty view {empty_view}: {error}");
                }
                assert!(start.elapsed() < Duration::from_secs(60), "timed out");
                app.poll(start.elapsed().as_secs_f64(), &mut Tx::default());
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(app.source.is_some());
            let id = app.add_tab(1, Arc::clone(&nearby));
            app.switch_preview(id);
            assert!(app.active_tab().unwrap().loaded);

            // A region shown for the first time beside its loaded neighbour.
            app.tabs[0].camera = app.new_camera();
            app.tabs[0].interacted = false;
            app.switch_preview(sparse);
            while app.tabs[0].camera.focus()[0] != 568.0 {
                assert!(start.elapsed() < Duration::from_secs(60), "not reframed");
                app.poll(start.elapsed().as_secs_f64(), &mut Tx::default());
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn streaming_view_tracks_the_footprint_and_not_only_the_column() {
        let mut camera = Camera::new();
        camera.set_world([8.0, 64.0, 8.0], 384.0, true);
        let sent = StreamView::new(&camera, 0.0);
        assert!(!sent.changed(StreamView::new(&camera, 1.0)));
        camera.zoom(0.88);
        assert!(sent.changed(StreamView::new(&camera, 1.0)));
        camera.fit();
        camera.orbit(0.0, 40.0);
        assert!(sent.changed(StreamView::new(&camera, 1.0)));
        camera.fit();
        camera.enter_flight(70.0);
        let flying = StreamView::new(&camera, 1.0);
        assert!(sent.changed(flying));
        for i in [0, 2] {
            assert!((sent.focus[i] - flying.focus[i]).abs() < 1e-4);
        }
    }

    #[test]
    fn thumbnail_range_keeps_its_width_at_both_ends() {
        assert_eq!(thumbnail_range(0, 0), 0..0);
        assert_eq!(thumbnail_range(7, 0), 0..7);
        assert_eq!(thumbnail_range(7, 6), 0..7);
        assert_eq!(thumbnail_range(20, 0), 0..9);
        assert_eq!(thumbnail_range(20, 10), 6..15);
        assert_eq!(thumbnail_range(20, 19), 11..20);
    }

    #[test]
    fn section_clamps_to_the_schematic_and_full_range_is_none() {
        let mut app = app_with_layers(10, 20);
        app.set_section(LayerRange::new(-5, 30));
        assert_eq!(app.section(), None);
        app.set_section(LayerRange::new(15, 12));
        assert_eq!(app.section(), Some(LayerRange::new(12, 15)));
        app.set_section(LayerRange::new(30, 40));
        assert_eq!(app.section(), Some(LayerRange::new(20, 20)));
        app.reset_section();
        assert_eq!(app.section(), None);
    }

    #[test]
    fn stepping_from_full_starts_a_below_section_then_moves_one_layer() {
        let mut app = app_with_layers(10, 20);
        app.step_section(1);
        assert_eq!(app.section(), None);
        app.step_section(-1);
        assert_eq!(app.section(), Some(LayerRange::new(10, 19)));
        app.step_section(-20);
        assert_eq!(app.section(), Some(LayerRange::new(10, 10)));
        app.step_section(-1);
        assert_eq!(app.section(), Some(LayerRange::new(10, 10)));
        app.step_section(1);
        assert_eq!(app.section(), Some(LayerRange::new(11, 11)));
    }

    #[test]
    fn stepping_prefers_the_free_edge() {
        let mut app = app_with_layers(10, 20);
        app.set_section(LayerRange::new(10, 15));
        app.step_section(1);
        assert_eq!(app.section(), Some(LayerRange::new(10, 16)));
        app.set_section(LayerRange::new(15, 20));
        app.step_section(1);
        assert_eq!(app.section(), Some(LayerRange::new(16, 20)));
        app.step_section(-1);
        assert_eq!(app.section(), Some(LayerRange::new(15, 20)));
    }

    #[test]
    fn handle_steps_and_limits_stay_ordered() {
        let mut app = app_with_layers(10, 20);
        app.set_section(LayerRange::new(12, 18));
        app.adjust_section_edge(Edge::High, -5);
        assert_eq!(app.section(), Some(LayerRange::new(12, 13)));
        app.adjust_section_edge(Edge::Low, 5);
        assert_eq!(app.section(), Some(LayerRange::new(13, 13)));
        app.set_section_edge(Edge::High, 20);
        assert_eq!(app.section(), Some(LayerRange::new(13, 20)));
        app.limit_section_edge(Edge::Low, false);
        assert_eq!(app.section(), None);
    }

    #[test]
    fn dragging_the_top_handle_cuts_the_preview() {
        let mut rt = runtime(ready_app(None));
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let (handle, _) = rt
            .presented("section-high")
            .expect("the top handle is drawn");
        let x = handle[0] + handle[2] * 0.5;
        let y = handle[1] + handle[3] * 0.5;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_move(x, y + rail[3] * 0.25);
        rt.frame(0.0);
        rt.pointer_up(x, y + rail[3] * 0.25);
        rt.frame(0.0);

        let section = rt.state.section().expect("the drag makes a section");
        assert_eq!(section.low, 0);
        assert!(
            section.high > 0 && section.high < 63,
            "high={}",
            section.high
        );
        assert!(rt.presented("section-readout").is_some());
    }

    #[test]
    fn a_thin_section_shows_the_picker_during_drag() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(37, 38))));
        rt.frame(0.0);
        let (handle, _) = rt
            .presented("section-high")
            .expect("the top handle is drawn");
        let x = handle[0] + handle[2] * 0.5;
        let y = handle[1] + handle[3] * 0.5;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        assert!(
            rt.presented("section-ruler").is_some(),
            "a thin section drag opens the local ruler"
        );
        rt.pointer_move(x, y - 16.0);
        rt.frame(0.0);
        let section = rt.state.section().expect("the edge drag keeps a section");
        assert_eq!(section.low, 37);
        assert!(
            section.high > 38,
            "the top edge follows the pointer: {:?}",
            section
        );
        rt.pointer_up(x, y - 16.0);
        rt.frame(0.0);
        assert!(rt.presented("section-ruler").is_none());
        assert!(rt.presented("section-readout").is_some());
    }

    #[test]
    fn clicking_the_full_band_leaves_the_section_unchanged() {
        let mut rt = runtime(ready_app(None));
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let x = rail[0] + rail[2] * 0.5;
        let y = rail[1] + rail[3] * 0.5;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.section(), None);
    }

    #[test]
    fn dragging_a_single_layer_edge_splits_the_range() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(37, 37))));
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let (handle, _) = rt
            .presented("section-high")
            .expect("the top handle is drawn");
        let x = handle[0] + handle[2] * 0.5;
        let y = handle[1] + handle[3] * 0.5;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_move(x, y - rail[3] * 0.1);
        rt.frame(0.0);
        rt.pointer_up(x, y - rail[3] * 0.1);
        rt.frame(0.0);
        let section = rt.state.section().expect("the drag keeps a section");
        assert_eq!(section.low, 37);
        assert!(
            section.high > 37,
            "the top edge must split upward: {:?}",
            section
        );
    }

    #[test]
    fn dragging_a_single_layer_moves_it_with_the_pointer() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(37, 37))));
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let (band, _) = rt
            .presented("section-band")
            .expect("the one-layer band is drawn");
        let x = band[0] + band[2] * 0.5;
        let y = band[1] + band[3] * 0.5;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        assert_eq!(
            rt.state.section(),
            Some(LayerRange::new(37, 37)),
            "pointer down keeps the layer"
        );
        rt.pointer_move(x, y + rail[3] * 0.2);
        rt.frame(0.0);
        assert!(
            rt.presented("section-ruler").is_some(),
            "the layer list stays visible while a one-layer section drags"
        );
        rt.pointer_up(x, y + rail[3] * 0.2);
        rt.frame(0.0);
        let section = rt.state.section().expect("the drag keeps a section");
        assert_eq!(
            section.low, section.high,
            "a one-layer section stays one layer"
        );
        assert!(
            section.low < 37,
            "the layer follows the pointer down: {section:?}"
        );
        assert!(rt.presented("section-ruler").is_some());
    }

    #[test]
    fn wheeling_over_the_rail_steps_the_section() {
        let mut rt = runtime(ready_app(None));
        rt.state.preferences.set_invert_scroll(false);
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let x = rail[0] + rail[2] * 0.5;
        let y = rail[1] + rail[3] * 0.5;

        rt.wheel_event(
            WheelEvent::new(0.0, -24.0)
                .at(x, y)
                .phase(rune::GesturePhase::Moved),
        );
        rt.frame(0.0);
        assert_eq!(rt.state.section(), Some(LayerRange::new(0, 62)));
    }

    #[test]
    fn a_two_layer_hover_opens_the_picker() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(37, 38))));
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        rt.pointer_move(rail[0] + rail[2] * 0.5, rail[1] + rail[3] * 0.5);
        rt.frame(0.0);
        assert!(
            rt.presented("section-ruler").is_some(),
            "a two-layer section shows its neighbours on hover"
        );
    }

    #[test]
    fn a_single_layer_hover_picker_selects_another_layer() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(37, 37))));
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let x = rail[0] + rail[2] * 0.5;
        let y = rail[1] + rail[3] * 0.5;
        rt.pointer_move(x, y);
        rt.frame(0.0);
        assert!(
            rt.presented("section-ruler").is_some(),
            "a single layer shows its neighbours on hover"
        );

        let (row, _) = rt
            .presented("section-pick-35")
            .expect("the neighbour row is drawn");
        let row_x = row[0] + row[2] * 0.5;
        let row_y = row[1] + row[3] * 0.5;
        rt.pointer_move(row_x, row_y);
        rt.frame(0.0);
        rt.pointer_down(row_x, row_y);
        rt.pointer_up(row_x, row_y);
        rt.frame(0.0);
        assert_eq!(rt.state.section(), Some(LayerRange::new(35, 35)));

        rt.pointer_move(10.0, 10.0);
        rt.frame(0.0);
        assert!(rt.presented("section-ruler").is_none());
        assert!(rt.presented("section-readout").is_none());
    }

    #[test]
    fn wheel_steps_one_layer_and_shift_steps_eight() {
        let mut app = app_with_layers(10, 20);
        app.preferences.set_invert_scroll(false);
        app.set_section(LayerRange::new(10, 15));

        let mut wheel = WheelEvent::new(0.0, 24.0);
        wheel.ticks = None;
        assert!(app.section_wheel(&wheel));
        assert_eq!(app.section(), Some(LayerRange::new(10, 16)));

        app.set_section(LayerRange::new(10, 19));
        let mut wheel = WheelEvent::new(0.0, -24.0);
        wheel.ticks = Some(-1.0);
        wheel.mods.shift = true;
        assert!(app.section_wheel(&wheel));
        assert_eq!(app.section(), Some(LayerRange::new(10, 11)));
    }

    #[test]
    fn inverted_mouse_scroll_steps_the_section_the_opposite_way() {
        let mut app = app_with_layers(10, 20);
        app.preferences.set_invert_scroll(true);
        app.set_section(LayerRange::new(10, 15));

        let mut wheel = WheelEvent::new(0.0, 24.0);
        wheel.ticks = Some(1.0);
        assert!(app.section_wheel(&wheel));
        assert_eq!(app.section(), Some(LayerRange::new(10, 14)));
    }
}
