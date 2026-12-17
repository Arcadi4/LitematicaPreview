use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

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
const STREAM_VIEW_BLOCKS: f32 = 8.0;

type Handler = Box<dyn FnOnce(&mut App, &mut Tx) -> bool + Send>;

#[derive(Clone, Copy)]
struct StreamView {
    at: f64,
    column: (i32, i32),
    focus: [f32; 3],
    forward: [f32; 3],
}

impl StreamView {
    fn changed(self, focus: [f32; 3], forward: [f32; 3], column: (i32, i32)) -> bool {
        let dx = focus[0] - self.focus[0];
        let dz = focus[2] - self.focus[2];
        if column != self.column || dx * dx + dz * dz >= STREAM_VIEW_BLOCKS * STREAM_VIEW_BLOCKS {
            return true;
        }
        let [x, _, z] = self.forward;
        let [nx, _, nz] = forward;
        let length = ((x * x + z * z) * (nx * nx + nz * nz)).sqrt();
        x * nx + z * nz < 12.0_f32.to_radians().cos() * length
    }
}

#[derive(PartialEq, Eq)]
struct SourceVersion {
    file: FileVersion,
    region_directory: Option<FileVersion>,
}

impl SourceVersion {
    fn read(path: &Path) -> Option<Self> {
        Some(Self {
            file: file_version(path).ok()??,
            region_directory: if world::region_path(path) {
                Some(file_version(path.parent()?).ok()??)
            } else {
                None
            },
        })
    }
}

struct ParkedPreview {
    tab: u64,
    source: SourceVersion,
    scene: Arc<Mutex<LiveScene>>,
    preview: Preview,
    streamer: Option<world::Streamer>,
    bytes: usize,
}

// Reserve space for the pack and atlas even before the stream reports its first batch.
const WORLD_RESERVE: usize = 256 << 20;
const PARKED_BYTES: usize = 512 << 20;
const PARKED_TABS: usize = 3;

/// Everything the window owns on Rune's GPU device, shared with the compositor so a device
/// release drops it before Rune makes a replacement device.
#[derive(Default)]
pub(crate) struct GpuResources {
    handles: Option<(wgpu::Device, wgpu::Queue)>,
    factory: Option<LiveScene>,
    scene: Option<Arc<Mutex<LiveScene>>>,
    parked: VecDeque<ParkedPreview>,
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
    }

    fn take_parked(&mut self, tab: u64) -> Option<ParkedPreview> {
        let index = self.parked.iter().position(|entry| entry.tab == tab)?;
        self.parked.remove(index)
    }

    fn trim_parked(&mut self) {
        let mut budget = PARKED_BYTES;
        let mut keep = 0;
        for entry in self.parked.iter().rev().take(PARKED_TABS) {
            if entry.bytes > budget {
                break;
            }
            budget -= entry.bytes;
            keep += 1;
        }
        self.parked.drain(..self.parked.len() - keep);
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
    pub(crate) page: Page,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: Option<u64>,
    pub(crate) preview: Preview,
    streamer: Option<world::Streamer>,
    source: Option<SourceVersion>,
    mesh_settings: (bool, u32),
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
    pub(crate) look_previous: Option<[f32; 2]>,
    pub(crate) demos: Vec<PathBuf>,
    pub(crate) thumbnails: HashMap<PathBuf, rune::Image>,
    pub(crate) gpu: Arc<Mutex<GpuResources>>,
    /// Parsed texture packs shared by both loaders and every region stream.
    parsed_packs: preview::PackCache,
    loader: Loader,
    thumbnail_loader: Loader,
    images: Option<rune::ImageCache>,
    pub(crate) logo: Option<rune::Image>,
    cache_dir: PathBuf,
    pack_library: TexturePackLibrary,
    send: Sender<Handler>,
    receive: Receiver<Handler>,
    dispatch: Option<Dispatch>,
    pending_paths: Vec<PathBuf>,
    next_tab: u64,
    load_id: u64,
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
            source: None,
            mesh_settings,
            world_enabled,
            stream_view: None,
            scene_size: None,
            preferences_section: preferences_ui::PreferencesSection::default(),
            sidebar: rune_kit::shell::PaneState::new(216.0).range(176.0, 320.0),
            expanded_groups: HashSet::new(),
            browse_rows: Vec::new(),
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
            look_previous: None,
            demos: Vec::new(),
            thumbnails: HashMap::new(),
            gpu: Arc::new(Mutex::new(GpuResources::default())),
            loader: Loader::new(parsed_packs.clone()),
            thumbnail_loader: Loader::new(parsed_packs.clone()),
            parsed_packs,
            images: None,
            logo: None,
            cache_dir,
            pack_library,
            send,
            receive,
            dispatch: None,
            next_tab: 0,
            load_id: 0,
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
            let demos_dir = self.cache_dir.join("demos");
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
        if self.spectator && self.page == Page::Viewer && !self.movement.is_empty() {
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
            let focus = if self.spectator {
                camera.eye_position()
            } else {
                camera.look_target()
            };
            let forward = camera.forward();
            let column = world::focus_column(focus);
            let due = match self.stream_view {
                None => true,
                Some(sent) => {
                    let changed = sent.changed(focus, forward, column);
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
                    streamer.set_view(focus, forward);
                }
                self.stream_view = Some(StreamView {
                    at: now,
                    column,
                    focus,
                    forward,
                });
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

    /// Drag the active camera by a mouse delta; `panning` moves the model instead of orbiting.
    pub(crate) fn drag_camera(&mut self, dx: f32, dy: f32, panning: bool) {
        let sign = self.mouse_sign();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if panning {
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

    /// Zoom the active camera by a mouse wheel delta.
    pub(crate) fn wheel_zoom(&mut self, dy: f32) {
        let sign = self.scroll_sign() as f32;
        if let Some(camera) = self.camera_mut() {
            camera.zoom_wheel(-(dy * sign), 0);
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
        let reduced = self.reduced_motion.get();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if reduced {
            camera.fit();
        } else {
            camera.animate_fit(tx.clock());
            tx.wake_after(std::time::Duration::from_millis(16));
        }
    }

    pub(crate) fn zoom_camera(&mut self, factor: f32, tx: &mut Tx) {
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

    fn add_tab(&mut self, index: usize, nearby: Arc<Nearby>) -> u64 {
        let path = &nearby.paths[index];
        if let Some(tab) = self.tabs.iter_mut().find(|tab| &tab.path == path) {
            tab.nearby = nearby;
            tab.nearby_index = index;
            return tab.id;
        }
        let id = self.next_tab;
        self.next_tab += 1;
        let mut camera = Camera::new();
        camera.set_grid(self.grid);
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
        self.tabs.remove(index);
        self.gpu.lock().take_parked(id);
        if self.active == Some(id) {
            if let Some(next) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                self.activate(next.id, tx);
            } else {
                self.active = None;
                self.browse_rows.clear();
                self.begin_preview();
            }
        }
    }

    pub(crate) fn home(&mut self) {
        self.tabs.clear();
        self.gpu.lock().parked.clear();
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

    /// One failure path: invalidate the generation, stop workers, clear the
    /// scene, then show the error.
    pub(crate) fn fail_preview(&mut self, message: String) {
        self.load_id = self.load_id.wrapping_add(1);
        self.loader.cancel();
        self.streamer = None;
        self.stream_view = None;
        self.gpu.lock().set_scene(None);
        self.preview = Preview::Failed(message);
        self.request_frame();
    }

    fn park_preview(&mut self) {
        let Some(tab) = self.active_tab().map(|tab| tab.id) else {
            return;
        };
        let Some(source) = self.source.take() else {
            return;
        };
        let mut bytes = match &self.preview {
            Preview::Ready(metadata) => metadata.byte_length,
            Preview::Loading(..) if self.streamer.is_some() => 0,
            _ => return,
        };
        if bytes > PARKED_BYTES {
            return;
        }
        let mut gpu = self.gpu.lock();
        let Some(scene) = gpu.scene.take() else {
            return;
        };
        if let Some(streamer) = &self.streamer {
            streamer.set_paused(true);
            bytes = bytes.max(WORLD_RESERVE);
        }
        scene.lock().park();
        gpu.parked.push_back(ParkedPreview {
            tab,
            source,
            scene,
            preview: std::mem::take(&mut self.preview),
            streamer: self.streamer.take(),
            bytes,
        });
        gpu.trim_parked();
    }

    fn switch_preview(&mut self, id: u64) {
        // Take the destination first: an A/B swap needs room for only one parked scene.
        let cached = self.gpu.lock().take_parked(id);
        self.park_preview();
        self.active = Some(id);
        self.start_preview(cached);
    }

    fn begin_preview(&mut self) {
        self.start_preview(None);
    }

    fn start_preview(&mut self, cached: Option<ParkedPreview>) {
        self.streamer = None;
        self.stream_view = None;
        for tab in &mut self.tabs {
            tab.camera.settle_motion();
        }
        self.loader.cancel();
        self.thumbnail_loader.cancel();
        self.stop_flying();
        self.load_id += 1;
        self.gpu.lock().set_scene(None);
        self.scene_size = None;
        self.capture = None;
        self.preview = Preview::None;
        self.section_drag = None;
        self.section_hover = false;
        self.section_wheel_accum = 0.0;
        self.source = self
            .active_tab()
            .and_then(|tab| SourceVersion::read(&tab.path));
        if let Some(entry) = cached.filter(|entry| self.source.as_ref() == Some(&entry.source)) {
            entry
                .scene
                .lock()
                .set_lighting(self.preferences.lighting.frame());
            self.gpu.lock().set_scene(Some(entry.scene));
            self.preview = entry.preview;
            self.streamer = entry.streamer;
            if let Some(streamer) = &self.streamer {
                streamer.set_settings(self.preferences.world.clone());
                streamer.set_paused(false);
            } else {
                self.queue_thumbnails();
            }
            return;
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        tab.layers = None;
        tab.loaded = false;
        let path = tab.path.clone();
        if self.preferences.world.enabled && world::region_path(&path) {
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
        self.preview = Preview::Loading("Opening schematic", 0, 0);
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
        let options = self.preferences.preview_options();
        let (max_texture_side, upload) = {
            let scene = scene.lock();
            (
                scene.max_texture_side(),
                scene.upload_window(usize::from(options.thread_count.unwrap_or(1))),
            )
        };
        self.gpu.lock().set_scene(Some(Arc::clone(&scene)));
        self.loader.submit(move |packs, current| {
            let check = || current();
            let request = PreviewRequest {
                path: &path,
                layers: &layers,
                options,
                max_texture_side,
                solid: true,
            };
            let mut first_visible = true;
            let result = preview::decode(
                request,
                packs,
                check,
                |min, max| {
                    scene.lock().prepare(min, max);
                    dispatch.update(move |s, _| {
                        if s.load_id != load_id {
                            return false;
                        }
                        if let Some(tab) = s.active_tab_mut() {
                            if tab.interacted {
                                tab.camera.update_model_bounds(min, max);
                            } else {
                                tab.camera.set_model_bounds(min, max);
                            }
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
                    let permit = upload.acquire(bytes, &check)?;
                    check()?;
                    scene
                        .lock()
                        .attach(&batch, permit)
                        .map_err(|error| error.to_string())?;
                    if first_visible && !batch.parts.is_empty() {
                        first_visible = false;
                        dispatch.update(move |s, _| s.load_id == load_id);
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
            )
            .and_then(|metadata| {
                upload.drain(&check)?;
                scene.lock().finish(&metadata.info());
                Ok(metadata)
            });
            if check().is_err() {
                return;
            }
            dispatch.update(move |s, _| {
                if s.load_id != load_id {
                    return false;
                }
                match result {
                    Ok(metadata) => {
                        if let Some(tab) = s.active_tab_mut() {
                            tab.loaded = true;
                            tab.layers = Some((metadata.min_layer, metadata.max_layer));
                            let bounds = Bounds {
                                min: metadata.min_layer,
                                max: metadata.max_layer,
                            };
                            let section = tab.camera.section().unwrap_or_else(|| bounds.all());
                            tab.camera.set_section(bounds.section(section));
                            if tab.interacted {
                                tab.camera.update_model_bounds(metadata.min, metadata.max);
                            } else {
                                tab.camera.set_model_bounds(metadata.min, metadata.max);
                            }
                        }
                        s.preview = Preview::Ready(metadata);
                        s.queue_thumbnails();
                    }
                    Err(error) => s.fail_preview(error),
                }
                true
            });
        });
    }

    fn begin_stream(&mut self, layout: world::Layout) {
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
        let initial = self
            .active_tab()
            .is_some_and(|tab| !tab.loaded && !tab.interacted);
        let (focus, forward) = self
            .active_tab()
            .map(|tab| {
                let focus = if self.spectator {
                    tab.camera.eye_position()
                } else {
                    tab.camera.look_target()
                };
                let focus = if initial {
                    layout.opened_focus().unwrap_or(focus)
                } else {
                    focus
                };
                (focus, tab.camera.forward())
            })
            .unwrap_or(([0.0; 3], [0.0, 0.0, -1.0]));
        if initial {
            let (min, max) = world::initial_bounds(focus, self.preferences.world.block_radius());
            if let Some(tab) = self.active_tab_mut() {
                tab.camera.set_model_bounds(min, max);
                tab.camera.set_section(None);
            }
        }
        let options = self.preferences.preview_options();
        let start = world::Start {
            load_id,
            layout,
            settings: self.preferences.world.clone(),
            layers: &layers,
            scene: &scene,
            upload,
            dispatch,
            focus,
            forward,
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
            if let Some(index) = gpu.parked.iter().position(|entry| {
                entry
                    .streamer
                    .as_ref()
                    .is_some_and(|stream| stream.load_id == load_id)
            }) {
                match event {
                    Event::Failed { .. } => {
                        gpu.parked.remove(index);
                    }
                    Event::Paused { resident_bytes } => {
                        gpu.parked[index].bytes = resident_bytes.max(WORLD_RESERVE);
                        gpu.trim_parked();
                    }
                    _ => {}
                }
            }
            return false;
        }
        match event {
            Event::Paused { .. } => false,
            Event::Info {
                info,
                min_layer,
                max_layer,
                resident_bytes,
                ..
            } => {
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
                if let Some(tab) = self.active_tab_mut() {
                    tab.loaded = true;
                    if bounded {
                        tab.camera.update_model_bounds(info.min, info.max);
                    }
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
        if paths.is_empty() {
            return;
        }
        let (Some((device, queue)), Some(dispatch)) =
            (self.gpu.lock().device_queue(), self.dispatch.clone())
        else {
            return;
        };
        let directory = self.cache_dir.clone();
        let load_id = self.load_id;
        self.thumbnail_loader.submit(move |packs, current| {
            let Ok(cache) = ThumbnailCache::from_path(directory) else {
                return;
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
                    let renderer = renderer
                        .get_or_insert_with(|| ThumbnailRenderer::from_device(&device, &queue));
                    thumbnail(&source, &path, renderer, packs, &cache, current).ok()
                });
                if let Some(png) = png {
                    dispatch.update(move |s, _| {
                        if s.load_id != load_id {
                            return false;
                        }
                        if let Some(images) = &s.images {
                            s.thumbnails
                                .insert(path, images.load(Arc::<[u8]>::from(png)));
                        }
                        true
                    });
                }
            }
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
            self.spectator = true;
            self.look_previous = None;
            tx.focus(VIEWPORT, false);
        }
    }

    pub(crate) fn stop_flying(&mut self) {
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

    pub(crate) fn save_preferences(&mut self) {
        if let Some(streamer) = &self.streamer {
            streamer.set_settings(self.preferences.world.clone());
        }
        let enabled = self.preferences.world.enabled;
        let mesh = (
            self.preferences.preview.chunking_enabled,
            self.preferences.preview.chunk_size,
        );
        let mesh_changed = std::mem::replace(&mut self.mesh_settings, mesh) != mesh;
        if mesh_changed || enabled != self.world_enabled {
            self.gpu.lock().parked.clear();
            self.world_enabled = enabled;
            self.refresh_browser();
            let streaming = self.streamer.is_some();
            let region = self
                .active_tab()
                .is_some_and(|tab| world::region_path(&tab.path));
            if self.active.is_some() && (mesh_changed || streaming || region) {
                self.begin_preview();
            }
        }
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
                        s.gpu.lock().parked.clear();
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
                return true;
            }
            for action in [FlyForward, FlyBackward, FlyLeft, FlyRight, FlyUp, FlyDown] {
                if bound(action) {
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
            let factor = if bound(ZoomIn) { 0.88 } else { 1.12 };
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

    fn ready_app(section: Option<LayerRange>) -> App {
        let mut app = app_with_layers(0, 63);
        app.tabs[0].camera.set_section(section);
        app.preview = Preview::Ready(Metadata {
            block_count: 64,
            block_entity_count: 0,
            triangle_count: 128,
            min: [-0.5; 3],
            max: [15.5; 3],
            min_layer: 0,
            max_layer: 63,
            geometry_byte_length: 0,
            byte_length: 0,
            texture_count: 1,
            part_count: 1,
        });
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

    #[test]
    fn switching_tabs_reuses_gpu_geometry_until_the_source_changes() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let path = std::env::temp_dir().join(format!("{}.schematic", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"first").unwrap();
        let mut app = ready_app(Some(LayerRange::new(3, 9)));
        app.tabs[0].path = path.clone();
        app.source = SourceVersion::read(&path);
        app.next_tab = 1;
        let other = app.add_tab(0, Arc::new(Nearby::new(vec![path.with_extension("nbt")])));
        let scene = Arc::new(Mutex::new(LiveScene::new(&gpu.device, &gpu.queue)));
        scene.lock().prepare([0.0; 3], [15.0; 3]);
        app.gpu.lock().set_scene(Some(Arc::clone(&scene)));
        app.switch_preview(other);
        assert!(app.gpu.lock().scene().is_none());
        app.switch_preview(0);
        assert!(Arc::ptr_eq(&scene, &app.gpu.lock().scene().unwrap()));
        assert!(matches!(app.preview, Preview::Ready(_)));
        assert_eq!(app.tabs[0].layers, Some((0, 63)));
        assert_eq!(app.tabs[0].camera.section(), Some(LayerRange::new(3, 9)));
        app.switch_preview(other);
        std::fs::write(&path, b"replacement").unwrap();
        app.switch_preview(0);
        assert!(app.gpu.lock().scene().is_none());
        assert!(matches!(app.preview, Preview::Loading(..)));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn inactive_budget_evicts_the_least_recent_scene_and_home_releases_the_rest() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(None);
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let path = std::env::current_exe().unwrap();
        let Preview::Ready(mut metadata) = std::mem::take(&mut app.preview) else {
            unreachable!()
        };
        metadata.byte_length = PARKED_BYTES / 2;
        let scenes = [0, 1, 2].map(|id| {
            app.tabs[0].id = id;
            app.active = Some(id);
            app.source = SourceVersion::read(&path);
            app.preview = Preview::Ready(metadata.clone());
            let scene = Arc::new(Mutex::new(factory.fork()));
            let weak = Arc::downgrade(&scene);
            app.gpu.lock().set_scene(Some(scene));
            app.park_preview();
            weak
        });
        assert!(scenes[0].upgrade().is_none());
        assert!(scenes[1].upgrade().is_some() && scenes[2].upgrade().is_some());
        app.home();
        assert!(scenes.iter().all(|scene| scene.upgrade().is_none()));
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
        wheel_up.wheel_zoom(120.0);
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
        wheel_down.wheel_zoom(-120.0);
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
        wheel_up.wheel_zoom(120.0);
        let mut inverted_down = ready_app(None);
        inverted_down.preferences.set_invert_scroll(true);
        inverted_down.wheel_zoom(-120.0);
        let mut inverted_up = ready_app(None);
        inverted_up.preferences.set_invert_scroll(true);
        inverted_up.wheel_zoom(120.0);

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
