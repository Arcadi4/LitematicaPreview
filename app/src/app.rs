use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use parking_lot::Mutex;
use rune::{Drag, Key, KeyEvent, Live, Phase, Tx, Waker, WheelEvent, wgpu};

use crate::browse::{self, BrowseSelection};
use crate::browse_thumbnail::{ThumbnailCache, ThumbnailSource};
use crate::loader::Loader;
use crate::preferences::{Action, Preferences};
use crate::preview::{self, Metadata, PreviewRequest};
use crate::render::camera::Camera;
use crate::render::capture::CaptureJob;
use crate::render::context::{LiveScene, ThumbnailRenderer};
use crate::section::{self, Bounds, DragKind, SectionDrag, Zone};
use crate::texture_packs::{TexturePack, TexturePackLibrary};
use crate::{file_dialog, formats, preferences_ui, preview_image, resources, update};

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

type Handler = Box<dyn FnOnce(&mut App, &mut Tx) -> bool + Send>;

/// Everything the window owns on Rune's GPU device, shared with the compositor so a device
/// release drops it before Rune makes a replacement device.
#[derive(Default)]
pub(crate) struct GpuResources {
    handles: Option<(wgpu::Device, wgpu::Queue)>,
    factory: Option<LiveScene>,
    scene: Option<Arc<Mutex<LiveScene>>>,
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
struct Dispatch {
    send: Sender<Handler>,
    wake: Waker,
}

impl Dispatch {
    fn update(&self, f: impl FnOnce(&mut App, &mut Tx) -> bool + Send + 'static) {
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
    /// Inclusive source block layers in the loaded schematic.
    pub layers: Option<(i32, i32)>,
    /// The current scene keeps hidden faces, so section cuts show solid caps.
    pub solid: bool,
    /// A solid scene is being built; do not start another.
    pub solid_pending: bool,
    nearby: Arc<Nearby>,
    nearby_index: usize,
}

struct Nearby {
    paths: Vec<PathBuf>,
    directory: Option<PathBuf>,
}

impl Nearby {
    fn new(paths: Vec<PathBuf>) -> Self {
        let directory = paths
            .first()
            .and_then(|path| path.parent())
            .filter(|parent| paths.iter().all(|path| path.parent() == Some(*parent)))
            .map(Path::to_path_buf);
        Self { paths, directory }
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
    pub(crate) page: Page,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: Option<u64>,
    pub(crate) preview: Preview,
    pub(crate) scene_size: Option<(u32, u32)>,
    pub(crate) capture: Option<Capture>,
    pub(crate) packs: Vec<TexturePack>,
    pub(crate) pack_busy: bool,
    pub(crate) choosing: bool,
    pub(crate) dropping: bool,
    pub(crate) spectator: bool,
    pub(crate) grid: bool,
    pub(crate) section_drag: Option<SectionDrag>,
    pub(crate) section_hover: bool,
    /// The rail's drawn rect, read by drag handlers for a stable y mapping.
    pub(crate) section_rail: Live<[f32; 4]>,
    section_wheel_accum: f32,
    pub(crate) drag_previous: [f32; 2],
    pub(crate) look_previous: Option<[f32; 2]>,
    pub(crate) demos: Vec<PathBuf>,
    pub(crate) thumbnails: HashMap<PathBuf, rune::Image>,
    pub(crate) gpu: Arc<Mutex<GpuResources>>,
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
        let auto_check_pending = preferences.auto_update && !cfg!(debug_assertions);
        let update_choice = (preferences.auto_update, preferences.update_source);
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
            scene_size: None,
            preferences_section: preferences_ui::PreferencesSection::default(),
            sidebar: rune_kit::shell::PaneState::new(216.0).range(176.0, 320.0),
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
            loader: Loader::new(),
            thumbnail_loader: Loader::new(),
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

    pub(crate) fn open_dialog(&mut self) {
        if self.choosing {
            return;
        }
        self.choosing = true;
        self.background(
            || {
                let extensions: Vec<_> = formats::EXTENSIONS.iter().map(|ext| &ext[1..]).collect();
                let paths = file_dialog::pick_files(
                    "Open Minecraft schematics",
                    "Minecraft schematics",
                    &extensions,
                );
                if paths.is_empty() {
                    return Ok(None);
                }
                let many = paths.len() > 1;
                let selection = browse::selection_for_picked(paths)?;
                Ok(Some((selection, many)))
            },
            |s, result, tx| {
                s.choosing = false;
                s.apply_selection(result, tx);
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
            layers: None,
            solid: false,
            solid_pending: false,
            nearby,
            nearby_index: index,
        });
        id
    }

    pub(crate) fn activate(&mut self, id: u64, tx: &mut Tx) {
        self.page = Page::Viewer;
        if self.active != Some(id) {
            self.active = Some(id);
            self.begin_preview();
        }
        tx.scroll_into_view_in("tab-strip", format!("tab-{id}"));
        if let Some((_, index)) = self.nearby() {
            tx.scroll_into_view_in("schematic-browser", format!("browse-{index}"));
        }
        tx.focus(VIEWPORT, false);
    }

    pub(crate) fn close_tab(&mut self, id: u64, tx: &mut Tx) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        self.tabs.remove(index);
        if self.active == Some(id) {
            if let Some(next) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                self.activate(next.id, tx);
            } else {
                self.active = None;
                self.begin_preview();
            }
        }
    }

    pub(crate) fn home(&mut self) {
        self.tabs.clear();
        self.active = None;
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

    fn begin_preview(&mut self) {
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
        if let Some(tab) = self.active_tab_mut() {
            tab.layers = None;
            tab.solid_pending = false;
        }
        let Some(path) = self.active_tab().map(|tab| tab.path.clone()) else {
            return;
        };
        let solid = self.active_tab().is_some_and(|tab| tab.solid);
        self.preview = Preview::Loading("Opening schematic", 0, 0);
        let forked = self.gpu.lock().factory().map(LiveScene::fork);
        let (Some(forked), Some(dispatch)) = (forked, self.dispatch.clone()) else {
            return;
        };
        let layers = match self.pack_library.layers() {
            Ok(layers) => layers,
            Err(error) => {
                self.preview = Preview::Failed(error);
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
                solid,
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
                            tab.layers = Some((metadata.min_layer, metadata.max_layer));
                            if let Some([low, high]) = tab.camera.section() {
                                let low = low.clamp(metadata.min_layer, metadata.max_layer);
                                let high = high.clamp(low, metadata.max_layer);
                                if low == metadata.min_layer && high == metadata.max_layer {
                                    tab.camera.clear_section();
                                } else {
                                    tab.camera.set_section(low, high);
                                }
                            }
                            if tab.interacted {
                                tab.camera.update_model_bounds(metadata.min, metadata.max);
                            } else {
                                tab.camera.set_model_bounds(metadata.min, metadata.max);
                            }
                        }
                        s.preview = Preview::Ready(metadata);
                        s.ensure_solid_scene();
                        s.queue_thumbnails();
                    }
                    Err(error) => {
                        s.gpu.lock().set_scene(None);
                        s.preview = Preview::Failed(error);
                    }
                }
                true
            });
        });
    }

    fn queue_thumbnails(&mut self) {
        let Some(window) = self.thumbnail_window().map(|window| window.to_vec()) else {
            return;
        };
        self.trim_thumbnails();
        let paths: Vec<_> = window
            .into_iter()
            .filter(|path| !self.thumbnails.contains_key(path))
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
        self.thumbnails
            .retain(|path, _| nearby.paths.contains(path));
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

    pub(crate) fn section(&self) -> Option<[i32; 2]> {
        self.active_tab()?.camera.section()
    }

    pub(crate) fn set_section(&mut self, low: i32, high: i32) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let (low, high) = (low.min(high), low.max(high));
        let low = low.clamp(bounds.min, bounds.max);
        let high = high.clamp(low, bounds.max);
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if low <= bounds.min && high >= bounds.max {
            tab.camera.clear_section();
        } else {
            tab.camera.set_section(low, high);
        }
        let active = tab.camera.section().is_some();
        if active {
            self.ensure_solid_scene();
        }
    }

    /// Rebuilds the scene with hidden faces kept, so the shader's section clip
    /// exposes solid cut surfaces instead of the hollow shell left by culling.
    /// The displayed scene stays live until the replacement finishes.
    fn ensure_solid_scene(&mut self) {
        if !matches!(self.preview, Preview::Ready(_)) {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.solid || tab.solid_pending || tab.camera.section().is_none() {
            return;
        }
        let Some(layers) = self.pack_library.layers().ok() else {
            return;
        };
        let (tab_id, path, options, load_id) = (
            tab.id,
            tab.path.clone(),
            self.preferences.preview_options(),
            self.load_id,
        );
        let Some(forked) = self.gpu.lock().factory().map(LiveScene::fork) else {
            return;
        };
        if self.gpu.lock().scene().is_none() {
            return;
        }
        let Some(dispatch) = self.dispatch.clone() else {
            return;
        };
        if let Some(tab) = self.active_tab_mut() {
            tab.solid_pending = true;
        }
        let scene = Arc::new(Mutex::new(forked));
        let (max_texture_side, upload) = {
            let scene = scene.lock();
            (
                scene.max_texture_side(),
                scene.upload_window(usize::from(options.thread_count.unwrap_or(1))),
            )
        };
        self.loader.submit(move |packs, current| {
            let check = || current();
            let request = PreviewRequest {
                path: &path,
                layers: &layers,
                options,
                max_texture_side,
                solid: true,
            };
            let result = preview::decode(
                request,
                packs,
                check,
                |min, max| {
                    scene.lock().prepare(min, max);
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
                    Ok(())
                },
                |_, _, _| {},
            )
            .and_then(|metadata| {
                upload.drain(&check)?;
                scene.lock().finish(&metadata.info());
                Ok(metadata)
            });
            if check().is_err() {
                return;
            }
            let swap = Arc::clone(&scene);
            dispatch.update(move |s, _| {
                if s.load_id != load_id || s.active != Some(tab_id) {
                    return false;
                }
                match result {
                    Ok(metadata) => {
                        s.gpu.lock().set_scene(Some(swap));
                        if let Some(tab) = s.active_tab_mut() {
                            tab.solid = true;
                            tab.solid_pending = false;
                            tab.layers = Some((metadata.min_layer, metadata.max_layer));
                        }
                        s.preview = Preview::Ready(metadata);
                    }
                    Err(error) => {
                        if let Some(tab) = s.active_tab_mut() {
                            tab.solid_pending = false;
                        }
                        s.notice = Some(format!("Could not build solid layer sections: {error}"));
                    }
                }
                true
            });
        });
    }

    pub(crate) fn reset_section(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.camera.clear_section();
        }
        self.section_drag = None;
    }

    pub(crate) fn adjust_section_edge(&mut self, high: bool, delta: i32) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let [low, top] = self.section().unwrap_or([bounds.min, bounds.max]);
        if high {
            self.set_section(low, (top + delta).clamp(low, bounds.max));
        } else {
            self.set_section((low + delta).clamp(bounds.min, top), top);
        }
    }

    pub(crate) fn limit_section_edge(&mut self, high: bool, to_max: bool) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let [low, top] = self.section().unwrap_or([bounds.min, bounds.max]);
        if high {
            self.set_section(low, if to_max { bounds.max } else { low });
        } else {
            self.set_section(if to_max { top } else { bounds.min }, top);
        }
    }

    pub(crate) fn set_section_edge(&mut self, high: bool, value: i32) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let [low, top] = self.section().unwrap_or([bounds.min, bounds.max]);
        if high {
            self.set_section(low, value.clamp(low, bounds.max));
        } else {
            self.set_section(value.clamp(bounds.min, top), top);
        }
    }

    /// Steps the free edge of the section by `delta` layers. A one-layer
    /// section moves as a whole; at a bound the other edge takes over.
    pub(crate) fn step_section(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let [low, high] = self.section().unwrap_or([bounds.min, bounds.max]);
        let step = if low == high {
            let layer = (low + delta).clamp(bounds.min, bounds.max);
            [layer, layer]
        } else if high < bounds.max {
            [low, (high + delta).clamp(low, bounds.max)]
        } else if low > bounds.min {
            [(low + delta).clamp(bounds.min, high), high]
        } else if delta < 0 {
            [bounds.min, bounds.max - 1]
        } else {
            return;
        };
        self.set_section(step[0], step[1]);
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
        let [current_low, current_high] = self.section().unwrap_or([bounds.min, bounds.max]);
        match drag.phase {
            Phase::Down => {
                if drag.clicks == 2 {
                    self.reset_section();
                    tx.instant();
                    return;
                }
                let full = self.section().is_none();
                let (kind, mut fine, mut absolute, mut start_low, mut start_high) = if full {
                    match section::zone(y, bounds.min, bounds.max, bounds, rail_h) {
                        Zone::HighCap => (DragKind::High, false, true, bounds.min, bounds.max),
                        Zone::LowCap => (DragKind::Low, false, true, bounds.min, bounds.max),
                        Zone::Body if y <= rail_h * 0.5 => {
                            (DragKind::Low, false, true, bounds.min, bounds.max)
                        }
                        Zone::Body => (DragKind::High, false, true, bounds.min, bounds.max),
                        Zone::Above | Zone::Below => {
                            (DragKind::High, false, true, bounds.min, bounds.max)
                        }
                    }
                } else {
                    match section::zone(y, current_low, current_high, bounds, rail_h) {
                        Zone::HighCap => (
                            DragKind::High,
                            section::is_fine(current_low, current_high),
                            !section::is_fine(current_low, current_high),
                            current_low,
                            current_high,
                        ),
                        Zone::LowCap => (
                            DragKind::Low,
                            section::is_fine(current_low, current_high),
                            !section::is_fine(current_low, current_high),
                            current_low,
                            current_high,
                        ),
                        Zone::Body => (
                            DragKind::Move,
                            section::is_fine(current_low, current_high),
                            false,
                            current_low,
                            current_high,
                        ),
                        Zone::Above => {
                            let layer = section::layer_at(y, bounds, rail_h);
                            self.set_section(current_low.min(layer), current_high.max(layer));
                            (DragKind::High, false, true, current_low, current_high)
                        }
                        Zone::Below => {
                            let layer = section::layer_at(y, bounds, rail_h);
                            self.set_section(current_low.min(layer), current_high.max(layer));
                            (DragKind::Low, false, true, current_low, current_high)
                        }
                    }
                };
                // On a one-layer section an edge drag splits the range; the
                // bar itself moves it. Both use the pointer's layer directly.
                if !full
                    && current_low == current_high
                    && !matches!(
                        section::zone(y, current_low, current_high, bounds, rail_h),
                        section::Zone::Above | section::Zone::Below
                    )
                {
                    if matches!(kind, DragKind::High | DragKind::Low) {
                        fine = false;
                        absolute = true;
                    } else {
                        fine = false;
                        absolute = false;
                    }
                    start_low = current_low;
                    start_high = current_high;
                }
                let key = match kind {
                    DragKind::High => "section-high",
                    DragKind::Low => "section-low",
                    DragKind::Move => "section-low",
                };
                tx.focus(key, false);
                self.section_drag = Some(SectionDrag {
                    kind,
                    fine,
                    absolute,
                    start_low,
                    start_high,
                    start_y: y,
                    rail_h,
                });
            }
            Phase::Move => {
                let Some(section_drag) = self.section_drag else {
                    return;
                };
                // A one-layer band has no span to preserve. Keep the grab
                // offset from the layer centre in pixels so the handle follows
                // the pointer instead of stepping from the pointer's layer.
                if section_drag.kind == DragKind::Move
                    && section_drag.start_low == section_drag.start_high
                {
                    let anchor =
                        section::edge_y(section_drag.start_low, bounds, section_drag.rail_h);
                    let offset = section_drag.start_y - anchor;
                    let layer = section::layer_at(y - offset, bounds, section_drag.rail_h)
                        .clamp(bounds.min, bounds.max);
                    self.set_section(layer, layer);
                    tx.instant();
                    return;
                }
                let (low, high) = if section_drag.absolute {
                    let layer = if section_drag.start_low == section_drag.start_high {
                        let anchor =
                            section::edge_y(section_drag.start_low, bounds, section_drag.rail_h);
                        let offset = section_drag.start_y - anchor;
                        section::layer_at(y - offset, bounds, section_drag.rail_h)
                    } else {
                        section::layer_at(y, bounds, section_drag.rail_h)
                    };
                    match section_drag.kind {
                        DragKind::High => (
                            section_drag.start_low,
                            layer.clamp(section_drag.start_low, bounds.max),
                        ),
                        DragKind::Low => (
                            layer.clamp(bounds.min, section_drag.start_high),
                            section_drag.start_high,
                        ),
                        DragKind::Move => (layer, layer),
                    }
                } else if section_drag.fine {
                    let delta = ((section_drag.start_y - y) / section::FINE_STEP).round() as i32;
                    match section_drag.kind {
                        DragKind::High => (
                            section_drag.start_low,
                            (section_drag.start_high + delta)
                                .clamp(section_drag.start_low, bounds.max),
                        ),
                        DragKind::Low => (
                            (section_drag.start_low + delta)
                                .clamp(bounds.min, section_drag.start_high),
                            section_drag.start_high,
                        ),
                        DragKind::Move => {
                            let span = section_drag.start_high - section_drag.start_low;
                            let low = (section_drag.start_low + delta)
                                .clamp(bounds.min, bounds.max - span);
                            (low, low + span)
                        }
                    }
                } else {
                    let anchor =
                        section::layer_at(section_drag.start_y, bounds, section_drag.rail_h);
                    let delta = section::layer_at(y, bounds, section_drag.rail_h) - anchor;
                    let span = section_drag.start_high - section_drag.start_low;
                    let low = (section_drag.start_low + delta).clamp(bounds.min, bounds.max - span);
                    (low, low + span)
                };
                self.set_section(low, high);
                tx.instant();
            }
            Phase::Up => {
                if drag.cancelled() {
                    if let Some(section_drag) = self.section_drag.take() {
                        self.set_section(section_drag.start_low, section_drag.start_high);
                    }
                } else {
                    self.section_drag = None;
                }
                tx.instant();
            }
        }
    }

    pub(crate) fn section_wheel(&mut self, wheel: &WheelEvent) -> bool {
        if self.section_bounds().is_none() || wheel.momentum {
            return wheel.momentum && self.section_bounds().is_some();
        }
        let dy = wheel.unrouted_dy.unwrap_or(wheel.dy);
        if dy == 0.0 {
            return false;
        }
        let magnitude = if wheel.mods.shift { 8 } else { 1 };
        let steps = if let Some(ticks) = wheel.ticks {
            (-ticks).round() as i32
        } else {
            self.section_wheel_accum += dy;
            let steps = (self.section_wheel_accum / 24.0).trunc() as i32;
            if steps != 0 {
                self.section_wheel_accum -= steps as f32 * 24.0;
            }
            -steps
        };
        if steps != 0 {
            self.step_section(steps * magnitude);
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
                self.open_dialog();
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
    packs: &mut preview::PackCache,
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
    use super::thumbnail_range;
    use super::*;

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
            layers: Some((min, max)),
            solid: false,
            solid_pending: false,
            nearby,
            nearby_index: 0,
        });
        app.active = Some(0);
        app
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
        app.set_section(-5, 30);
        assert_eq!(app.section(), None);
        app.set_section(15, 12);
        assert_eq!(app.section(), Some([12, 15]));
        app.set_section(30, 40);
        assert_eq!(app.section(), Some([20, 20]));
        app.reset_section();
        assert_eq!(app.section(), None);
    }

    #[test]
    fn stepping_from_full_starts_a_below_section_then_moves_one_layer() {
        let mut app = app_with_layers(10, 20);
        app.step_section(1);
        assert_eq!(app.section(), None);
        app.step_section(-1);
        assert_eq!(app.section(), Some([10, 19]));
        app.step_section(-20);
        assert_eq!(app.section(), Some([10, 10]));
        app.step_section(-1);
        assert_eq!(app.section(), Some([10, 10]));
        app.step_section(1);
        assert_eq!(app.section(), Some([11, 11]));
    }

    #[test]
    fn stepping_prefers_the_free_edge() {
        let mut app = app_with_layers(10, 20);
        app.set_section(10, 15);
        app.step_section(1);
        assert_eq!(app.section(), Some([10, 16]));
        app.set_section(15, 20);
        app.step_section(1);
        assert_eq!(app.section(), Some([16, 20]));
        app.step_section(-1);
        assert_eq!(app.section(), Some([15, 20]));
    }

    #[test]
    fn handle_steps_and_limits_stay_ordered() {
        let mut app = app_with_layers(10, 20);
        app.set_section(12, 18);
        app.adjust_section_edge(true, -5);
        assert_eq!(app.section(), Some([12, 13]));
        app.adjust_section_edge(false, 5);
        assert_eq!(app.section(), Some([13, 13]));
        app.set_section_edge(true, 20);
        assert_eq!(app.section(), Some([13, 20]));
        app.limit_section_edge(false, false);
        assert_eq!(app.section(), None);
    }

    #[test]
    fn dragging_the_top_handle_cuts_the_preview() {
        use rune::{Env, Runtime};

        let mut app = app_with_layers(0, 63);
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
        let mut rt = Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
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

        let [low, high] = rt.state.section().expect("the drag makes a section");
        assert_eq!(low, 0);
        assert!(high > 0 && high < 63, "high={high}");
        assert!(rt.presented("section-readout").is_some());
    }

    #[test]
    fn a_thin_section_opens_the_fine_ruler() {
        use rune::{Env, Runtime};

        let mut app = app_with_layers(0, 63);
        app.tabs[0].camera.set_section(37, 38);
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
        let mut rt = Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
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
        assert_eq!(rt.state.section(), Some([37, 39]));
        rt.pointer_up(x, y - 16.0);
        rt.frame(0.0);
        assert!(rt.presented("section-ruler").is_none());
        assert!(rt.presented("section-readout").is_some());
    }

    #[test]
    fn clicking_the_full_band_leaves_the_section_unchanged() {
        use rune::{Env, Runtime};

        let mut app = app_with_layers(0, 63);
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
        let mut rt = Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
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
        use rune::{Env, Runtime};

        let mut app = app_with_layers(0, 63);
        app.tabs[0].camera.set_section(37, 37);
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
        let mut rt = Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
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
        let [low, high] = rt.state.section().expect("the drag keeps a section");
        assert_eq!(low, 37);
        assert!(high > 37, "the top edge must split upward: {high}");
    }

    #[test]
    fn dragging_a_single_layer_moves_it_with_the_pointer() {
        use rune::{Env, Runtime};

        let mut app = app_with_layers(0, 63);
        app.tabs[0].camera.set_section(37, 37);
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
        let mut rt = Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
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
            Some([37, 37]),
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
        let [low, high] = rt.state.section().expect("the drag keeps a section");
        assert_eq!(low, high, "a one-layer section stays one layer");
        assert!(low < 37, "the layer follows the pointer down: {low}");
        assert!(rt.presented("section-ruler").is_some());
    }

    #[test]
    fn wheeling_over_the_rail_steps_the_section() {
        use rune::{Env, Runtime};

        let mut app = app_with_layers(0, 63);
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
        let mut rt = Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let x = rail[0] + rail[2] * 0.5;
        let y = rail[1] + rail[3] * 0.5;

        rt.wheel_event(
            WheelEvent::new(0.0, 24.0)
                .at(x, y)
                .phase(rune::GesturePhase::Moved),
        );
        rt.frame(0.0);
        assert_eq!(rt.state.section(), Some([0, 62]));
    }

    #[test]
    fn a_single_layer_hover_picker_selects_another_layer() {
        use rune::{Env, Runtime};

        let mut app = app_with_layers(0, 63);
        app.tabs[0].camera.set_section(37, 37);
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
        let mut rt = Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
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
        assert_eq!(rt.state.section(), Some([35, 35]));

        rt.pointer_move(10.0, 10.0);
        rt.frame(0.0);
        assert!(rt.presented("section-ruler").is_none());
        assert!(rt.presented("section-readout").is_none());
    }

    #[test]
    fn wheel_steps_one_layer_and_shift_steps_eight() {
        let mut app = app_with_layers(10, 20);
        app.set_section(10, 15);

        let mut wheel = WheelEvent::new(0.0, -24.0);
        wheel.ticks = None;
        assert!(app.section_wheel(&wheel));
        assert_eq!(app.section(), Some([10, 16]));

        app.set_section(10, 19);
        let mut wheel = WheelEvent::new(0.0, 24.0);
        wheel.ticks = Some(1.0);
        wheel.mods.shift = true;
        assert!(app.section_wheel(&wheel));
        assert_eq!(app.section(), Some([10, 11]));
    }
}
