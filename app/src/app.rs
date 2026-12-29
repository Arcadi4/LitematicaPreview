use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use litematica_preview_core::Liquid;
use litematica_shaderpack::options::Options;
use litematica_shaderpack::pack::Pack;
use litematica_shaderpack::source::World as ShaderWorld;
use parking_lot::Mutex;
use rune::{
    Drag, Key, KeyEvent, Live, Phase, PhysicalInput, PhysicalKeyCode, PointerPress, TextEdit, Tx,
    Waker, WheelEvent, wgpu,
};

use crate::browse_thumbnail::FileVersion;
use crate::diorama::Diorama;
use crate::library::{self, Item, Library, Request};
use crate::loader::Loader;
use crate::packs_ui::PackUi;
use crate::preferences::{Action, HoldKey, Preferences};
use crate::preview::{self, Metadata, PreviewRequest};
use crate::render::camera::Camera;
use crate::render::capture::CaptureJob;
use crate::render::context::LiveScene;
use crate::resources::Demo;
use crate::section::{self, Bounds, Edge, HiddenLiquids, LayerRange, Mode, Rail};
use crate::shader_packs::{ShaderPackLibrary, ShaderPackState};
use crate::shader_packs_ui::{ShaderStatus, ShaderUi};
use crate::source::{Source, World};
use crate::texture_packs::{TexturePack, TexturePackLibrary};
use crate::thumbnails::Thumbnails;
use crate::watch::{Changes, FileWatch};
use crate::world::{self, Event};
use crate::{formats, library_ui, preferences_ui, preview_image, resources, update};

mod preference_writer;

pub(crate) const VIEWPORT: &str = "schematic-viewport";
pub(crate) const SECTION_ENTRY: &str = "section-entry";
/// Rows above and below the ones on screen that get thumbnails too.
const THUMBNAIL_ROWS_BEYOND: usize = 12;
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
    File(Source),
    World(World),
}

impl CacheKey {
    fn new(source: &Source, streaming: bool) -> Self {
        match source.world() {
            Some(world) if streaming => Self::World(world),
            _ => Self::File(source.clone()),
        }
    }

    fn version(&self) -> Result<FileVersion, String> {
        match self {
            Self::File(source) => source_version(source),
            Self::World(world) => world.version(),
        }
    }
}

pub(crate) fn source_version(source: &Source) -> Result<FileVersion, String> {
    source
        .version()
        .map_err(|error| {
            t!(
                "app.source.inspect_failed",
                path = source.location(),
                error = error
            )
        })?
        .ok_or_else(|| t!("app.source.not_found", path = source.location()))
}

fn texture_layers(library: Option<&TexturePackLibrary>) -> Result<Vec<preview::PackLayer>, String> {
    library.map_or_else(|| Ok(Vec::new()), TexturePackLibrary::layers)
}

struct ParkedPreview {
    key: CacheKey,
    source: Option<FileVersion>,
    noticed: Option<Option<FileVersion>>,
    scene: Arc<Mutex<LiveScene>>,
    preview: Preview,
    streamer: Option<world::Streamer>,
    world_layers: Option<(i32, i32)>,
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
    /// Load id and bytes admitted so far, including uploads not yet submitted.
    active_file: Option<(u64, usize)>,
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
        self.set_scene(None);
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

    fn parked_limit(&self) -> usize {
        let active = self.active_file.map_or(0, |(_, bytes)| bytes);
        crate::memory::parked_budget().min(crate::memory::resident_budget().saturating_sub(active))
    }

    fn admit_file(&mut self, id: u64, bytes: usize) -> bool {
        if let Some((active, total)) = &mut self.active_file
            && *active == id
        {
            *total = total.saturating_add(bytes);
            if !self.parked.is_empty() && self.parked_limit() < crate::memory::parked_budget() {
                self.trim_parked();
            }
            return true;
        }
        let limit = self.parked_limit();
        let Some(entry) = self
            .parked
            .iter_mut()
            .find(|entry| entry.loading && entry.load_id == id)
        else {
            return false;
        };
        entry.bytes = entry.bytes.saturating_add(bytes);
        if entry.bytes > limit {
            self.discard_loading(id);
            return false;
        }
        self.trim_parked();
        true
    }

    fn trim_parked(&mut self) {
        let budget = self.parked_limit();
        if budget == 0 {
            self.parked.clear();
            return;
        }
        self.parked.retain(|entry| entry.bytes <= budget);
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

    pub(crate) fn scene(&self) -> Option<Arc<Mutex<LiveScene>>> {
        self.scene.clone()
    }

    pub(crate) fn set_scene(&mut self, scene: Option<Arc<Mutex<LiveScene>>>) {
        self.scene = scene;
        self.active_file = None;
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
    ShaderPacks,
}

pub(crate) struct Tab {
    pub id: u64,
    pub tab_token: String,
    pub source: Source,
    pub schematic_dimension: ShaderWorld,
    pub camera: Camera,
    pub interacted: bool,
    /// Whether the first preview payload has framed this tab.
    pub loaded: bool,
    /// Inclusive source block layers in the loaded schematic, or in the world's dimension.
    pub layers: Option<(i32, i32)>,
    /// The highest source block layer loaded in the streamed world.
    pub highest: Option<i32>,
    /// The world this tab streams, when `source` is one of its regions.
    pub world: Option<World>,
}

impl Tab {
    pub(crate) fn is_schematic(&self) -> bool {
        match &self.source {
            Source::Demo(_) => true,
            Source::Woodlands(..) => false,
            // A loose region or one opened without streaming has no world.
            Source::File(path) => path
                .extension()
                .is_some_and(|extension| !extension.eq_ignore_ascii_case("mca")),
        }
    }

    pub(crate) fn title(&self) -> String {
        self.world
            .as_ref()
            .map_or_else(|| self.source.title(), World::title)
    }

    pub(crate) fn location(&self) -> String {
        self.world
            .as_ref()
            .map_or_else(|| self.source.location(), World::location)
    }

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

    /// Framing keeps the tab's lens, even when chosen before the first terrain arrived.
    fn enter_world(&mut self, focus: [f32; 3], radius: f32) {
        let in_world = self.world.is_some() || self.camera.is_world();
        let cut = self.camera.section().filter(|_| in_world);
        self.camera
            .set_world(focus, radius, self.camera.is_orthographic());
        self.camera.set_section(cut);
    }

    fn set_world_layers(&mut self, (min, max): (i32, i32)) {
        self.layers = Some((min, max));
        let bounds = Bounds { min, max };
        let cut = self.camera.section();
        self.camera
            .set_section(cut.and_then(|cut| bounds.ceiling(cut.high)));
    }

    /// Starts over with `camera`, keeping what this tab hides.
    fn replace_camera(&mut self, camera: Camera) {
        let hidden = self.camera.hidden_liquids();
        self.camera = camera;
        self.camera.set_hidden_liquids(hidden);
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

enum Notice {
    Message(String),
    ImageCopied,
    ImageSaved,
    InvalidImage,
    InvalidFolder,
}

impl Notice {
    fn text(&self) -> &str {
        match self {
            Self::Message(message) => message,
            Self::ImageCopied => t!("app.capture.copied"),
            Self::ImageSaved => t!("app.capture.saved"),
            Self::InvalidImage => t!("app.capture.cannot_copy"),
            Self::InvalidFolder => t!("app.dialog.invalid_folder"),
        }
    }
}

/// A layer being typed into the rail's readout.
pub(crate) struct SectionEntry {
    pub edge: Edge,
    pub edit: TextEdit,
    pub invalid: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FlightKey {
    Key(Option<PhysicalKeyCode>),
    Modifier(HoldKey),
}

pub(crate) struct App {
    pub(crate) preferences: Preferences,
    pub(crate) preferences_path: PathBuf,
    pub(crate) preference_writer: preference_writer::PreferenceWriter,
    pub(crate) update_mode: update::Mode,
    pub(crate) update_state: update::State,
    pub(crate) dismissed_update: Option<String>,
    pub(crate) recording: Option<Action>,
    pub(crate) recording_modifier: Option<rune::PhysicalKeyCode>,
    pub(crate) reset_confirming: bool,
    /// A new message takes precedence over the current toast until the next poll.
    pub(crate) notice: Option<String>,
    pub(crate) reduced_motion: Cell<bool>,
    notice_shown: Option<Notice>,
    /// Poll clock time when the current toast first appeared.
    notice_since: Option<f64>,
    pub(crate) preferences_section: preferences_ui::PreferencesSection,
    pub(crate) sidebar: rune_kit::shell::PaneState,
    pub(crate) library: Library,
    pub(crate) library_filter: Option<TextEdit>,
    pub(crate) library_menu: rune_kit::MenuState,
    pub(crate) camera_menu: rune_kit::MenuState,
    pub(crate) view_menu: rune_kit::MenuState,
    pub(crate) dimension_menu: rune_kit::MenuState,
    /// The tree row whose menu is open, and where.
    pub(crate) row_menu: Option<(String, PointerPress)>,
    browse_direction: isize,
    pub(crate) page: Page,
    /// Only the latest open, tab selection or page change may take focus.
    navigation_epoch: u64,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: Option<u64>,
    pub(crate) preview: Preview,
    pub(crate) materials: crate::materials::Materials,
    streamer: Option<world::Streamer>,
    /// Layers of the dimension `streamer` shows.
    world_layers: Option<(i32, i32)>,
    active_key: Option<CacheKey>,
    pub(crate) source: Option<FileVersion>,
    pub(crate) source_changed: bool,
    /// The change last reported for this preview, so a closed notice stays closed until the
    /// next one. A version of `None` means the file is gone.
    noticed: Option<Option<FileVersion>>,
    scene_visible: bool,
    cacheable: bool,
    projections: [bool; 2],
    /// Streaming switch at the last load, so toggling it reloads the tab.
    world_enabled: bool,
    /// Last view sent to the worker.
    stream_view: Option<StreamView>,
    pub(crate) scene_size: Option<(u32, u32)>,
    pub(crate) capture: Option<Capture>,
    copy_button: rune_kit::CopyButtonState,
    /// Only the latest press may write its PNG or report a clipboard result.
    copy_epoch: u64,
    /// Changing previews hides confirmation without cancelling an in-flight copy.
    copy_from_current_preview: bool,
    pub(crate) packs: Vec<TexturePack>,
    pub(crate) textures_bypassed: bool,
    pub(crate) pack_order: rune_kit::SortableState,
    pub(crate) texture_ui: PackUi,
    pub(crate) pack_busy: Option<String>,
    pub(crate) shader_library: ShaderPackLibrary,
    pub(crate) shader_packs: ShaderPackState,
    /// What the active pack offers, once it has been read.
    pub(crate) shader_options: Option<Arc<Options>>,
    /// Draws the preview. `None` is the built-in lighting.
    pub(crate) shader_pack: Option<Arc<Pack>>,
    pub(crate) shader_status: ShaderStatus,
    pub(crate) shader_ui: ShaderUi,
    pub(crate) choosing: bool,
    pub(crate) dropping: bool,
    pub(crate) spectator: bool,
    pub(crate) grid: bool,
    pub(crate) section_drag: Option<section::Drag>,
    pub(crate) section_hover: bool,
    pub(crate) section_entry: Option<SectionEntry>,
    /// The rail's drawn rect, read by drag handlers for a stable y mapping.
    pub(crate) section_rail: Live<[f32; 4]>,
    section_wheel_accum: f32,
    pub(crate) drag_previous: [f32; 2],
    drag_height: f64,
    pub(crate) look_previous: Option<[f32; 2]>,
    pub(crate) diorama: Diorama,
    pub(crate) thumbnails: Thumbnails,
    /// Ids of the schematic rows on screen.
    rows_on_screen: HashSet<String>,
    rows_moved: bool,
    pub(crate) gpu: Arc<Mutex<GpuResources>>,
    /// Parsed texture packs shared by the loader, the thumbnails and every region stream.
    pub(crate) parsed_packs: preview::PackCache,
    loader: Loader,
    loader_job: Option<u64>,
    /// Sources whose scenes outgrew the parked budget, so they are not preloaded again.
    oversized: HashMap<Source, FileVersion>,
    pub(crate) images: Option<rune::ImageCache>,
    pub(crate) logo: Option<rune::Image>,
    cache_dir: PathBuf,
    file_watch: FileWatch,
    pub(crate) pack_library: TexturePackLibrary,
    send: Sender<Handler>,
    receive: Receiver<Handler>,
    pub(crate) dispatch: Option<Dispatch>,
    pending_paths: Vec<PathBuf>,
    next_tab: u64,
    next_load: u64,
    load_id: u64,
    load_started: Option<Instant>,
    load_cost: Duration,
    last_poll: Option<f64>,
    movement: HashSet<(Action, FlightKey)>,
    pub(crate) started: bool,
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
        // Unit tests must neither read the user's language choice nor overwrite preferences.
        #[cfg(test)]
        let preferences_path = std::env::temp_dir().join(format!("{}.json", uuid::Uuid::new_v4()));
        #[cfg(not(test))]
        let preferences_path = data_dir.join("preferences.json");
        let (preferences, mut notice) = match Preferences::load(&preferences_path) {
            Ok(value) => (value, None),
            Err(error) => (Preferences::default(), Some(error)),
        };
        preferences.language.apply();
        let pack_library = TexturePackLibrary::new(data_dir.join("Texture Packs"));
        let packs = pack_library
            .state()
            .map(|state| state.packs)
            .unwrap_or_else(|error| {
                notice = Some(error);
                Vec::new()
            });
        let shader_library = ShaderPackLibrary::new(data_dir.join("Shader Packs"));
        let shader_packs = shader_library.state().unwrap_or_else(|error| {
            notice = Some(error);
            ShaderPackState::default()
        });
        let (send, receive) = mpsc::channel();
        let parsed_packs = preview::PackCache::new();
        let auto_check_pending = preferences.auto_update && !cfg!(debug_assertions);
        let update_choice = (preferences.auto_update, preferences.update_source);
        let world_enabled = preferences.world.enabled;
        Self {
            diorama: Diorama::new(preferences.world.sun_minute),
            projections: [
                preferences.schematic_orthographic,
                preferences.world_orthographic,
            ],
            preferences,
            preferences_path,
            preference_writer: Default::default(),
            update_mode: update::Mode::current(),
            update_state: update::State::Idle,
            dismissed_update: None,
            recording: None,
            recording_modifier: None,
            reset_confirming: false,
            notice,
            reduced_motion: Cell::new(false),
            notice_shown: None,
            notice_since: None,
            page: Page::Viewer,
            navigation_epoch: 0,
            tabs: Vec::new(),
            active: None,
            preview: Preview::None,
            materials: Default::default(),
            streamer: None,
            world_layers: None,
            active_key: None,
            source: None,
            source_changed: false,
            noticed: None,
            scene_visible: false,
            cacheable: true,
            world_enabled,
            stream_view: None,
            scene_size: None,
            preferences_section: preferences_ui::PreferencesSection::default(),
            sidebar: rune_kit::shell::PaneState::new(232.0).range(200.0, 440.0),
            library: Library::default(),
            library_filter: None,
            library_menu: rune_kit::MenuState::default(),
            camera_menu: rune_kit::MenuState::new(),
            view_menu: rune_kit::MenuState::new(),
            dimension_menu: rune_kit::MenuState::new(),
            row_menu: None,
            browse_direction: 1,
            capture: None,
            copy_button: rune_kit::CopyButtonState::new(),
            copy_epoch: 0,
            copy_from_current_preview: false,
            packs,
            textures_bypassed: false,
            pack_order: rune_kit::SortableState::new(),
            texture_ui: PackUi::default(),
            pack_busy: None,
            shader_library,
            shader_packs,
            shader_options: None,
            shader_pack: None,
            shader_status: ShaderStatus::default(),
            shader_ui: ShaderUi::default(),
            choosing: false,
            dropping: false,
            spectator: false,
            grid: false,
            section_drag: None,
            section_hover: false,
            section_entry: None,
            section_rail: Live::new([0.0; 4]),
            section_wheel_accum: 0.0,
            drag_previous: [0.0; 2],
            drag_height: 0.0,
            look_previous: None,
            thumbnails: Thumbnails::new(),
            rows_on_screen: HashSet::new(),
            rows_moved: false,
            gpu: Arc::new(Mutex::new(GpuResources::default())),
            loader: Loader::new(parsed_packs.clone()),
            loader_job: None,
            oversized: HashMap::new(),
            parsed_packs,
            images: None,
            logo: None,
            cache_dir,
            file_watch: FileWatch::default(),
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

    pub(crate) fn apply_language(&mut self) {
        let was_chinese = crate::i18n::is_chinese();
        self.preferences.language.apply();
        self.library.refresh_language();
        // Only preformatted toasts cannot be redrawn in the new language.
        if was_chinese != crate::i18n::is_chinese()
            && (self.notice.is_some() || matches!(self.notice_shown, Some(Notice::Message(_))))
        {
            self.dismiss_notice();
        }
    }

    pub(crate) fn setup(&mut self, wake: Waker) {
        let images = rune::ImageCache::new(wake.clone());
        self.logo = Some(images.load(resources::APP_ICON));
        self.images = Some(images);
        let dispatch = Dispatch {
            send: self.send.clone(),
            wake,
        };
        self.dispatch = Some(dispatch.clone());
        let changed = dispatch.clone();
        self.file_watch.start(move |changes| {
            changed.update(move |s, _| {
                s.apply_file_changes(&changes);
                false
            });
        });
        let gpu = Arc::clone(&self.gpu);
        self.thumbnails.start(
            Box::new(move || gpu.lock().device_queue()),
            self.parsed_packs.clone(),
            self.cache_dir.clone(),
            move |answer| {
                dispatch.update(move |s, _| {
                    let Some(images) = &s.images else {
                        return false;
                    };
                    s.thumbnails.finish(answer, images)
                });
            },
        );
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
            if let Some(folder) = self.preferences.library_folder.clone() {
                self.open_library(folder, false);
            }
            self.pending_paths.extend(crate::initial_paths());
            self.apply_shader_pack();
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
        self.watch_files();
        changed |= self.expire_notice(now, tx);
        changed |= self.copy_button.poll(now);
        changed |= self.poll_shader_options(now, tx);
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
            let held = |action| self.movement.iter().any(|(key, _)| *key == action);
            let axis = |plus, minus| f32::from(held(plus)) - f32::from(held(minus));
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
        let mut arrived = false;
        if let Some(camera) = self.active_tab_mut().map(|tab| &mut tab.camera) {
            arrived = camera.is_animating();
            changed |= camera.advance(now);
            if camera.is_animating() {
                arrived = false;
                tx.wake_after(std::time::Duration::from_millis(16));
            }
        }
        if arrived {
            self.reground();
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
        if self.rows_moved {
            self.queue_thumbnails();
        }
        changed
    }

    pub(crate) fn notice_text(&self) -> Option<&str> {
        self.notice
            .as_deref()
            .or_else(|| self.notice_shown.as_ref().map(Notice::text))
    }

    pub(crate) fn dismiss_notice(&mut self) {
        self.notice = None;
        self.notice_shown = None;
        self.notice_since = None;
    }

    fn show_notice(&mut self, notice: Notice) {
        self.notice = None;
        self.notice_shown = Some(notice);
        self.notice_since = None;
    }

    fn expire_notice(&mut self, now: f64, tx: &mut Tx) -> bool {
        if let Some(message) = self.notice.take() {
            self.show_notice(Notice::Message(message));
        }
        if self.notice_shown.is_none() {
            return false;
        }
        let since = *self.notice_since.get_or_insert(now);
        let left = since + NOTICE_SECONDS - now;
        if left > 0.0 {
            tx.wake_after(std::time::Duration::from_secs_f64(left));
            return false;
        }
        self.dismiss_notice();
        tx.animated();
        true
    }

    pub(crate) fn background<T: Send + 'static>(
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
                    .unwrap_or_else(|_| Err(t!("app.task.stopped").into()));
                dispatch.update(move |s, tx| {
                    // Rune lands commits no input caused at once; these answer the user's action.
                    tx.animated();
                    apply(s, result, tx);
                    true
                });
            })
        {
            self.notice = Some(t!("app.task.start_failed", error = error));
        }
    }

    pub(crate) fn set_gpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let factory = LiveScene::new(device, queue);
        self.gpu.lock().install(device, queue, factory);
        self.thumbnails.gpu_changed();
        self.reap_loader();
        if self.active.is_some() {
            self.begin_preview();
        } else {
            self.queue_thumbnails();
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
        if !tab.camera.has_bounds() {
            return None;
        }
        tab.interacted = true;
        Some(&mut tab.camera)
    }

    fn pick(&self, point: [f32; 2]) -> Option<[f64; 3]> {
        let stream = self.streamer.as_ref()?;
        let camera = &self.active_tab()?.camera;
        let (origin, ray) = camera.ray(point);
        stream.pick(origin, ray, ceiling(camera), camera.hidden_liquids())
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

    /// Moves the pivot along the view to the terrain that a cut or hidden liquid leaves in
    /// sight, because loading, shadows and orbiting centre on it. The picture stays the same.
    /// A moving camera catches up once it arrives, and a flying one when it lands. In a view
    /// nobody has touched, the first terrain sets the height instead.
    fn reground(&mut self) {
        let spectator = self.spectator;
        let Some(tab) = self.active_tab_mut().filter(|tab| tab.camera.is_world()) else {
            return;
        };
        if !tab.interacted && !tab.camera.is_home_grounded() {
            return;
        }
        tab.interacted = true;
        if spectator || tab.camera.is_animating() {
            return;
        }
        let height = tab.camera.focus()[1];
        let height = ceiling(&tab.camera).map_or(height, |top| height.min(f64::from(top) + 0.5));
        self.ground_pivot(height);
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
        self.release_flight(tx);
        self.choosing = true;
        tx.open_files(
            rune::FileDialogOptions {
                title: t!("app.dialog.open_schematics").into(),
                ..Default::default()
            }
            .filter(t!("app.dialog.schematics"), formats::EXTENSIONS),
            |s: &mut App, result, _| {
                s.choosing = false;
                match result {
                    Ok(Some(paths)) => s.open_paths(paths),
                    Ok(None) => (),
                    Err(error) => s.notice = Some(error.to_string()),
                }
            },
        );
    }

    pub(crate) fn open_folder(&mut self, tx: &mut Tx) {
        self.choose_folder(t!("app.dialog.open_folder"), tx, Self::show_folder);
    }

    pub(crate) fn choose_launch_folder(&mut self, tx: &mut Tx) {
        self.choose_folder(t!("app.dialog.launch_folder"), tx, |s, folder| {
            s.set_launch_folder(Some(folder.clone()));
            if s.library.root().is_none() {
                s.open_library(folder, false);
            }
        });
    }

    fn choose_folder(&mut self, title: &str, tx: &mut Tx, chosen: fn(&mut App, PathBuf)) {
        if self.choosing {
            return;
        }
        self.release_flight(tx);
        self.choosing = true;
        tx.open_folder(
            rune::FileDialogOptions {
                title: title.into(),
                ..Default::default()
            },
            move |s: &mut App, result, _| {
                s.choosing = false;
                match result {
                    Ok(Some(folder)) => chosen(s, folder),
                    Ok(None) => (),
                    Err(error) => s.notice = Some(error.to_string()),
                }
            },
        );
    }

    /// Sets the folder the app starts with, or none.
    pub(crate) fn set_launch_folder(&mut self, folder: Option<PathBuf>) {
        if folder
            .as_ref()
            .is_some_and(|folder| folder.to_str().is_none())
        {
            self.show_notice(Notice::InvalidFolder);
            return;
        }
        self.preferences.library_folder = folder;
        self.save_preferences();
    }

    pub(crate) fn open_demos(&mut self, tx: &mut Tx) {
        self.list(Library::demos());
        let tabs = Demo::ALL.map(|demo| self.add_tab(Source::Demo(demo), None));
        self.activate(tabs[0], tx);
    }

    pub(crate) fn open_world_demo(&mut self, tx: &mut Tx) {
        self.list(Library::woodlands(self.preferences.world.enabled));
        self.open_demo_dimension(ShaderWorld::Overworld, tx);
    }

    fn open_demo_dimension(&mut self, dimension: ShaderWorld, tx: &mut Tx) {
        let start = Source::Woodlands(dimension, resources::woodlands_start(dimension));
        let streaming = self.preferences.world.enabled;
        let id = self.add_tab(start, streaming.then_some(World::Woodlands(dimension)));
        self.activate(id, tx);
    }

    pub(crate) fn open_paths(&mut self, paths: Vec<PathBuf>) {
        self.navigation_epoch += 1;
        let epoch = self.navigation_epoch;
        self.background(
            move || library::resolve(paths),
            move |s, request, tx| match request {
                Ok(Request::Folder(root)) => {
                    if s.navigation_epoch == epoch {
                        s.show_folder(root);
                    }
                }
                Ok(Request::Files { open, list }) => s.open_files(open, list, epoch, tx),
                Err(error) => s.notice = Some(error),
            },
        );
    }

    fn open_files(&mut self, open: Vec<PathBuf>, list: Vec<PathBuf>, epoch: u64, tx: &mut Tx) {
        let current = self.navigation_epoch == epoch;
        let streaming = self.preferences.world.enabled;
        let library = Library::files(list, streaming);
        let mut first = None;
        let mut worlds = HashSet::new();
        for source in open.into_iter().map(Source::File) {
            let world = (streaming.then(|| library.world_of(&source))).flatten();
            // Its other regions would only move the tab again.
            if world
                .as_ref()
                .is_some_and(|world| !worlds.insert(world.clone()))
            {
                continue;
            }
            if current {
                let id = self.open_region_or_tab(source, world);
                first.get_or_insert(id);
            } else {
                // A late request must not move an already open world to another region.
                self.add_tab(source, world);
            }
        }
        if let Some(id) = first {
            self.list(library);
            self.activate(id, tx);
        }
    }

    /// Shows `library` in the sidebar unless an opened folder is there.
    fn list(&mut self, library: Library) {
        if self.library.root().is_none() {
            self.library = library;
            self.library_filter = None;
        }
    }

    /// Opens a folder someone asked for, where they can see it.
    fn show_folder(&mut self, root: PathBuf) {
        self.open_page(Page::Viewer);
        self.sidebar.set_open(true);
        self.open_library(root, true);
    }

    /// Opens a folder in the sidebar. With `open_single`, the only item in it opens too.
    pub(crate) fn open_library(&mut self, root: PathBuf, open_single: bool) {
        self.library = Library::folder(root, self.preferences.world.enabled);
        self.library_filter = None;
        self.scan_library(open_single);
    }

    pub(crate) fn close_library(&mut self, tx: &mut Tx) {
        self.library = Library::default();
        self.library_filter = None;
        self.follow_tab(tx);
    }

    /// Picks up files that were added, removed or edited outside the app.
    pub(crate) fn rescan_library(&mut self) {
        self.scan_library(false);
    }

    fn watch_files(&mut self) {
        // The game saves an open world all the time. It is compared when the window gets the
        // focus instead, so that the offer to reload does not keep coming back.
        let folder = match &self.active_key {
            Some(CacheKey::File(Source::File(path))) => path.parent(),
            _ => None,
        };
        self.file_watch.watch(self.library.root(), folder);
    }

    fn apply_file_changes(&mut self, changes: &Changes) {
        if self.library.misses(changes) {
            self.rescan_library();
        } else {
            self.thumbnails.recheck();
            self.queue_thumbnails();
        }
        if matches!(self.active_key, Some(CacheKey::File(_))) {
            self.check_source();
        }
    }

    fn scan_library(&mut self, open_single: bool) {
        self.thumbnails.recheck();
        self.queue_thumbnails();
        let Some((root, token)) = self.library.begin_scan() else {
            return;
        };
        let cancelled = Arc::clone(&token);
        let auto_open = open_single.then_some(self.navigation_epoch);
        self.background(
            move || library::scan(&root, &cancelled),
            move |s, found, tx| {
                if s.library.finish_scan(&token) {
                    s.finish_scan(found, auto_open, tx);
                    if s.library.is_outdated() {
                        s.rescan_library();
                    }
                }
            },
        );
    }

    fn finish_scan(
        &mut self,
        found: Result<library::Scan, String>,
        auto_open: Option<u64>,
        tx: &mut Tx,
    ) {
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                self.notice = Some(error);
                self.close_library(tx);
                return;
            }
        };
        if self.library.update(found) {
            let active = self.tabs.iter().find(|tab| Some(tab.id) == self.active);
            let listed = active.is_some_and(|tab| self.library.reveal(&tab.source, tx));
            if !listed
                && auto_open == Some(self.navigation_epoch)
                && let Some(item) = self.library.single().cloned()
            {
                self.open_item(&item, tx);
                return;
            }
        }
        self.queue_thumbnails();
    }

    fn new_camera(&self, world: bool) -> Camera {
        let mut camera = Camera::new();
        camera.set_orthographic(if world {
            self.preferences.world_orthographic
        } else {
            self.preferences.schematic_orthographic
        });
        camera.set_grid(self.grid);
        camera
    }

    fn add_tab(&mut self, source: Source, world: Option<World>) -> u64 {
        if let Some(tab) = self
            .tabs
            .iter()
            .find(|tab| tab.source == source || (world.is_some() && tab.world == world))
        {
            return tab.id;
        }
        let id = self.next_tab;
        self.next_tab += 1;
        let camera = self.new_camera(world.is_some());
        self.tabs.push(Tab {
            id,
            tab_token: id.to_string(),
            source,
            schematic_dimension: ShaderWorld::Overworld,
            camera,
            interacted: false,
            loaded: false,
            layers: None,
            highest: None,
            world,
        });
        id
    }

    /// Like [`Self::add_tab`], but a tab that already shows the region's world moves there.
    fn open_region_or_tab(&mut self, source: Source, world: Option<World>) -> u64 {
        let streaming = world.is_some();
        let id = self.add_tab(source.clone(), world);
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.id == id && tab.source != source)
        {
            let camera = self.new_camera(streaming);
            let tab = &mut self.tabs[index];
            tab.source = source;
            let cut = tab.camera.section();
            tab.replace_camera(camera);
            tab.camera.set_section(cut);
            tab.interacted = false;
            tab.loaded = false;
            if self.active == Some(id) {
                self.switch_preview(id);
            }
        }
        id
    }

    pub(crate) fn open_item(&mut self, item: &Item, tx: &mut Tx) {
        let source = item.source().clone();
        let id = match item {
            Item::World { world, .. } => self.add_tab(source, Some(world.clone())),
            Item::Schematic(_) => {
                let streaming = self.preferences.world.enabled;
                let world = (streaming.then(|| self.library.world_of(&source))).flatten();
                self.open_region_or_tab(source, world)
            }
        };
        self.activate(id, tx);
    }

    pub(crate) fn open_row(&mut self, id: &str, tx: &mut Tx) {
        if let Some(item) = self.library.item(id).cloned() {
            self.open_item(&item, tx);
        }
    }

    pub(crate) fn activate(&mut self, id: u64, tx: &mut Tx) {
        self.open_page(Page::Viewer);
        if self.active != Some(id) {
            self.switch_preview(id);
        }
        tx.scroll_into_view_in("tab-strip", format!("t-{id}"));
        self.follow_tab(tx);
        tx.focus(VIEWPORT, false);
    }

    pub(crate) fn close_tab(&mut self, id: u64, tx: &mut Tx) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let source = self.tabs.remove(index).source;
        let world = source.world().filter(|_| self.preferences.world.enabled);
        let shared_world = world
            .as_ref()
            .is_some_and(|world| self.tabs.iter().any(|tab| world.contains(&tab.source)));
        {
            let mut gpu = self.gpu.lock();
            if let Some(world) = world
                && !shared_world
            {
                gpu.take_parked(&CacheKey::World(world));
            }
            gpu.take_parked(&CacheKey::File(source));
        }
        self.reap_loader();
        if self.active == Some(id) {
            self.cacheable &= shared_world && self.streamer.is_some();
            if let Some(next) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                self.activate(next.id, tx);
            } else {
                self.leave_viewer();
            }
        }
    }

    pub(crate) fn home(&mut self) {
        self.tabs.clear();
        self.leave_viewer();
    }

    /// Returns to the welcome page. An opened folder stays.
    fn leave_viewer(&mut self) {
        self.open_page(Page::Viewer);
        self.active = None;
        self.clear_parked();
        if self.library.root().is_some() {
            self.library.tree.clear_selection();
        } else {
            self.library = Library::default();
            self.library_filter = None;
        }
        self.begin_preview();
    }

    /// Selects the active tab's row. Without an opened folder, a tab that has none brings its
    /// own files with it.
    fn follow_tab(&mut self, tx: &mut Tx) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let source = tab.source.clone();
        if self.library.reveal(&source, tx) {
            return;
        }
        if self.library.root().is_some() {
            self.library.tree.clear_selection();
            return;
        }
        let path = match &source {
            Source::Demo(_) => {
                self.list(Library::demos());
                self.library.reveal(&source, tx);
                return;
            }
            Source::Woodlands(..) => {
                self.list(Library::woodlands(self.preferences.world.enabled));
                self.library.reveal(&source, tx);
                return;
            }
            Source::File(path) => path.clone(),
        };
        self.background(
            move || Ok(library::siblings(&path)),
            move |s, files, tx| {
                if s.active_tab().is_some_and(|tab| tab.source == source)
                    && let Ok(files) = files
                {
                    s.list(Library::files(files, s.preferences.world.enabled));
                    s.library.reveal(&source, tx);
                }
            },
        );
    }

    pub(crate) fn open_filter(&mut self, tx: &mut Tx) {
        if matches!(self.library.place(), None | Some(library::Place::Demos)) {
            return;
        }
        self.release_flight(tx);
        self.sidebar.set_open(true);
        self.library_filter.get_or_insert_with(|| TextEdit::new(""));
        self.library.reveal_first(tx);
        tx.focus_when_shown(library_ui::FILTER, false);
    }

    pub(crate) fn close_filter(&mut self, tx: &mut Tx) {
        self.clear_filter(tx);
        tx.focus(library::TREE, false);
    }

    /// Like [`Self::close_filter`], but the focus stays where it is.
    fn clear_filter(&mut self, tx: &mut Tx) {
        self.library_filter = None;
        self.library.filter("");
        if let Some(tab) = self.tabs.iter().find(|tab| Some(tab.id) == self.active) {
            self.library.reveal(&tab.source, tx);
        }
    }

    pub(crate) fn apply_filter(&mut self, tx: &mut Tx) {
        if let Some(edit) = &self.library_filter {
            self.library.filter(&edit.text);
            self.library.reveal_first(tx);
        }
    }

    fn browse_step(&mut self, delta: isize, tx: &mut Tx) -> bool {
        self.browse_direction = delta.signum();
        let Some(tab) = self.active_tab() else {
            return false;
        };
        if self.library.count().total() <= 1 || self.library.find(&tab.source).is_none() {
            return false;
        }
        if let Some(item) = self.library.step(&tab.source, delta).cloned() {
            self.open_item(&item, tx);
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
        self.reset_copy();
        self.materials = Default::default();
        self.load_id = self.fresh_load();
        self.reap_loader();
        self.active_key = None;
        self.source = None;
        self.source_changed = false;
        self.scene_visible = false;
        self.streamer = None;
        self.world_layers = None;
        self.stream_view = None;
        self.gpu.lock().set_scene(None);
        self.preview = Preview::Failed(message);
        self.queue_thumbnails();
        self.request_frame();
    }

    fn park_preview(&mut self, gpu: &mut GpuResources) {
        if !self.cacheable || self.active.is_none() {
            return;
        }
        let loading = self.loader_job == Some(self.load_id);
        let bytes = match &self.preview {
            Preview::Ready(metadata) => metadata.byte_length,
            Preview::Loading(..) if loading => gpu.active_file.map_or(0, |(_, bytes)| bytes),
            Preview::Loading(..) if self.streamer.is_some() => 0,
            _ => return,
        };
        let Some(key) = self.active_key.take() else {
            return;
        };
        let Some(scene) = gpu.scene.take() else {
            return;
        };
        gpu.active_file = None;
        if let CacheKey::File(source) = &key
            && (bytes > crate::memory::parked_budget() || scene.lock().is_paged())
        {
            if let Some(version) = self.source {
                self.oversized.insert(source.clone(), version);
            }
            return;
        }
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
            world_layers: self.world_layers.take(),
            bytes,
        });
    }

    fn switch_preview(&mut self, id: u64) {
        self.stop_flying();
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let key = CacheKey::new(&tab.source, self.preferences.world.enabled);
        if self.streamer.is_some() && self.active_key.as_ref() == Some(&key) {
            self.active = Some(id);
            self.reset_preview_view();
            self.focus_world();
            self.check_source();
            return;
        }
        let cached = {
            // A worker must see its reservation either parked or active throughout promotion.
            let slot = Arc::clone(&self.gpu);
            let mut gpu = slot.lock();
            let cached = gpu.take_parked(&key).or_else(|| match key {
                CacheKey::World(_) => gpu.take_parked(&CacheKey::File(tab.source.clone())),
                CacheKey::File(_) => None,
            });
            self.park_preview(&mut gpu);
            gpu.set_scene(cached.as_ref().map(|entry| Arc::clone(&entry.scene)));
            if let Some(entry) = &cached
                && entry.streamer.is_none()
            {
                gpu.active_file = Some((entry.load_id, entry.bytes));
            }
            cached
        };
        self.active = Some(id);
        self.start_preview(cached);
        self.follow_dimension();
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
        self.reset_copy();
        self.materials = Default::default();
        self.section_drag = None;
        self.section_hover = false;
        self.section_wheel_accum = 0.0;
        self.section_entry = None;
        self.close_view_menus();
    }

    fn close_view_menus(&mut self) -> bool {
        let mut closed = false;
        for menu in [
            &mut self.camera_menu,
            &mut self.view_menu,
            &mut self.dimension_menu,
            &mut self.texture_ui.picker,
            &mut self.shader_ui.packs.picker,
        ] {
            if menu.is_open() {
                menu.close();
                closed = true;
            }
        }
        closed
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
        self.world_layers = None;
        self.preview = Preview::None;
        self.gpu.lock().set_scene(None);
        let Some(tab) = self.active_tab_mut() else {
            self.queue_thumbnails();
            return;
        };
        tab.layers = None;
        tab.highest = None;
        tab.loaded = false;
        let source = tab.source.clone();
        if self.preferences.world.enabled && source.region().is_some() {
            self.preview = Preview::Loading("Loading region", 0, 0);
            self.queue_thumbnails();
            let load_id = self.load_id;
            let region = source.clone();
            self.background(
                move || world::detect(&region),
                move |s, layout, _| {
                    if s.load_id != load_id {
                        return;
                    }
                    match layout {
                        Ok(Some(layout)) => s.begin_stream(layout),
                        Ok(None) => s.load_file(source),
                        Err(error) => s.fail_preview(error),
                    }
                },
            );
            return;
        }
        self.load_file(source);
    }

    fn load_file(&mut self, source: Source) {
        let orthographic = self.preferences.schematic_orthographic;
        if let Some(tab) = self.active_tab_mut() {
            if tab.world.is_some() || tab.camera.is_world() {
                tab.interacted = false;
                tab.camera.set_orthographic(orthographic);
            }
            tab.world = None;
        }
        self.preview = Preview::Loading("Opening schematic", 0, 0);
        self.active_key = Some(CacheKey::File(source.clone()));
        self.submit_file(source, false);
        self.queue_thumbnails();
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
            let scene = entry.scene.lock();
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
        self.preview = entry.preview;
        self.streamer = entry.streamer;
        self.world_layers = entry.world_layers;
        if let Some(streamer) = &self.streamer {
            streamer.set_settings(self.preferences.world.clone());
            streamer.set_paused(false);
            self.focus_world();
        } else if matches!(self.preview, Preview::Ready(_)) {
            self.schedule_preload();
        }
        self.queue_thumbnails();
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
            self.materials = Default::default();
            self.source_changed = true;
        }
    }

    pub(crate) fn reload_source(&mut self) {
        self.thumbnails.recheck();
        self.begin_preview();
    }

    pub(crate) fn placeholder(&self) -> Option<&rune::Image> {
        if self.scene_visible || !matches!(self.preview, Preview::Loading(..) | Preview::None) {
            return None;
        }
        self.thumbnails.get(&self.active_tab()?.source)
    }

    fn reveal_scene(&mut self, tx: &mut Tx) {
        if !self.scene_visible
            && matches!(self.preview, Preview::Loading(..))
            && self.page == Page::Viewer
            && !self.reduced_motion.get()
        {
            tx.animated();
        }
        self.scene_visible = true;
    }

    fn schedule_preload(&mut self) {
        if self.loader_job.is_some() || self.dispatch.is_none() {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let Some(Item::Schematic(candidate)) =
            self.library.step(&tab.source, self.browse_direction)
        else {
            return;
        };
        let gpu = self.gpu.lock();
        if gpu.parked_limit() < crate::memory::parked_budget()
            || gpu
                .parked
                .iter()
                .any(|entry| matches!(&entry.key, CacheKey::File(source) if source == candidate))
        {
            return;
        }
        drop(gpu);
        self.submit_file(candidate.clone(), true);
    }

    fn preview_texture_library(&self) -> Option<&TexturePackLibrary> {
        self.texture_packs_on().then_some(&self.pack_library)
    }

    fn submit_file(&mut self, source: Source, preload: bool) {
        let Some(dispatch) = self.dispatch.clone() else {
            return;
        };
        let Some(forked) = self.gpu.lock().factory().map(LiveScene::fork) else {
            return;
        };
        let scene = Arc::new(Mutex::new(forked));
        let options = crate::memory::preview_options();
        let (max_texture_side, upload) = {
            let scene = scene.lock();
            (
                scene.max_texture_side(),
                scene.upload_window(usize::from(options.thread_count.unwrap_or(1))),
            )
        };
        let library = self.preview_texture_library().cloned();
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
                    key: CacheKey::File(source.clone()),
                    scene: Arc::clone(&scene),
                    preview: Preview::Loading("Opening schematic", 0, 0),
                    source: None,
                    noticed: None,
                    streamer: None,
                    world_layers: None,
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
                gpu.active_file = Some((load_id, 0));
            }
        }
        self.loader_job = Some(load_id);
        let gpu = Arc::clone(&self.gpu);
        let rejected = self.oversized.get(&source).copied();
        // The window owns the scene, so a busy loader cannot hold on to a lost device.
        let scene = Arc::downgrade(&scene);
        let rules = self.pack_rules();
        self.loader.submit(move |packs, current| {
            let check = || current();
            let scene = || {
                scene
                    .upgrade()
                    .ok_or_else(|| String::from(t!("app.preview.closed")))
            };
            let sources = source_version(&source).and_then(|version| {
                texture_layers(library.as_ref()).map(|layers| (version, layers))
            });
            let (version, layers) = match sources {
                Ok(sources) => sources,
                Err(error) => {
                    if check().is_ok() {
                        dispatch.update(move |s, tx| s.finish_load(load_id, Err(error), tx));
                    }
                    return;
                }
            };
            if rejected == Some(version) && gpu.lock().discard_loading(load_id) {
                let error = Err(t!("app.preview.cache_too_small").into());
                dispatch.update(move |s, tx| s.finish_load(load_id, error, tx));
                return;
            }
            let request = PreviewRequest {
                source: &source,
                layers: &layers,
                options,
                limits: preview::decode_limits(),
                max_texture_side,
                solid: true,
                rules: rules.clone(),
            };
            let mut first_visible = true;
            let limit = crate::memory::resident_budget();
            let oversized = Cell::new(false);
            let admit = |bytes: usize| -> Result<(), String> {
                check()?;
                if !gpu.lock().admit_file(load_id, bytes) {
                    oversized.set(true);
                    return Err(t!("app.preview.cache_too_small").into());
                }
                Ok(())
            };
            let result = preview::decode_live(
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
                |pack, maps| {
                    let bytes = preview::material_bytes(maps);
                    admit(bytes)?;
                    let scene = scene()?;
                    let mut scene = scene.lock();
                    scene.reserve_file_materials(bytes, limit)?;
                    scene.set_resource_pack(pack);
                    scene
                        .upload_materials(maps)
                        .map_err(|error| error.to_string())
                },
                |batch| {
                    let bytes = batch
                        .textures
                        .iter()
                        .fold(batch.geometry.len(), |size, texture| {
                            size.saturating_add(texture.pixels.len())
                        });
                    admit(bytes.saturating_add(preview::cap_bytes(&batch)))?;
                    let permit = upload.acquire(bytes, &check)?;
                    check()?;
                    scene()?.lock().attach_file(&batch, permit, limit)?;
                    if first_visible && !batch.parts.is_empty() {
                        first_visible = false;
                        dispatch.update(move |s, tx| {
                            if s.load_id != load_id {
                                return false;
                            }
                            s.reveal_scene(tx);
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
                |metadata, stream| {
                    upload.drain(&check)?;
                    let requests = {
                        let scene = scene()?;
                        let mut scene = scene.lock();
                        scene.finish(&metadata.info());
                        scene.is_paged().then(|| {
                            let (wake, requests) = mpsc::sync_channel(1);
                            scene.watch_pages(wake);
                            requests
                        })
                    };
                    let mut pending = Some(metadata);
                    loop {
                        check()?;
                        let missing = if requests.is_some() {
                            scene()?.lock().missing_page()?
                        } else {
                            None
                        };
                        if let Some(index) = missing {
                            let batch = stream.remesh(index, &check)?;
                            let permit = upload.acquire(batch.geometry.len(), &check)?;
                            check()?;
                            scene()?.lock().restore_page(index, &batch, permit)?;
                            dispatch.update(move |s, _| s.load_id == load_id);
                            continue;
                        }
                        if let Some(metadata) = pending.take() {
                            dispatch.update(move |s, tx| {
                                s.finish_load(load_id, Ok((metadata, version)), tx)
                            });
                        }
                        let Some(requests) = &requests else {
                            return Ok(());
                        };
                        loop {
                            match requests.recv_timeout(Duration::from_millis(100)) {
                                Ok(()) => break,
                                Err(mpsc::RecvTimeoutError::Timeout) => check()?,
                                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                            }
                        }
                    }
                },
            );
            if let Err(error) = result
                && check().is_ok()
            {
                let oversized = oversized.get();
                dispatch.update(move |s, tx| {
                    if oversized && s.loader_job == Some(load_id) && s.load_id != load_id {
                        s.oversized.insert(source, version);
                    }
                    s.finish_load(load_id, Err(error), tx)
                });
            }
        });
    }

    fn finish_load(
        &mut self,
        id: u64,
        result: Result<(Metadata, FileVersion), String>,
        tx: &mut Tx,
    ) -> bool {
        let paging = self.load_id == id
            && result.is_ok()
            && self
                .gpu
                .lock()
                .scene()
                .is_some_and(|scene| scene.lock().is_paged());
        if !paging && self.loader_job == Some(id) {
            self.loader_job = None;
        }
        if self.load_id == id {
            match result {
                Ok((metadata, version)) => {
                    self.source = Some(version);
                    self.load_cost = self.load_started.take().unwrap().elapsed();
                    self.reveal_scene(tx);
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

    fn resolve_home(&mut self, initial: bool) {
        if let Some(camera) = self.active_tab().map(|tab| &tab.camera)
            && let Some([x, _, z]) = camera.home()
            && let Some(streamer) = &self.streamer
            && let Some(y) = streamer.surface_y(x, z, ceiling(camera), camera.hidden_liquids())
            && let Some(tab) = self.active_tab_mut()
        {
            tab.camera.set_home_height(y, initial);
        }
    }

    fn focus_world(&mut self) {
        self.stream_view = None;
        let radius = self.preferences.world.block_radius();
        let (ready, highest) = match &self.preview {
            Preview::Ready(metadata) => (true, highest_loaded(metadata)),
            _ => (false, None),
        };
        let layers = self.world_layers;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let mut unframed = None;
        if !tab.camera.is_world()
            && let Some(region) = tab.source.region()
        {
            let focus = world::region_focus(region);
            tab.interacted = false;
            tab.enter_world(focus, radius);
            unframed = Some((tab.id, tab.source.clone(), focus));
        }
        // Terrain that is already resident sends no event to finish this tab's setup.
        tab.loaded |= ready;
        tab.highest = highest;
        if let Some(layers) = layers {
            tab.set_world_layers(layers);
        }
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
        if let Some((id, source, centre)) = unframed {
            let region = source.clone();
            self.background(
                move || Ok(world::start_focus(&region)),
                move |s, focus, _| {
                    if let Ok(Some(focus)) = focus
                        && focus != centre
                    {
                        s.reframe_region(id, &source, focus);
                    }
                },
            );
        }
    }

    /// Moves a tab that still shows `region`, and that nobody has touched yet, to terrain that
    /// exists.
    fn reframe_region(&mut self, id: u64, region: &Source, focus: [f32; 3]) {
        let radius = self.preferences.world.block_radius();
        let shows = |tab: &&mut Tab| tab.id == id && tab.source == *region;
        let Some(tab) = self.tabs.iter_mut().find(shows) else {
            return;
        };
        if tab.interacted || !tab.camera.is_world() {
            return;
        }
        tab.enter_world(focus, radius);
        if self.streamer.is_some() && self.active == Some(id) {
            self.focus_world();
        }
    }

    pub(crate) fn world_fog(&self) -> bool {
        self.streamer.is_some() && self.preferences.world.fog
    }

    /// Block and entity IDs for geometry that the active shader pack will draw.
    fn pack_rules(&self) -> Option<Arc<preview::PackRules>> {
        self.shader_pack
            .clone()
            .map(|pack| Arc::new(preview::PackRules(pack)))
    }

    pub(crate) fn world_sun(&self) -> Option<f32> {
        self.streamer
            .is_some()
            .then_some(self.preferences.world.sun_minute as f32)
    }

    fn begin_stream(&mut self, layout: world::Layout) {
        self.load_started = Some(Instant::now());
        self.active_key = Some(CacheKey::World(layout.world.clone()));
        self.preview = Preview::Loading("Loading region", 0, 0);
        let forked = self.gpu.lock().factory().map(LiveScene::fork);
        let (Some(forked), Some(dispatch)) = (forked, self.dispatch.clone()) else {
            return;
        };
        let layers = match texture_layers(self.preview_texture_library()) {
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
        self.world_layers = Some(layout.layers);
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if !tab.camera.is_world() {
            tab.interacted = false;
            tab.enter_world(layout.focus, radius);
        }
        tab.world = Some(layout.world.clone());
        tab.set_world_layers(layout.layers);
        let view = StreamView::new(&tab.camera, 0.0).request(&tab.camera);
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
            packs: self.parsed_packs.clone(),
            rules: self.pack_rules(),
        };
        match world::Streamer::start(start) {
            Ok(streamer) => self.streamer = Some(streamer),
            Err(error) => self.fail_preview(error),
        }
    }

    pub(crate) fn stream_event(&mut self, load_id: u64, event: Event, tx: &mut Tx) -> bool {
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
                bounded,
                settled,
            } => {
                if let Some(started) = self.load_started {
                    self.load_cost = started.elapsed();
                    if settled {
                        self.load_started = None;
                        self.queue_thumbnails();
                    }
                }
                self.reveal_scene(tx);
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
                if self.active_tab().is_some_and(|tab| !tab.interacted) {
                    self.resolve_home(true);
                }
                let highest = highest_loaded(&metadata);
                if let Some(tab) = self.active_tab_mut() {
                    tab.loaded = true;
                    tab.highest = highest;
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

    /// Notes that the row `id` came on screen or left it.
    pub(crate) fn show_row(&mut self, id: &str, visible: bool, tx: &mut Tx) {
        // The view does not read any of this, and `poll` asks for thumbnails once for all rows.
        tx.live_only();
        self.rows_moved |= match visible {
            true => self.rows_on_screen.insert(id.to_owned()),
            false => self.rows_on_screen.remove(id),
        };
        tx.request_poll();
    }

    /// Asks for thumbnails of the open file, then of the rows on screen and just beyond, then
    /// of the other tabs. While something loads, only saved ones are fetched.
    fn queue_thumbnails(&mut self) {
        self.rows_moved = false;
        let streaming_in = self.streamer.is_some() && self.load_started.is_some();
        let paused = streaming_in || matches!(self.preview, Preview::Loading(..));
        let active = self.tabs.iter().find(|tab| Some(tab.id) == self.active);
        let rows = (self.library).schematics_around(&self.rows_on_screen, THUMBNAIL_ROWS_BEYOND);
        let sources = (active.into_iter().map(|tab| &tab.source))
            .chain(rows)
            .chain(self.tabs.iter().map(|tab| &tab.source));
        self.thumbnails.want(sources, paused);
    }

    fn reset_copy(&mut self) {
        self.copy_from_current_preview = false;
        self.copy_button.reset();
        if matches!(self.notice_shown, Some(Notice::ImageCopied)) {
            self.notice_shown = None;
            self.notice_since = None;
        }
    }

    pub(crate) fn copy_image(&mut self) {
        self.reset_copy();
        self.copy_epoch += 1;
        self.copy_from_current_preview = true;
        self.capture = Some(Capture::Copy);
    }

    pub(crate) fn image_copied(&self) -> bool {
        self.copy_button.is_copied()
    }

    pub(crate) fn finish_capture(&mut self, capture: Capture, job: CaptureJob) {
        let copy = matches!(capture, Capture::Copy).then_some(self.copy_epoch);
        self.background(
            move || {
                let image = job.finish().map_err(|error| error.to_string())?;
                match capture {
                    Capture::Copy => image.png_bytes().map(Some),
                    Capture::Save(path) => preview_image::save(&image, path).map(|_| None),
                }
            },
            move |s, result, tx| {
                if copy.is_some_and(|epoch| epoch != s.copy_epoch) {
                    return;
                }
                match result {
                    Ok(Some(png)) => s.copy_png(png, tx),
                    Ok(None) => s.show_notice(Notice::ImageSaved),
                    Err(error) => s.notice = Some(error),
                }
            },
        );
    }

    fn copy_png(&mut self, png: Vec<u8>, tx: &mut Tx) {
        let Some(image) = rune::ClipboardImage::from_png(png) else {
            self.show_notice(Notice::InvalidImage);
            return;
        };
        let epoch = self.copy_epoch;
        tx.copy_rich_then(
            rune::ClipboardContent::default().with_image(image),
            move |s: &mut App, result, tx| {
                if s.copy_epoch != epoch {
                    return;
                }
                match result {
                    Ok(()) if !s.copy_from_current_preview => (),
                    Ok(()) => {
                        s.copy_button.trigger_tx(2.0, tx);
                        s.show_notice(Notice::ImageCopied);
                    }
                    Err(error) => s.notice = Some(t!("app.capture.copy_failed", error = error)),
                }
            },
        );
    }

    pub(crate) fn save_image(&mut self, tx: &mut Tx) {
        if !matches!(self.preview, Preview::Ready(_)) {
            return;
        }
        self.release_flight(tx);
        let name = self
            .active_tab()
            .map_or_else(|| t!("app.capture.default_name").into(), |tab| tab.title());
        tx.save_file(
            rune::FileDialogOptions {
                title: t!("app.dialog.save_image").into(),
                file_name: Some(format!("{name}.png")),
                ..Default::default()
            }
            .filter(t!("app.dialog.image_formats"), &["png", "jpg", "jpeg"]),
            |s: &mut App, result, _| match result {
                Ok(Some(path)) => s.capture = Some(Capture::Save(path)),
                Ok(None) => (),
                Err(error) => s.notice = Some(error.to_string()),
            },
        );
    }

    pub(crate) fn can_select_dimension(&self) -> bool {
        self.active_tab()
            .is_some_and(|tab| matches!(tab.source, Source::Woodlands(..)) || tab.is_schematic())
    }

    pub(crate) fn select_dimension(&mut self, dimension: ShaderWorld, tx: &mut Tx) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if let Source::Woodlands(current, _) = tab.source {
            if current != dimension {
                self.open_demo_dimension(dimension, tx);
            }
        } else if tab.is_schematic() && tab.schematic_dimension != dimension {
            tab.schematic_dimension = dimension;
            self.follow_dimension();
        }
    }

    pub(crate) fn toggle_grid(&mut self) {
        self.grid = !self.grid;
        for tab in &mut self.tabs {
            tab.camera.set_grid(self.grid);
        }
    }

    pub(crate) fn hidden_liquids(&self) -> HiddenLiquids {
        self.active_tab()
            .map_or_else(HiddenLiquids::default, |tab| tab.camera.hidden_liquids())
    }

    pub(crate) fn toggle_liquid(&mut self, liquid: Liquid) {
        if let Some(tab) = self.active_tab_mut() {
            let mut hidden = tab.camera.hidden_liquids();
            hidden.toggle(liquid);
            tab.camera.set_hidden_liquids(hidden);
        }
        self.reground();
    }

    pub(crate) fn toggle_highlight_cut(&mut self) {
        self.preferences.world.highlight_cut ^= true;
        self.save_preferences();
    }

    pub(crate) fn set_save_previews(&mut self, enabled: bool) {
        if self.preferences.world.enabled == enabled {
            return;
        }
        self.preferences.set_world_enabled(enabled);
        self.save_preferences();
        self.request_frame();
    }

    pub(crate) fn rail(&self) -> Option<Rail> {
        let tab = self.active_tab()?;
        let (min, max) = tab.layers?;
        let mode = if tab.camera.is_world() {
            Mode::Ceiling {
                marker: self.section_drag.map_or(tab.highest, section::Drag::marker),
            }
        } else {
            Mode::Range
        };
        (min <= max).then_some(Rail {
            bounds: Bounds { min, max },
            mode,
        })
    }

    fn section_bounds(&self) -> Option<Bounds> {
        self.rail().map(|rail| rail.bounds)
    }

    pub(crate) fn section(&self) -> Option<LayerRange> {
        self.active_tab()?.camera.section()
    }

    fn apply_section(&mut self, section: Option<LayerRange>) {
        if let Some(tab) = self.active_tab_mut() {
            tab.camera.set_section(section);
        }
        self.reground();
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
        if self.rail().is_some_and(Rail::is_ceiling) {
            self.step_section(delta);
        } else {
            self.move_section_edge(edge, |current, _| current.edge(edge) + delta);
        }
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

    pub(crate) fn edit_section_edge(&mut self, edge: Edge, tx: &mut Tx) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let range = self.section().unwrap_or_else(|| bounds.all());
        self.section_entry = Some(SectionEntry {
            edge,
            edit: TextEdit::new(range.edge(edge).to_string()),
            invalid: false,
        });
        tx.focus_when_shown(SECTION_ENTRY, false);
    }

    pub(crate) fn submit_section_entry(&mut self, tx: &mut Tx) {
        let Some(entry) = &mut self.section_entry else {
            return;
        };
        let Some(layer) = section::parse_layer(&entry.edit.text) else {
            entry.invalid = true;
            return;
        };
        let edge = entry.edge;
        self.set_section_edge(edge, layer);
        self.close_section_entry(tx);
    }

    pub(crate) fn close_section_entry(&mut self, tx: &mut Tx) {
        self.section_entry = None;
        tx.focus(VIEWPORT, false);
    }

    pub(crate) fn step_section(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(rail) = self.rail() else {
            return;
        };
        self.apply_section(rail.step(self.section(), delta));
    }

    pub(crate) fn section_drag(&mut self, drag: &mut Drag, tx: &mut Tx) {
        let Some(rail) = self.rail() else {
            return;
        };
        let [_, rail_y, _, rail_h] = self.section_rail.get();
        if rail_h <= 0.0 {
            return;
        }
        let y = drag.window_point()[1] - rail_y;
        match drag.phase {
            Phase::Down => {
                if drag.clicks == 2 {
                    self.reset_section();
                } else {
                    let mut state = rail.drag(self.section(), y, rail_h);
                    if let Some(edge) = state.edge() {
                        tx.focus(
                            match edge {
                                Edge::High => "section-high",
                                Edge::Low => "section-low",
                            },
                            false,
                        );
                    }
                    if rail.is_ceiling() {
                        let precise = tx.mods().shift;
                        self.set_section(state.follow(y, precise, rail.bounds));
                    }
                    self.section_drag = Some(state);
                }
            }
            Phase::Move => {
                if let Some(state) = &mut self.section_drag {
                    let range = state.follow(y, tx.mods().shift, rail.bounds);
                    self.set_section(range);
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
            self.release_flight(tx);
        } else if matches!(self.preview, Preview::Ready(_)) {
            let fov = self.preferences.fov;
            let sensitivity = self.preferences.sensitivity;
            let Some(camera) = self.camera_mut() else {
                return;
            };
            camera.set_sensitivity(sensitivity);
            camera.enter_flight(fov);
            self.close_materials(tx);
            tx.set_pointer_mode(rune::PointerMode::locked());
            self.spectator = true;
            self.close_view_menus();
            self.look_previous = None;
            tx.focus(VIEWPORT, false);
        }
    }

    fn release_flight(&mut self, tx: &mut Tx) {
        if self.spectator {
            self.stop_flying();
            tx.set_pointer_mode(rune::PointerMode::FREE);
        }
    }

    pub(crate) fn stop_flying(&mut self) {
        if !self.spectator {
            return;
        }
        let streamer = self.streamer.as_ref();
        if let Some(tab) = self.tabs.iter_mut().find(|tab| Some(tab.id) == self.active) {
            let (ceiling, hidden) = (ceiling(&tab.camera), tab.camera.hidden_liquids());
            tab.camera
                .leave_flight(|eye, forward| streamer?.pick(eye, forward, ceiling, hidden));
        }
        self.spectator = false;
        self.movement.clear();
        self.look_previous = None;
    }

    pub(crate) fn open_page(&mut self, page: Page) {
        self.navigation_epoch += 1;
        self.stop_flying();
        self.page = page;
        self.recording = None;
        self.recording_modifier = None;
        self.reset_confirming = false;
        self.close_view_menus();
        self.library_menu.close();
        self.row_menu = None;
        self.close_pack_menus();
    }

    fn apply_preview_preferences(&mut self) {
        let projections = [
            self.preferences.schematic_orthographic,
            self.preferences.world_orthographic,
        ];
        for tab in &mut self.tabs {
            let world = tab.world.is_some() || tab.camera.is_world();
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
        if std::mem::replace(&mut self.world_enabled, enabled) != enabled {
            self.gpu.lock().parked.retain(
                |entry| matches!(&entry.key, CacheKey::File(source) if source.region().is_none()),
            );
            self.reap_loader();
            // A region opened alone sits at its own origin, so its framing never fits the world.
            let camera = self.new_camera(false);
            self.library.set_streaming(enabled);
            for tab in &mut self.tabs {
                if tab.source.region().is_some() {
                    tab.replace_camera(camera.clone());
                    tab.interacted = false;
                    tab.loaded = false;
                    tab.layers = None;
                    tab.highest = None;
                    let world = enabled.then(|| self.library.world_of(&tab.source));
                    tab.world = world.flatten();
                    if tab.world.is_some() {
                        tab.camera
                            .set_orthographic(self.preferences.world_orthographic);
                    }
                }
            }
            let active = self.active_tab().map(|tab| tab.source.clone());
            let active = active.filter(|source| source.region().is_some());
            if let Some(source) = &active {
                self.library.select(source);
            }
            self.merge_world_tabs();
            if self.streamer.is_some() || active.is_some() {
                self.begin_preview();
            }
        }
    }

    /// Leaves one tab for each world, the active one if it shows that world.
    fn merge_world_tabs(&mut self) {
        let active = self.active;
        let shown = self.active_tab().and_then(|tab| tab.world.clone());
        let mut worlds: HashSet<World> = shown.into_iter().collect();
        self.tabs.retain(|tab| {
            let first = |world: &World| worlds.insert(world.clone());
            Some(tab.id) == active || tab.world.as_ref().is_none_or(first)
        });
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
        if let Err(error) = self.preference_writer.submit(
            &self.preferences_path,
            &self.preferences,
            self.dispatch.as_ref(),
        ) {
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

    /// Builds the open previews again from what the packs now provide.
    pub(crate) fn reload_previews(&mut self) {
        self.clear_parked();
        if self.active.is_some() {
            self.begin_preview();
        }
    }

    fn tab_shortcut(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        use crate::preferences::TabShortcut;

        if self.tabs.is_empty() || !(event.mods.cmd || event.mods.ctrl || event.mods.logo) {
            return false;
        }
        let Some(shortcut) = self.preferences.tab_shortcut(event, tx) else {
            return false;
        };
        let tab = match shortcut {
            TabShortcut::Close => {
                // Control can be held to descend even when W is no longer bound to forward.
                if !self.spectator
                    && !tx.key_repeat()
                    && let Some(id) = self.active
                {
                    self.close_tab(id, tx);
                }
                return true;
            }
            _ if self.spectator => return false,
            TabShortcut::Previous | TabShortcut::Next => {
                let Some(index) = self.tabs.iter().position(|tab| Some(tab.id) == self.active)
                else {
                    return false;
                };
                let count = self.tabs.len();
                let step = if matches!(shortcut, TabShortcut::Previous) {
                    count - 1
                } else {
                    1
                };
                self.tabs.get((index + step) % count)
            }
            TabShortcut::Last => self.tabs.last(),
            TabShortcut::Index(index) => self.tabs.get(index),
        };
        let Some(tab) = tab else {
            return false;
        };
        self.activate(tab.id, tx);
        true
    }

    fn press_flight_key(&mut self, action: Action, key: FlightKey, tx: &mut Tx) {
        if action == Action::FlyExit {
            self.release_flight(tx);
        } else if !tx.key_repeat() {
            if self.movement.is_empty() {
                self.last_poll = Some(tx.clock());
            }
            self.movement.insert((action, key));
        }
    }

    fn flight_chord(
        &mut self,
        event: &KeyEvent,
        physical: Option<PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> bool {
        let Some(action) = self.preferences.flight_action(event, tx) else {
            return false;
        };
        self.press_flight_key(action, FlightKey::Key(physical), tx);
        true
    }

    fn flight_modifier(&mut self, hold: HoldKey, down: bool, tx: &mut Tx) -> bool {
        let Some(action) = self.preferences.flight_modifier(hold) else {
            return false;
        };
        let key = FlightKey::Modifier(hold);
        if down {
            self.press_flight_key(action, key, tx);
            true
        } else {
            self.movement.remove(&(action, key))
        }
    }

    pub(crate) fn flight_input(&mut self, input: &PhysicalInput, tx: &mut Tx) -> bool {
        if !self.spectator {
            return false;
        }
        match input {
            PhysicalInput::FocusLost => {
                self.release_flight(tx);
                true
            }
            PhysicalInput::Modifiers(mods) => {
                // A flags-only change need not have a corresponding modifier key press.
                let mut changed = false;
                for hold in [
                    HoldKey::Control,
                    HoldKey::Shift,
                    HoldKey::Alt,
                    HoldKey::Super,
                ] {
                    let down = hold.held(*mods);
                    let held = self
                        .movement
                        .iter()
                        .any(|&(_, key)| key == FlightKey::Modifier(hold));
                    if held != down {
                        changed |= self.flight_modifier(hold, down, tx);
                        if !self.spectator {
                            break;
                        }
                    }
                }
                changed
            }
            PhysicalInput::Key {
                key,
                pressed: false,
                ..
            } => {
                let before = self.movement.len();
                self.movement
                    .retain(|&(_, held)| held != FlightKey::Key(Some(*key)));
                self.movement.len() != before
            }
            PhysicalInput::Key {
                key: PhysicalKeyCode::Space,
                mods,
                text: None,
                ..
            } => {
                let event = KeyEvent {
                    key: Key::Text(" ".into()),
                    mods: *mods,
                };
                self.flight_chord(&event, Some(PhysicalKeyCode::Space), tx)
            }
            _ => false,
        }
    }

    pub(crate) fn flight_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.spectator {
            return false;
        }
        if let Key::Modifier { modifier, pressed } = event.key {
            return HoldKey::from_modifier(modifier).is_some_and(|hold| {
                self.flight_modifier(hold, pressed || hold.held(event.mods), tx)
            });
        }
        self.flight_chord(event, tx.physical_key(), tx)
    }

    pub(crate) fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        use Action::*;
        if self.flight_key(event, tx) {
            return true;
        }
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
        let normalized;
        let event = match event.key {
            Key::Command(key) if event.mods.is_empty() => {
                normalized = KeyEvent {
                    key: Key::Command(key),
                    mods: rune::Mods::CMD,
                };
                &normalized
            }
            _ => event,
        };
        if self.page == Page::Viewer && self.tab_shortcut(event, tx) {
            return true;
        }
        if event.is_command(',') {
            self.open_page(Page::Preferences);
            return true;
        }
        if self.page != Page::Viewer {
            if matches!(event.key, Key::Escape) {
                if !self.close_pack_menus() {
                    self.open_page(Page::Viewer);
                }
                return true;
            }
            return false;
        }
        if event.is_command('f') && !event.mods.shift && !event.mods.alt {
            self.open_filter(tx);
            return true;
        }
        if matches!(event.key, Key::Escape) && (self.close_view_menus() || self.close_materials(tx))
        {
            return true;
        }
        if matches!(event.key, Key::Escape) && self.library_filter.is_some() {
            self.clear_filter(tx);
            return true;
        }
        if self.spectator || self.active.is_none() || tx.text_focused() {
            return false;
        }
        let bound = |action| self.preferences.matches_binding(action, event, tx);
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
        if bound(PreviousFile) {
            return self.browse_step(-1, tx);
        }
        if bound(NextFile) {
            return self.browse_step(1, tx);
        }
        for (action, dx, dy) in [
            (OrbitLeft, -18.0, 0.0),
            (OrbitRight, 18.0, 0.0),
            (OrbitUp, 0.0, -18.0),
            (OrbitDown, 0.0, 18.0),
        ] {
            if bound(action) {
                if let Some(camera) = self.camera_mut() {
                    camera.arrow(dx, dy, event.mods.shift);
                }
                return true;
            }
        }
        false
    }

    pub(crate) fn key_up(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if let Key::Modifier {
            modifier,
            pressed: false,
        } = event.key
        {
            return HoldKey::from_modifier(modifier).is_some_and(|hold| {
                !hold.held(event.mods) && self.flight_modifier(hold, false, tx)
            });
        }
        let before = self.movement.len();
        self.movement
            .retain(|&(action, held)| match (held, tx.physical_key()) {
                (FlightKey::Modifier(_), _) => true,
                (FlightKey::Key(Some(down)), Some(up)) => down != up,
                (FlightKey::Key(_), _) => !self.preferences.matches_release(action, event),
            });
        self.movement.len() != before
    }
}

fn ceiling(camera: &Camera) -> Option<i32> {
    camera.section().map(|range| range.high)
}

fn highest_loaded(metadata: &Metadata) -> Option<i32> {
    (metadata.block_count > 0).then_some(metadata.max_layer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::texture_packs::test_pack;
    use rune::{Env, Mods, Runtime};

    include!("app/materials_tests.rs");

    fn file(path: &str) -> Source {
        Source::File(path.into())
    }

    fn app_with_layers(min: i32, max: i32) -> App {
        let mut app = App::new();
        let source = file("/tmp/section-test.schematic");
        let mut camera = Camera::new();
        camera.set_model_bounds([-0.5; 3], [15.5; 3]);
        app.tabs.push(Tab {
            id: 0,
            tab_token: "0".into(),
            source,
            schematic_dimension: ShaderWorld::Overworld,
            camera,
            interacted: false,
            loaded: true,
            layers: Some((min, max)),
            highest: None,
            world: None,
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
        app.active_key = Some(CacheKey::File(app.tabs[0].source.clone()));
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
        source_version(&std::env::current_exe().unwrap().into()).unwrap()
    }

    fn parked(factory: &LiveScene, id: u64, bytes: usize, seconds: u64) -> ParkedPreview {
        ParkedPreview {
            key: CacheKey::File(file(&format!("{id}.nbt"))),
            source: Some(version()),
            noticed: None,
            scene: Arc::new(Mutex::new(factory.fork())),
            preview: Preview::Ready(metadata(bytes)),
            streamer: None,
            world_layers: None,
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
    fn late_files_open_in_background_without_replacing_the_selected_library() {
        let mut app = ready_app(None);
        let mut tx = Tx::default();
        let epoch = app.navigation_epoch;
        app.open_demos(&mut tx);
        let selected = app.active;
        let path = PathBuf::from("late.schem");
        app.open_files(vec![path.clone()], vec![path.clone()], epoch, &mut tx);
        assert_eq!(app.active, selected);
        assert!(matches!(app.library.place(), Some(library::Place::Demos)));
        let source = Source::File(path);
        assert!(app.tabs.iter().any(|tab| tab.source == source));
    }

    #[test]
    fn demo_dimensions_keep_separate_tabs_for_the_same_region_coordinates() {
        for streaming in [false, true] {
            let mut app = App::new();
            app.shader_packs = Default::default();
            app.preferences.world.enabled = streaming;
            app.world_enabled = streaming;
            let mut tx = Tx::default();
            app.open_world_demo(&mut tx);
            let start = app.active_tab().unwrap();
            assert_eq!(
                start.source,
                Source::Woodlands(ShaderWorld::Overworld, (1, 0))
            );
            let overworld = start.id;
            assert!(app.can_select_dimension());
            assert_eq!(app.shader_world(), ShaderWorld::Overworld);

            let [nether, end] = [ShaderWorld::Nether, ShaderWorld::End].map(|dimension| {
                let source = Source::Woodlands(dimension, (0, 0));
                let row = app.library.find(&source).unwrap().to_owned();
                app.select_dimension(dimension, &mut tx);
                assert_eq!(app.shader_world(), dimension);
                let tab = app.active_tab().unwrap();
                assert_eq!(tab.source, source);
                assert_eq!(tab.world, streaming.then_some(World::Woodlands(dimension)));
                assert_eq!(app.library.tree.cursor(), Some(row.as_str()));
                tab.id
            });
            assert_ne!(nether, end);
            app.select_dimension(ShaderWorld::Nether, &mut tx);
            assert_eq!(app.shader_world(), ShaderWorld::Nether);
            assert_eq!(app.active, Some(nether));

            let region = Source::Woodlands(ShaderWorld::Overworld, (0, 0));
            let row = app.library.find(&region).unwrap().to_owned();
            app.open_row(&row, &mut tx);
            if streaming {
                assert_eq!(app.active, Some(overworld));
            } else {
                assert_eq!(app.active_tab().unwrap().source, region);
                assert_ne!(app.active, Some(overworld));
            }
            let selected = app.active;
            app.select_dimension(ShaderWorld::Overworld, &mut tx);
            assert_eq!(app.active, selected);
            assert_eq!(app.shader_world(), ShaderWorld::Overworld);
        }
    }

    #[test]
    fn a_single_file_scan_still_populates_the_folder_after_leaving_the_viewer() {
        let mut app = ready_app(None);
        app.library = Library::folder("folder".into(), false);
        let epoch = app.navigation_epoch;
        app.open_page(Page::Preferences);
        let scan = library::Scan {
            files: vec!["folder/only.schem".into()],
            incomplete: false,
        };
        app.finish_scan(Ok(scan), Some(epoch), &mut Tx::default());
        assert!(app.page == Page::Preferences);
        assert_eq!(app.active, Some(0));
        assert_eq!(
            app.library.single().unwrap().source(),
            &file("folder/only.schem")
        );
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
        let other = app.add_tab(file("other.nbt"), None);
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
    fn comparing_textures_keeps_the_stack_camera_and_cut() {
        let cut = Some(LayerRange::new(3, 9));
        let mut app = ready_app(cut);
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        app.pack_library = TexturePackLibrary::new(root.clone());
        let bytes = test_pack();
        let saved = ["High", "Low"].map(|name| app.pack_library.import(name, &bytes).unwrap());
        app.packs = saved.to_vec();
        let layers = app.pack_library.layers().unwrap();
        let target = app.tabs[0].camera.look_target();
        let load = app.load_id;
        app.toggle_preview_textures();
        assert_ne!(app.load_id, load);
        assert!(!app.texture_packs_on());
        let bundled = texture_layers(app.preview_texture_library()).unwrap();
        assert!(bundled.is_empty());
        assert_eq!(app.packs, saved);
        assert_eq!(app.pack_library.state().unwrap().packs, saved);
        app.tabs[0].finish_file(&Metadata {
            max: [24.0; 3],
            ..metadata(0)
        });
        assert_eq!(app.tabs[0].camera.look_target(), target);
        assert_eq!(app.section(), cut);

        let load = app.load_id;
        app.update_packs(TexturePackLibrary::state);
        assert_eq!(app.load_id, load);
        app.toggle_preview_textures();
        assert_ne!(app.load_id, load);
        let restored = texture_layers(app.preview_texture_library()).unwrap();
        assert_eq!(restored, layers);

        app.toggle_preview_textures();
        let load = app.load_id;
        let [high, low] = saved;
        app.update_packs(|library| library.set_order(&[low.id, high.id]));
        assert_ne!(app.load_id, load);
        assert!(app.texture_packs_on());
        assert_eq!(app.packs[0].name, "Low");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disabling_the_last_bypassed_pack_keeps_the_built_in_preview() {
        let mut app = ready_app(None);
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        app.pack_library = TexturePackLibrary::new(root.clone());
        let pack = app.pack_library.import("Sky", &test_pack()).unwrap();
        let id = pack.id.clone();
        app.packs = vec![pack];
        let load = app.load_id;
        app.pack_busy = Some(id.clone());
        app.toggle_preview_textures();
        assert_eq!(app.load_id, load);
        assert!(app.texture_packs_on());

        app.pack_busy = None;
        app.toggle_preview_textures();
        let load = app.load_id;
        app.update_packs(|library| library.set_enabled(&id, false, |_| unreachable!()));
        app.toggle_preview_textures();
        assert!(app.page == Page::Viewer);
        assert!(app.texture_ui.picker.is_open());
        assert_eq!(app.load_id, load);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hidden_liquids_belong_to_the_tab_and_outlive_its_camera() {
        let water = HiddenLiquids {
            water: true,
            lava: false,
        };
        let lava = HiddenLiquids {
            water: false,
            lava: true,
        };
        let mut app = ready_app(None);
        app.preferences.world.enabled = true;
        app.world_enabled = true;
        let world = World::Folder("world/region".into());
        let id = app.add_tab(file("world/region/r.0.0.mca"), Some(world.clone()));
        app.toggle_liquid(Liquid::Water);
        app.switch_preview(id);
        assert_eq!(app.hidden_liquids(), HiddenLiquids::default());
        app.toggle_liquid(Liquid::Lava);
        app.switch_preview(0);
        assert_eq!(app.hidden_liquids(), water);

        let tab = &mut app.tabs[1];
        tab.enter_world([256.0, 64.0, 256.0], 384.0);
        tab.set_world_layers((-64, 319));
        tab.camera.set_section(Some(LayerRange::new(-64, 40)));
        let moved = app.open_region_or_tab(file("world/region/r.1.0.mca"), Some(world));
        assert_eq!(moved, id);
        let tab = &mut app.tabs[1];
        assert!(!tab.camera.is_world(), "the camera was replaced");
        tab.enter_world([768.0, 64.0, 256.0], 384.0);
        assert_eq!(tab.camera.section(), Some(LayerRange::new(-64, 40)));
        assert_eq!(tab.camera.hidden_liquids(), lava);

        app.preferences.world.enabled = false;
        app.apply_preview_preferences();
        assert!(!app.tabs[1].camera.is_world());
        assert_eq!(app.tabs[1].camera.hidden_liquids(), lava);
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
        app.gpu.lock().park(entry);
        app.loader_job = Some(id);
        let version = version();
        let mut tx = Tx::default();
        assert!(!app.finish_load(id + 1, Ok((metadata(123), version)), &mut tx));
        assert_eq!(app.loader_job, Some(id));
        assert!(app.gpu.lock().parked[0].loading);
        assert!(!app.finish_load(id, Ok((metadata(456), version)), &mut tx));
        assert_eq!(app.loader_job, None);
        {
            let gpu = app.gpu.lock();
            let entry = &gpu.parked[0];
            assert!(!entry.loading && entry.visible);
            assert!(matches!(entry.preview, Preview::Ready(_)));
            assert!(entry.source == Some(version));
            assert_eq!(entry.bytes, 456);
        }
        let source = file(&format!("{id}.nbt"));
        let tab = app.add_tab(source, None);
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
            .take_parked(&CacheKey::File(file("2.nbt")))
            .unwrap();
        assert!(!resources.discard_loading(2));
    }

    #[test]
    fn promoting_a_preload_keeps_its_charge_and_evicts_parked_scenes_first() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(None);
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let id = app.fresh_load();
        let mut loading = parked(&factory, id, 0, 0);
        loading.loading = true;
        loading.preview = Preview::Loading("Opening schematic", 0, 0);
        loading.started = Some(Instant::now());
        let tab = app.add_tab(file(&format!("{id}.nbt")), None);
        let bytes = crate::memory::parked_budget() / 2;
        {
            let mut gpu = app.gpu.lock();
            gpu.park(parked(&factory, 3, bytes, 1));
            gpu.park(loading);
            assert!(gpu.admit_file(id, bytes));
        }
        app.loader_job = Some(id);
        app.switch_preview(tab);
        let mut gpu = app.gpu.lock();
        assert!(gpu.admit_file(id, crate::memory::resident_budget() - 2 * bytes));
        assert_eq!(gpu.parked.len(), 1);
        assert!(gpu.admit_file(id, 1));
        assert!(gpu.parked.is_empty());
        assert!(gpu.scene.is_some());
    }

    #[test]
    fn a_preload_over_budget_releases_its_scene_before_upload() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let mut resources = GpuResources::default();
        let mut entry = parked(&factory, 1, 0, 0);
        let scene = Arc::downgrade(&entry.scene);
        entry.loading = true;
        resources.park(entry);
        assert!(resources.admit_file(1, crate::memory::parked_budget()));
        assert!(!resources.admit_file(1, 1));
        assert!(scene.upgrade().is_none());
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
        let region = file("world/region/r.0.1.mca");
        for (id, key) in [
            (2, CacheKey::File(file("2.nbt"))),
            (3, CacheKey::File(region.clone())),
            (4, CacheKey::World(World::Folder("world/region".into()))),
        ] {
            let mut entry = parked(&factory, id, 1, 1);
            entry.key = key;
            app.gpu.lock().park(entry);
        }
        app.add_tab(region, None);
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
    fn a_late_look_at_one_region_does_not_move_the_next() {
        let mut app = ready_app(None);
        let world = Some(World::Folder("world/region".into()));
        let [near, far] = ["world/region/r.0.0.mca", "world/region/r.9.0.mca"].map(file);
        let id = app.open_region_or_tab(near.clone(), world.clone());
        assert_eq!(app.open_region_or_tab(far.clone(), world), id);
        let there = world::region_focus((9, 0));
        app.tabs[1].camera.set_world(there, 64.0, false);
        let before = app.tabs[1].camera.look_target();

        app.reframe_region(id, &near, [8.0, 64.0, 8.0]);
        assert_eq!(app.tabs[1].camera.look_target(), before);
        app.reframe_region(id, &far, [4700.0, 64.0, 8.0]);
        assert_ne!(app.tabs[1].camera.look_target(), before);
    }

    #[test]
    fn changed_source_only_prompts_for_the_checked_load() {
        let mut app = ready_app(None);
        app.source = Some(version());
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::write(&path, b"changed").unwrap();
        let changed = source_version(&path.clone().into()).unwrap();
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
        app.active_key = Some(CacheKey::File(file("shown.nbt")));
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

        let other = app.add_tab(file("other.nbt"), None);
        app.tabs[0].source = file("shown.nbt");
        app.switch_preview(other);
        app.switch_preview(0);
        assert!(!check(&mut app, saved(1)), "closed, then shown again");
        assert!(check(&mut app, saved(2)), "saved again");
        assert!(check(&mut app, None), "deleted");
        assert!(!check(&mut app, None));

        app.source_changed = true;
        app.switch_preview(other);
        app.switch_preview(0);
        assert!(check(&mut app, None), "left open");
    }

    #[test]
    fn changing_schematic_projection_keeps_active_and_parked_previews() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut app = ready_app(None);
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let mut world = parked(&factory, 3, 1, 1);
        world.key = CacheKey::World(World::Woodlands(ShaderWorld::Overworld));
        app.gpu.lock().park(world);
        app.gpu.lock().park(parked(&factory, 2, 1, 1));
        app.gpu
            .lock()
            .set_scene(Some(Arc::new(Mutex::new(factory))));
        let id = app.load_id;
        app.preferences.schematic_orthographic ^= true;
        app.apply_preview_preferences();
        assert_eq!(
            app.tabs[0].camera.is_orthographic(),
            app.preferences.schematic_orthographic
        );
        assert_eq!(app.load_id, id);
        assert!(matches!(app.preview, Preview::Ready(_)));
        let other = app.add_tab(file("other.nbt"), None);
        app.switch_preview(other);
        let gpu = app.gpu.lock();
        assert_eq!(gpu.parked.len(), 3);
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
    fn early_camera_input_does_not_skip_framing_or_block_partial_preview_navigation() {
        let mut app = App::new();
        app.preferences = Preferences::default();
        let id = app.add_tab(file("large.schem"), None);
        app.switch_preview(id);
        scroll(&mut app, 48.0);
        assert!(!app.tabs[0].interacted);

        let mut model = metadata(0);
        model.min = [500.0; 3];
        model.max = [600.0; 3];
        app.tabs[0].apply_bounds(model.min, model.max);
        assert_eq!(app.tabs[0].camera.focus(), [550.0; 3]);
        let framed = camera_projection(&app);
        scroll(&mut app, 48.0);
        let zoomed = camera_projection(&app);
        assert!(!projections_match(framed, zoomed));
        app.tabs[0].finish_file(&model);
        assert!(projections_match(zoomed, camera_projection(&app)));
    }

    fn tab_runtime(count: usize) -> Runtime<App> {
        let mut app = App::new();
        app.preferences = Preferences::default();
        let files: Vec<_> = (1..=count)
            .map(|index| PathBuf::from(format!("tab-{index}.nbt")))
            .collect();
        app.open_files(
            files.clone(),
            files,
            app.navigation_epoch,
            &mut Tx::default(),
        );
        let mut rt = runtime(app);
        rt.on_key = Some(App::key);
        draw(&mut rt);
        rt
    }

    #[test]
    fn tab_chords_are_reserved_when_recording_but_saved_preview_bindings_win() {
        for count in [1, 3] {
            let mut rt = tab_runtime(count);
            rt.set_system_reduced_motion(true);
            let id = rt.state.tabs.last().unwrap().id;
            rt.update(|s, tx| s.activate(id, tx));
            let saved = rt.state.preferences.binding(Action::Fit);
            rt.state.recording = Some(Action::Fit);
            for (key, mods, text) in [
                (rune::PhysicalKeyCode::Digit1, Mods::CMD, Some("1".into())),
                (rune::PhysicalKeyCode::Digit1, Mods::CMD, None),
                (rune::PhysicalKeyCode::Digit9, Mods::CMD, None),
                (rune::PhysicalKeyCode::Tab, Mods::CTRL, None),
                (rune::PhysicalKeyCode::Tab, Mods::CTRL | Mods::SHIFT, None),
                (rune::PhysicalKeyCode::KeyW, Mods::CMD, None),
            ] {
                let input = PhysicalInput::Key {
                    key,
                    mods,
                    text,
                    pressed: true,
                    repeat: false,
                    consumed_mods: Mods::NONE,
                };
                rt.update(|s, tx| {
                    preferences_ui::record_physical_input(s, &input, tx);
                });
                assert_eq!(rt.state.recording, Some(Action::Fit));
                assert_eq!(rt.state.preferences.binding(Action::Fit), saved);
                assert!(rt.state.notice_text().unwrap().contains("tabs"));
            }

            rt.state.recording = None;
            let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            std::fs::write(&path, r#"{"bindings":{"fit":"mod+1"}}"#).unwrap();
            rt.state.preferences = Preferences::load(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            rt.state.active_tab_mut().unwrap().finish_file(&metadata(0));
            draw(&mut rt);
            let fitted = camera_projection(&rt.state);
            rt.state.camera_mut().unwrap().zoom(0.5);
            assert!(!projections_match(fitted, camera_projection(&rt.state)));
            press_with(&mut rt, Key::Command('1'), Mods::CMD);
            assert_eq!(rt.state.active, Some(id));
            assert!(projections_match(fitted, camera_projection(&rt.state)));
        }
    }

    #[test]
    fn numbered_shortcuts_use_current_positions_and_nine_selects_the_last_tab() {
        let mut rt = tab_runtime(10);
        let eighth = rt.state.tabs[7].id;
        let last = rt.state.tabs[9].id;
        press_with(&mut rt, Key::Command('8'), Mods::CMD);
        assert_eq!(rt.state.active, Some(eighth));
        press_with(&mut rt, Key::Command('9'), Mods::CMD);
        assert_eq!(rt.state.active, Some(last));

        let first = rt.state.tabs[0].id;
        let third = rt.state.tabs[2].id;
        press_with(&mut rt, Key::Command('1'), Mods::CMD);
        assert_eq!(rt.state.active, Some(first));
        press_with(&mut rt, Key::Command('w'), Mods::CMD);
        assert!(!rt.state.tabs.iter().any(|tab| tab.id == first));
        press_with(&mut rt, Key::Command('2'), Mods::CMD);
        assert_eq!(rt.state.active, Some(third));
    }

    #[test]
    fn control_tab_wraps_from_the_active_tab_instead_of_traversing_focus() {
        let mut rt = tab_runtime(3);
        let first = rt.state.tabs[0].id;
        let last = rt.state.tabs[2].id;
        rt.update(|_, tx| tx.focus("t-0", true));
        draw(&mut rt);
        let tab_focused =
            |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.role == "tab");
        assert!(tab_focused(&rt));
        press_with(&mut rt, Key::Command('8'), Mods::CMD);
        assert_eq!(rt.state.active, Some(first));
        assert!(tab_focused(&rt));
        press(&mut rt, Key::Tab);
        assert!(!tab_focused(&rt));
        assert_eq!(rt.state.active, Some(first));

        press_with(&mut rt, Key::Tab, Mods::CTRL | Mods::SHIFT);
        assert_eq!(rt.state.active, Some(last));
        assert_eq!(rt.presented_focus_key(), Some(VIEWPORT));
        press_with(&mut rt, Key::Tab, Mods::CTRL);
        assert_eq!(rt.state.active, Some(first));
        assert_eq!(rt.presented_focus_key(), Some(VIEWPORT));
    }

    #[test]
    fn mac_shifted_brackets_cycle_tabs_but_recording_never_switches_tabs() {
        let mut rt = tab_runtime(3);
        rt.set_key_platform(rune::KeyPlatform::Mac);
        let first = rt.state.tabs[0].id;
        let last = rt.state.tabs[2].id;
        press_with(&mut rt, Key::Command('{'), Mods::CMD | Mods::SHIFT);
        assert_eq!(rt.state.active, Some(last));
        press_with(&mut rt, Key::Command('}'), Mods::CMD | Mods::SHIFT);
        assert_eq!(rt.state.active, Some(first));

        rt.state.open_page(Page::Preferences);
        rt.state.recording = Some(Action::Fit);
        press_with(&mut rt, Key::Tab, Mods::CTRL);
        press_with(&mut rt, Key::Command('9'), Mods::CMD);
        assert_eq!(rt.state.active, Some(first));
        assert!(rt.state.page == Page::Preferences);
    }

    fn flight_runtime(preferences: Preferences) -> Runtime<App> {
        let mut app = ready_app(None);
        app.preferences = preferences;
        let mut rt = runtime(app);
        rt.on_key = Some(App::key);
        rt.poll = Some(App::poll);
        rt.set_modifier_keys(true);
        draw(&mut rt);
        press(&mut rt, Key::Text("v".into()));
        assert!(rt.state.spectator);
        rt
    }

    fn physical(key: PhysicalKeyCode, pressed: bool, mods: Mods) -> PhysicalInput {
        PhysicalInput::Key {
            key,
            mods,
            pressed,
            repeat: false,
            text: None,
            consumed_mods: Mods::NONE,
        }
    }

    fn flight_step(rt: &mut Runtime<App>) -> [f64; 3] {
        rt.step_headless(0.1);
        rt.state.tabs[0].camera.eye64()
    }

    fn stopped_eye(rt: &mut Runtime<App>) -> [f64; 3] {
        for _ in 0..8 {
            flight_step(rt);
        }
        let eye = flight_step(rt);
        assert_eq!(flight_step(rt), eye, "the camera must stop after coasting");
        eye
    }

    #[test]
    fn viewport_space_rises_on_hold_and_stops_on_logical_or_physical_release() {
        let mut rt = flight_runtime(Preferences::default());
        let start = flight_step(&mut rt);
        let space = KeyEvent::from(Key::Text(" ".into()));
        rt.key(space.clone());
        rt.step_headless(0.0);
        let rising = flight_step(&mut rt);
        assert!(rising[1] > start[1]);
        rt.repeat_key(space.clone());
        assert!(flight_step(&mut rt)[1] > rising[1]);
        rt.key_up(space.clone());
        let stopped = stopped_eye(&mut rt);
        assert_eq!([stopped[0], stopped[2]], [start[0], start[2]]);

        let key = PhysicalKeyCode::Space;
        rt.key_with(space, key, Some(' '));
        rt.key_with(
            KeyEvent::from(Key::Text("w".into())),
            PhysicalKeyCode::KeyW,
            Some('w'),
        );
        rt.step_headless(0.0);
        let diagonal = flight_step(&mut rt);
        assert!(diagonal[1] > stopped[1] && diagonal[2] < stopped[2]);
        rt.physical_input(physical(key, false, Mods::NONE));
        rt.physical_input(physical(PhysicalKeyCode::KeyW, false, Mods::NONE));
        let stopped = stopped_eye(&mut rt);

        rt.physical_input(physical(key, true, Mods::NONE));
        rt.step_headless(0.0);
        assert!(flight_step(&mut rt)[1] > stopped[1]);
        rt.physical_input(physical(key, false, Mods::NONE));
        stopped_eye(&mut rt);
    }

    #[test]
    fn flight_tracks_modifier_keys_and_flags_independently_of_forward_motion() {
        let mut rt = flight_runtime(Preferences::default());
        let start = flight_step(&mut rt);
        rt.physical_input(PhysicalInput::Modifiers(Mods::CTRL));
        rt.step_headless(0.0);
        assert_eq!(flight_step(&mut rt), start);
        rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
        // AppKit sends the key transition before the new flags.
        let shift = PhysicalKeyCode::ShiftLeft;
        rt.physical_input(physical(shift, true, Mods::NONE));
        rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
        rt.step_headless(0.0);
        let down = flight_step(&mut rt);
        assert!(down[1] < start[1]);
        let w = PhysicalKeyCode::KeyW;
        let forward = KeyEvent {
            key: Key::Text("W".into()),
            mods: Mods::SHIFT,
        };
        rt.key_with(forward, w, Some('w'));
        rt.step_headless(0.0);
        let diagonal = flight_step(&mut rt);
        assert!(diagonal[1] < down[1] && diagonal[2] < down[2]);
        let both = Mods {
            shift: true,
            ..Mods::CTRL
        };
        rt.physical_input(PhysicalInput::Modifiers(both));
        rt.physical_input(physical(PhysicalKeyCode::ControlLeft, false, both));
        rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
        rt.step_headless(0.0);
        for _ in 0..5 {
            flight_step(&mut rt);
        }
        let still_descending = flight_step(&mut rt);
        let next = flight_step(&mut rt);
        assert!(next[1] < still_descending[1] - 0.5 && next[2] < still_descending[2]);
        rt.physical_input(physical(shift, false, Mods::SHIFT));
        rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
        for _ in 0..12 {
            flight_step(&mut rt);
        }
        let level = flight_step(&mut rt);
        let next = flight_step(&mut rt);
        assert!((next[1] - level[1]).abs() < 1e-5 && next[2] < level[2]);
        rt.physical_key_input(
            physical(w, false, Mods::NONE),
            KeyEvent::from(Key::Text("w".into())),
            Some('w'),
        );
        let stopped = stopped_eye(&mut rt);
        rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
        rt.step_headless(0.0);
        assert!(flight_step(&mut rt)[1] < stopped[1]);
        rt.physical_input(PhysicalInput::FocusLost);
        rt.step_headless(0.0);
        assert!(!rt.state.spectator);
        rt.key(KeyEvent::from(Key::Text("v".into())));
        rt.step_headless(0.0);
        assert!(rt.state.spectator);
        let reentered = rt.state.tabs[0].camera.eye64();
        assert_eq!(flight_step(&mut rt), reentered);
    }

    #[test]
    fn rebound_vertical_keys_replace_space_and_shift() {
        let mut preferences = Preferences::default();
        for (action, letter) in [(Action::FlyUp, 'e'), (Action::FlyDown, 'q')] {
            let event = KeyEvent::from(Key::Text(letter.to_string()));
            preferences
                .assign_binding(action, crate::preferences::key_chord(&event).unwrap())
                .unwrap();
        }
        let mut rt = flight_runtime(preferences);
        let start = flight_step(&mut rt);
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        rt.step_headless(0.0);
        assert_eq!(flight_step(&mut rt), start);
        rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
        rt.step_headless(0.0);
        assert_eq!(flight_step(&mut rt), start);
        rt.physical_input(PhysicalInput::Modifiers(Mods::CTRL));
        rt.step_headless(0.0);
        assert_eq!(flight_step(&mut rt), start);
        rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
        let up = KeyEvent::from(Key::Text("e".into()));
        rt.key(up.clone());
        rt.step_headless(0.0);
        assert!(flight_step(&mut rt)[1] > start[1]);
        rt.key_up(up);
        let stopped = stopped_eye(&mut rt);
        rt.key(KeyEvent::from(Key::Text("q".into())));
        rt.step_headless(0.0);
        assert!(flight_step(&mut rt)[1] < stopped[1]);
        rt.key(KeyEvent::from(Key::Escape));
        rt.step_headless(0.0);
        assert!(!rt.state.spectator);
    }

    #[test]
    fn custom_control_descent_and_forward_motion_do_not_close_the_tab() {
        let mut app = ready_app(None);
        app.preferences = Preferences::default();
        app.preferences
            .assign_binding(
                Action::FlyDown,
                crate::preferences::KeyChord::Hold(crate::preferences::HoldKey::Control),
            )
            .unwrap();
        let mut tx = Tx::default();
        app.toggle_flying(&mut tx);
        let mods = Mods {
            ctrl: true,
            cmd: true,
            ..Default::default()
        };
        let down = Key::Modifier {
            modifier: rune::Modifier::ControlLeft,
            pressed: true,
        };
        assert!(app.key(&KeyEvent { key: down, mods }, &mut tx));
        assert!(app.key(
            &KeyEvent {
                key: Key::Command('w'),
                mods
            },
            &mut tx
        ));
        assert!(app.spectator);
        let start = app.tabs[0].camera.eye64();
        app.poll(0.1, &mut tx);
        let moved = app.tabs[0].camera.eye64();
        assert!(moved[1] < start[1] && moved[2] < start[2]);
        app.preferences.clear_binding(Action::FlyForward);
        assert!(app.key(
            &KeyEvent {
                key: Key::Command('w'),
                mods: Mods::CMD,
            },
            &mut tx
        ));
        assert!(app.spectator && app.active.is_some());
        app.preferences.clear_binding(Action::FlyExit);
        assert!(app.key(&KeyEvent::from(Key::Escape), &mut tx));
        assert!(!app.spectator);
        assert!(app.movement.is_empty());
    }

    #[test]
    fn find_during_flight_only_transfers_focus_to_an_available_filter() {
        let mut app = ready_app(None);
        app.preferences = Preferences::default();
        let mut tx = Tx::default();
        app.toggle_flying(&mut tx);
        let find = KeyEvent {
            key: Key::Command('f'),
            mods: Mods {
                cmd: true,
                ctrl: true,
                ..Default::default()
            },
        };
        app.library = Library::demos();
        app.key(&find, &mut tx);
        assert!(app.spectator && app.library_filter.is_none());
        app.library = Library::files(vec!["file.schem".into()], false);
        app.key(&find, &mut tx);
        assert!(!app.spectator && app.library_filter.is_some());
    }

    #[test]
    fn a_non_latin_flight_key_stops_movement_on_physical_release() {
        let mut app = ready_app(None);
        app.preferences = Preferences::default();
        let mut rt = runtime(app);
        rt.on_key = Some(App::key);
        draw(&mut rt);
        press(&mut rt, Key::Text("v".into()));
        let key = rune::PhysicalKeyCode::KeyW;
        let event = KeyEvent::from(Key::Text("ц".into()));
        rt.key_with(event.clone(), key, Some('ц'));
        rt.frame(0.0);
        assert!(
            rt.state
                .movement
                .contains(&(Action::FlyForward, FlightKey::Key(Some(key))))
        );
        rt.physical_key_input(
            PhysicalInput::Key {
                key,
                mods: Mods::default(),
                pressed: false,
                repeat: false,
                text: None,
                consumed_mods: Mods::default(),
            },
            event,
            Some('ц'),
        );
        rt.frame(0.0);
        assert!(rt.state.movement.is_empty());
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
        std::fs::create_dir_all(&region).unwrap();
        let dimension = ShaderWorld::Overworld;
        let start = resources::woodlands_start(dimension);
        let mut bytes = resources::woodlands(dimension, start).unwrap();
        for (chunk, location) in bytes[..4096].as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if chunk % 32 >= 4 || chunk / 32 < 28 {
                *location = [0; 4];
            }
        }
        let [opened, sibling] = ["r.1.0.mca", "r.0.0.mca"].map(|name| region.join(name));
        std::fs::write(&opened, bytes).unwrap();
        std::fs::write(&sibling, [0; 8192]).unwrap();
        let [opened, sibling] = [opened, sibling].map(Source::File);
        assert_eq!(world::start_focus(&opened), Some([568.0, 64.0, 456.0]));
        assert_eq!(world::start_focus(&sibling), Some([256.0, 64.0, 256.0]));

        for empty_view in [false, true] {
            let mut app = App::new();
            app.preferences.world = Default::default();
            app.preferences.world.enabled = true;
            app.world_enabled = true;
            app.started = true;
            app.shader_packs = Default::default();
            app.setup(Arc::new(|| ()));
            app.set_gpu(&gpu.device, &gpu.queue);
            let sparse = app.add_tab(opened.clone(), None);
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
            let id = app.add_tab(sibling.clone(), None);
            app.switch_preview(id);
            assert!(app.active_tab().unwrap().loaded);
            let [shown, new] = [&app.tabs[0], &app.tabs[1]];
            assert!(new.layers.is_some() && new.layers == shown.layers);
            assert!(new.highest.is_some() && new.highest == shown.highest);

            // A region shown for the first time beside its loaded neighbour.
            app.tabs[0].camera = app.new_camera(true);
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
        let x = rail[0] + section::TRACK_X;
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
        let x = rail[0] + section::TRACK_X;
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
    fn wheeling_beside_the_track_zooms_and_flying_over_it_changes_speed() {
        let mut rt = runtime(ready_app(None));
        rt.state.preferences = Preferences::default();
        rt.on_key = Some(App::key);
        draw(&mut rt);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let y = rail[1] + rail[3] * 0.5;
        let wheel = |x| {
            WheelEvent::new(0.0, -48.0)
                .at(x, y)
                .phase(rune::GesturePhase::Moved)
        };
        let before = camera_projection(&rt.state);
        rt.wheel_event(wheel(rail[0] + 40.0));
        rt.frame(0.0);
        assert_eq!(rt.state.section(), None);
        assert!(!projections_match(before, camera_projection(&rt.state)));

        press(&mut rt, Key::Text("v".into()));
        let speed = rt.state.tabs[0].camera.flight_speed();
        rt.wheel_event(wheel(rail[0] + section::TRACK_X));
        rt.frame(0.0);
        assert_eq!(rt.state.section(), None);
        assert!(rt.state.tabs[0].camera.flight_speed() < speed);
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

    /// A world in a view that somebody has moved.
    fn world_app(highest: Option<i32>) -> App {
        let mut app = ready_app(None);
        app.preferences.set_invert_scroll(false);
        let tab = &mut app.tabs[0];
        tab.camera.set_world([8.0, 64.0, 8.0], 384.0, true);
        tab.set_world_layers((-64, 319));
        tab.highest = highest;
        tab.interacted = true;
        app
    }

    fn draw(rt: &mut Runtime<App>) {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
    }

    fn click(rt: &mut Runtime<App>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is drawn"));
        rt.pointer_move(x, y);
        draw(rt);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        draw(rt);
    }

    fn drag_to(rt: &mut Runtime<App>, x: f32, y: f32) -> LayerRange {
        rt.pointer_move(x, y);
        rt.frame(0.0);
        rt.state.section().expect("the drag keeps a section")
    }

    #[test]
    fn a_world_rail_moves_only_the_top_edge() {
        let mut app = world_app(Some(150));
        app.set_section(LayerRange::new(-64, 100));
        let mut rt = runtime(app);
        rt.frame(0.0);
        assert!(rt.presented("section-high").is_some());
        assert!(rt.presented("section-low").is_none());
        assert!(rt.presented("section-marker").is_some());

        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let x = rail[0] + section::TRACK_X;
        rt.pointer_move(x, rail[1] + rail[3] - 2.0);
        rt.pointer_down(x, rail[1] + rail[3] - 2.0);
        rt.frame(0.0);
        let pressed = rt.state.section().expect("a press cuts the world");
        assert_eq!(pressed.low, -64);
        assert!(pressed.high < -55, "{pressed:?}");
        let moved = drag_to(&mut rt, x, rail[1] + rail[3] * 0.5);
        assert_eq!(moved.low, -64);
        assert!((120..=135).contains(&moved.high), "{moved:?}");
        assert!(rt.presented("section-ruler").is_none());
    }

    #[test]
    fn world_steps_start_at_the_marker_and_clear_at_the_top() {
        let high = |app: &App| app.section().map(|cut| cut.high);
        let mut wheel = WheelEvent::new(0.0, -24.0);
        wheel.ticks = Some(-1.0);
        let mut app = world_app(Some(150));
        app.section_wheel(&wheel);
        assert_eq!(high(&app), Some(150));
        app.section_wheel(&wheel);
        assert_eq!(high(&app), Some(149));
        app.step_section(1);
        app.step_section(1);
        assert_eq!(high(&app), Some(151));
        app.step_section(168);
        assert_eq!(high(&app), None);
        app.adjust_section_edge(Edge::High, -1);
        assert_eq!(high(&app), Some(150));

        let mut app = world_app(None);
        app.section_wheel(&wheel);
        assert_eq!(high(&app), Some(318));
    }

    #[test]
    fn streaming_does_not_move_the_marker_or_the_cut_during_a_drag() {
        let marker = |rt: &Runtime<App>| rt.state.rail().expect("the world has a rail").mode;
        let mut rt = runtime(world_app(Some(150)));
        rt.frame(0.0);
        let (x, y) = rt.find("section-high").expect("the top handle is drawn");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        assert_eq!(
            rt.state.section(),
            None,
            "a press on the handle cuts nothing"
        );
        rt.update(|s, _| s.tabs[0].highest = Some(250));
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let stuck = rail[1] + rt.state.rail().unwrap().marker_y(rail[3]).unwrap() + 2.0;
        assert_eq!(drag_to(&mut rt, x, stuck).high, 150);
        rt.update(|s, _| s.tabs[0].highest = Some(90));
        rt.frame(0.0);
        assert_eq!(rt.state.section(), Some(LayerRange::new(-64, 150)));
        assert_eq!(marker(&rt), Mode::Ceiling { marker: Some(150) });
        rt.pointer_up(x, stuck);
        rt.frame(0.0);
        assert_eq!(marker(&rt), Mode::Ceiling { marker: Some(90) });
        assert_eq!(rt.state.section(), Some(LayerRange::new(-64, 150)));
    }

    #[test]
    fn a_dragged_world_handle_stays_under_the_pointer_except_at_the_marker() {
        let mut rt = runtime(world_app(Some(150)));
        draw(&mut rt);
        let (x, top) = rt.find("section-high").expect("the top handle is drawn");
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        let marker = rail[1] + rt.state.rail().unwrap().marker_y(rail[3]).unwrap();
        rt.pointer_move(x, top);
        rt.pointer_down(x, top);
        let (below, above) = (marker + 40.0, marker - 40.0);
        let mut y = top;
        for end in [below, above, below, above] {
            let step = (end - y).signum();
            let mut held = 0;
            while (end - y) * step > 0.0 {
                y += step;
                let high = drag_to(&mut rt, x, y).high;
                rt.settle_all();
                rt.frame(0.0);
                let (_, handle) = rt.find("section-high").expect("the top handle is drawn");
                if high == 150 {
                    held += 1;
                    assert!((handle - marker).abs() < 0.5, "{handle} off {marker}");
                } else {
                    assert!((handle - y).abs() < 1.0, "{handle} is not under {y}");
                }
            }
            assert!((11..=13).contains(&held), "held for {held} pt toward {end}");
        }
        rt.pointer_up(x, y);
    }

    #[test]
    fn layers_beside_the_marker_stay_reachable() {
        let mut rt = typing(world_app(Some(150)));
        for beside in [149, 151] {
            type_layer(&mut rt, "section-high-number", &beside.to_string());
            assert_eq!(rt.state.section(), Some(LayerRange::new(-64, beside)));
            rt.update(|s, _| s.step_section(150 - beside));
            assert_eq!(rt.state.section(), Some(LayerRange::new(-64, 150)));
            rt.update(|s, _| s.step_section(beside - 150));
            assert_eq!(rt.state.section(), Some(LayerRange::new(-64, beside)));
        }

        rt.update(|s, _| s.set_section(LayerRange::new(-64, 150)));
        draw(&mut rt);
        let (x, y) = rt.find("section-high").expect("the top handle is drawn");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        assert_eq!(drag_to(&mut rt, x, y + 4.0).high, 150);
        rt.physical_input(PhysicalInput::Modifiers(Mods {
            shift: true,
            ..Mods::default()
        }));
        assert_eq!(drag_to(&mut rt, x, y + 5.0).high, 150);
        assert_eq!(drag_to(&mut rt, x, y + 11.0).high, 149);
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        assert_eq!(drag_to(&mut rt, x, y + 11.2).high, 149);
        rt.pointer_up(x, y + 11.2);
        rt.frame(0.0);
        assert_eq!(rt.state.section(), Some(LayerRange::new(-64, 149)));
    }

    #[test]
    fn holding_shift_slows_a_drag_without_a_jump() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(0, 60))));
        rt.frame(0.0);
        let (x, y) = rt.find("section-high").expect("the top handle is drawn");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        let start = drag_to(&mut rt, x, y + 100.0).high;
        rt.physical_input(PhysicalInput::Modifiers(Mods {
            shift: true,
            ..Mods::default()
        }));
        let slow = drag_to(&mut rt, x, y + 180.0).high;
        assert!((1..=3).contains(&(start - slow)), "{start} to {slow}");
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        let end = drag_to(&mut rt, x, y + 234.0).high;
        assert!((9..=11).contains(&(slow - end)), "{slow} to {end}");
    }

    fn typing(app: App) -> Runtime<App> {
        let mut rt = runtime(app);
        rt.on_key = Some(App::key);
        rt.frame(0.0);
        let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
        rt.pointer_move(rail[0] + section::TRACK_X, rail[1] + rail[3] * 0.5);
        draw(&mut rt);
        rt
    }

    fn press(rt: &mut Runtime<App>, key: Key) {
        press_with(rt, key, Mods::NONE);
    }

    fn press_with(rt: &mut Runtime<App>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        draw(rt);
    }

    fn type_layer(rt: &mut Runtime<App>, number: &str, layer: &str) {
        click(rt, number);
        for letter in layer.chars() {
            press(rt, Key::Text(letter.to_string()));
        }
        press(rt, Key::Enter);
    }

    #[test]
    fn a_typed_layer_applies_clamps_or_is_rejected() {
        let mut rt = typing(world_app(Some(150)));
        type_layer(&mut rt, "section-high-number", "40");
        assert_eq!(rt.state.section(), Some(LayerRange::new(-64, 40)));
        assert!(rt.state.section_entry.is_none());

        type_layer(&mut rt, "section-high-number", "fv");
        press(&mut rt, Key::PageDown);
        let entry = rt.state.section_entry.as_ref().expect("still typing");
        assert!(entry.invalid);
        assert_eq!(entry.edit.text, "fv");
        assert!(!rt.state.spectator, "shortcuts stay off while typing");
        assert_eq!(rt.state.section(), Some(LayerRange::new(-64, 40)));
        press(&mut rt, Key::Escape);
        assert!(rt.state.section_entry.is_none());
        assert_eq!(rt.state.section(), Some(LayerRange::new(-64, 40)));

        type_layer(&mut rt, "section-high-number", "-9999");
        assert_eq!(rt.state.section(), Some(LayerRange::new(-64, -64)));
        type_layer(&mut rt, "section-high-number", "9999");
        assert_eq!(rt.state.section(), None);
    }

    #[test]
    fn each_number_of_a_range_types_its_own_edge() {
        let mut rt = typing(ready_app(Some(LayerRange::new(10, 50))));
        type_layer(&mut rt, "section-low-number", "20");
        assert_eq!(rt.state.section(), Some(LayerRange::new(20, 50)));
        type_layer(&mut rt, "section-high-number", "99");
        assert_eq!(rt.state.section(), Some(LayerRange::new(20, 63)));
        type_layer(&mut rt, "section-high-number", "5");
        assert_eq!(rt.state.section(), Some(LayerRange::new(20, 20)));
    }

    #[test]
    fn a_short_schematic_types_layers_from_the_full_and_a_thin_range() {
        let mut app = app_with_layers(0, 2);
        app.preview = Preview::Ready(metadata(0));
        let mut rt = typing(app);
        assert_eq!(rt.state.section(), None);
        type_layer(&mut rt, "section-low-number", "1");
        assert_eq!(rt.state.section(), Some(LayerRange::new(1, 2)));
        assert!(rt.presented("section-ruler").is_some());
        type_layer(&mut rt, "section-high-number", "1");
        assert_eq!(rt.state.section(), Some(LayerRange::new(1, 1)));
        type_layer(&mut rt, "section-low-number", "0");
        assert_eq!(rt.state.section(), Some(LayerRange::new(0, 1)));
        type_layer(&mut rt, "section-high-number", "2");
        assert_eq!(rt.state.section(), None);
    }

    #[test]
    fn a_thin_range_keeps_its_picker_beside_the_numbers() {
        for layer in [0, 20, 37, 63] {
            let mut rt = typing(ready_app(Some(LayerRange::new(layer, layer))));
            let shown = |rt: &Runtime<App>| {
                ["section-rail", "section-ruler", "section-readout"]
                    .map(|key| rt.presented(key).expect(key).0)
            };
            let [rail, ruler, readout] = shown(&rt);
            assert!(
                readout[1] >= ruler[1] + ruler[3] || readout[1] + readout[3] <= ruler[1],
                "layer {layer}: {ruler:?} {readout:?}"
            );
            assert!(readout[1] >= rail[1] && readout[1] + readout[3] <= rail[1] + rail[3]);
            click(&mut rt, "section-high-number");
            assert!(rt.state.section_entry.is_some());
            assert_eq!(shown(&rt), [rail, ruler, readout], "editing moves nothing");
        }
    }

    #[test]
    fn empty_space_beside_the_track_orbits_instead_of_cutting() {
        for app in [
            world_app(Some(150)),
            ready_app(Some(LayerRange::new(10, 50))),
        ] {
            let section = app.section();
            let mut rt = runtime(app);
            draw(&mut rt);
            let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
            let (x, y) = (rail[0] + 40.0, rail[1] + rail[3] * 0.25);
            rt.pointer_move(x, y);
            draw(&mut rt);
            let forward = rt.state.tabs[0].camera.forward();
            rt.pointer_down(x, y);
            rt.frame(0.0);
            assert_eq!(rt.state.section(), section);
            rt.pointer_move(x + 40.0, y);
            rt.frame(0.0);
            rt.pointer_up(x + 40.0, y);
            draw(&mut rt);
            assert_eq!(rt.state.section(), section);
            assert_ne!(rt.state.tabs[0].camera.forward(), forward, "no orbit");
        }
    }

    #[test]
    fn the_press_layer_keeps_the_cursors_below_it() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(10, 50))));
        draw(&mut rt);
        for (key, cursor) in [
            ("section-high", rune::Cursor::ResizeRow),
            ("section-band", rune::Cursor::Grab),
        ] {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is drawn"));
            rt.pointer_move(x, y);
            draw(&mut rt);
            assert_eq!(rt.cursor(), cursor, "{key}");
        }
    }

    #[test]
    fn a_double_click_clears_the_cut_wherever_the_handle_moves() {
        for (start, y) in [(100, 103.0), (100, 100.0), (100, 250.0), (-20, 60.0)] {
            let mut app = world_app(Some(150));
            app.set_section(LayerRange::new(-64, start));
            let mut rt = runtime(app);
            draw(&mut rt);
            let (rail, _) = rt.presented("section-rail").expect("rail is drawn");
            let (x, y) = (rail[0] + section::TRACK_X, rail[1] + y);
            rt.pointer_move(x, y);
            rt.frame(0.0);
            for _ in 0..2 {
                rt.pointer_down(x, y);
                rt.frame(0.05);
                rt.pointer_up(x, y);
                rt.frame(0.05);
            }
            assert_eq!(rt.state.section(), None, "from {start} at {y}");
        }
        let mut rt = runtime(ready_app(Some(LayerRange::new(10, 50))));
        draw(&mut rt);
        let (x, y) = rt.find("section-high").expect("the top handle is drawn");
        rt.pointer_move(x, y);
        rt.frame(0.0);
        for _ in 0..2 {
            rt.pointer_down(x, y);
            rt.frame(0.05);
            rt.pointer_up(x, y);
            rt.frame(0.05);
        }
        assert_eq!(rt.state.section(), None);
    }

    /// Where fixed points of the world land on screen.
    fn picture(app: &App) -> [[f32; 2]; 3] {
        let frame = app.tabs[0].camera.frame_camera(false);
        [[8.0, 64.0, 8.0], [20.0, -50.0, 3.0], [-5.0, 10.0, 30.0]].map(|point: [f32; 3]| {
            let at: [f32; 3] = std::array::from_fn(|i| point[i] + frame.offset[i]);
            let row = |row: usize| {
                let m = &frame.view_projection;
                m[row] * at[0] + m[4 + row] * at[1] + m[8 + row] * at[2] + m[12 + row]
            };
            [row(0) / row(3), row(1) / row(3)]
        })
    }

    fn assert_same_picture(before: [[f32; 2]; 3], app: &App) {
        let after = picture(app);
        let moved = |(a, b): (&f32, &f32)| (a - b).abs() > 1e-3;
        assert!(
            !before
                .as_flattened()
                .iter()
                .zip(after.as_flattened())
                .any(moved),
            "{before:?} became {after:?}"
        );
    }

    #[test]
    fn resuming_a_shader_during_world_load_keeps_perspective_and_finds_the_surface() {
        for before_framing in [true, false] {
            let mut app = App::new();
            app.preferences = Preferences::default();
            let source = file("world/region/r.0.0.mca");
            let id = app.add_tab(source.clone(), Some(World::Folder("world/region".into())));
            app.active = Some(id);
            app.preview = Preview::Loading("Loading region", 0, 0);
            app.shader_packs.active = Some("Dusk".into());
            assert!(app.tabs[0].camera.is_orthographic());
            if before_framing {
                app.toggle_preview_shader();
            }
            app.tabs[0].enter_world([256.0, 64.0, 256.0], 384.0);
            if !before_framing {
                app.toggle_preview_shader();
            }
            app.reframe_region(id, &source, [8.0, 64.0, 8.0]);
            app.streamer = Some(world::Streamer::idle(7, &[(150.5, false)]));
            app.stream_event(7, info(1, 1, true), &mut Tx::default());
            assert!(!app.tabs[0].camera.is_orthographic());
            assert_eq!(app.tabs[0].camera.focus(), [8.0, 150.5, 8.0]);
        }
    }

    fn info(blocks: i64, parts: u32, bounded: bool) -> Event {
        Event::Info {
            info: litematica_preview_core::PreviewInfo {
                block_count: blocks,
                part_count: parts,
                ..Default::default()
            },
            min_layer: -64,
            max_layer: if blocks > 0 { 90 } else { 319 },
            resident_bytes: 0,
            bounded,
            settled: false,
        }
    }

    #[test]
    fn a_first_cut_keeps_the_picture_when_more_terrain_loads() {
        for ortho in [true, false] {
            let mut app = world_app(Some(200));
            app.tabs[0].camera.set_orthographic(ortho);
            app.streamer = Some(world::Streamer::idle(7, &[(64.5, false), (-49.5, true)]));
            app.tabs[0].interacted = false;
            app.stream_event(7, info(1, 1, true), &mut Tx::default());
            assert_eq!(app.tabs[0].camera.focus()[1], 64.5);
            let before = picture(&app);
            app.set_section(LayerRange::new(-64, -50));
            assert_same_picture(before, &app);
            app.stream_event(7, info(1, 1, true), &mut Tx::default());
            assert_same_picture(before, &app);
            // The view leaves the only loaded column on its way down, so nothing is hit.
            assert!((app.tabs[0].camera.focus()[1] + 49.5).abs() < 1e-3);
            app.reset_section();
            assert_same_picture(before, &app);
        }
    }

    #[test]
    fn hiding_something_before_terrain_loads_leaves_the_start_height_to_it() {
        let hide: [fn(&mut App); 2] = [
            |app| app.toggle_liquid(Liquid::Water),
            |app| app.set_section(LayerRange::new(-64, 200)),
        ];
        for hide in hide {
            let mut app = world_app(None);
            app.tabs[0].interacted = false;
            hide(&mut app);
            app.streamer = Some(world::Streamer::idle(7, &[(150.5, false)]));
            app.stream_event(7, info(1, 1, true), &mut Tx::default());
            assert_eq!(app.tabs[0].camera.focus()[1], 150.5);
        }
    }

    #[test]
    fn the_pivot_follows_cuts_except_in_motion_or_flight() {
        let mut app = world_app(Some(200));
        app.streamer = Some(world::Streamer::idle(7, &[(64.5, false), (-49.5, true)]));
        let height = |app: &App| app.tabs[0].camera.focus()[1];
        app.tabs[0]
            .camera
            .preset(crate::render::camera::Preset::Top);
        app.set_section(LayerRange::new(-64, -50));
        assert!((height(&app) + 49.5).abs() < 1e-3, "hit under the cut");
        app.reset_section();
        assert!((height(&app) - 64.5).abs() < 1e-3, "hit back on the ground");

        app.tabs[0].camera.zoom(0.5);
        app.tabs[0].camera.animate_fit(0.0);
        assert!(app.tabs[0].camera.is_animating());
        app.set_section(LayerRange::new(-64, -50));
        assert!(
            app.tabs[0].camera.is_animating(),
            "the cut stops the motion"
        );
        app.poll(10.0, &mut Tx::default());
        assert!(!app.tabs[0].camera.is_animating());
        assert!((height(&app) + 49.5).abs() < 1e-3, "caught up after moving");

        app.reset_section();
        app.toggle_flying(&mut Tx::default());
        let eye = app.tabs[0].camera.eye64();
        app.set_section(LayerRange::new(-64, -50));
        assert_eq!(app.tabs[0].camera.eye64(), eye);
        assert!(app.spectator);
    }

    #[test]
    fn a_deep_cut_in_a_zoomed_view_keeps_the_shadows_below_it() {
        use crate::render::context::tests::{SIDE, capture, column, load};

        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let batch = column((0, 0), &[([0.0, 16.0], 0), ([6.0, 10.0], 4)]);
        let mut scene = load(&gpu, &batch, Default::default());
        scene.set_world_sun(Some(600.0));
        let mut app = world_app(Some(254));
        let camera = &mut app.tabs[0].camera;
        camera.resize(SIDE as f32, SIDE as f32);
        camera.set_world([7.5, 254.0, 7.5], 384.0, true);
        camera.preset(crate::render::camera::Preset::Top);
        camera.zoom_at(8.0 / camera.span(), camera.viewport_center(), None);
        app.set_section(LayerRange::new(-64, 5));
        let image = capture(&mut scene, &app.tabs[0].camera);
        let floor = |block: u32| {
            let pixel = (block - 4) * 32;
            image[((pixel * SIDE + pixel) * 4) as usize]
        };
        let (shaded, open) = (floor(5), floor(11));
        assert!(shaded + 20 < open, "no shadow: {shaded} {open}");
    }

    #[test]
    fn terrain_with_only_cut_faces_still_marks_its_highest_layer() {
        let mut app = world_app(None);
        app.streamer = Some(world::Streamer::idle(7, &[(64.5, false)]));
        app.stream_event(7, info(0, 0, false), &mut Tx::default());
        assert_eq!(app.tabs[0].highest, None);
        app.step_section(-1);
        assert_eq!(app.section(), Some(LayerRange::new(-64, 318)));
        app.reset_section();
        app.stream_event(7, info(5, 0, true), &mut Tx::default());
        assert_eq!(app.tabs[0].highest, Some(90));
        app.step_section(-1);
        assert_eq!(app.section(), Some(LayerRange::new(-64, 90)));
    }

    fn copy_label(rt: &Runtime<App>) -> String {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("copy-image"))
            .expect("copy button")
            .label
            .expect("copy button label")
    }

    fn request_copy(rt: &mut Runtime<App>) -> u64 {
        click(rt, "copy-image");
        assert!(matches!(rt.state.capture.take(), Some(Capture::Copy)));
        assert_eq!(copy_label(rt), "Copy image");
        let image = preview_image::PreviewImage::new(1, 1, vec![255; 4]).unwrap();
        rt.update(|s, tx| s.copy_png(image.png_bytes().unwrap(), tx));
        rt.take_copy_request().unwrap().id().unwrap()
    }

    #[test]
    fn copy_confirmation_starts_on_clipboard_success_and_expires_before_the_toast() {
        let mut rt = runtime(ready_app(None));
        rt.poll = Some(App::poll);
        draw(&mut rt);
        let id = request_copy(&mut rt);
        rt.frame(1.0);
        assert_eq!(copy_label(&rt), "Copy image");
        assert!(rt.complete_copy(id, Ok(())));
        draw(&mut rt);
        assert_eq!(copy_label(&rt), "Image copied");
        rt.frame(1.9);
        assert_eq!(copy_label(&rt), "Image copied");
        rt.frame(0.2);
        assert_eq!(copy_label(&rt), "Copy image");
        assert_eq!(rt.state.notice_text(), Some("Preview image copied."));
    }

    #[test]
    fn retrying_copy_clears_success_and_reports_clipboard_failure() {
        let mut rt = runtime(ready_app(None));
        draw(&mut rt);
        let first = request_copy(&mut rt);
        assert!(rt.complete_copy(first, Ok(())));
        draw(&mut rt);
        assert_eq!(copy_label(&rt), "Image copied");
        let retry = request_copy(&mut rt);
        assert_ne!(rt.state.notice_text(), Some("Preview image copied."));
        assert!(rt.complete_copy(retry, Err(rune::CopyError::Failed("denied".into()))));
        draw(&mut rt);
        assert_eq!(copy_label(&rt), "Copy image");
        assert!(rt.state.notice_text().unwrap().contains("denied"));
    }

    #[test]
    fn a_late_clipboard_result_cannot_confirm_a_new_press_or_preview() {
        let mut rt = runtime(ready_app(None));
        draw(&mut rt);
        let first = request_copy(&mut rt);
        click(&mut rt, "copy-image");
        assert!(rt.complete_copy(first, Ok(())));
        draw(&mut rt);
        assert_eq!(copy_label(&rt), "Copy image");
        let next = request_copy(&mut rt);
        rt.update(|s, _| s.reset_preview_view());
        assert!(rt.complete_copy(next, Ok(())));
        draw(&mut rt);
        assert_eq!(copy_label(&rt), "Copy image");
        assert_ne!(rt.state.notice_text(), Some("Preview image copied."));
    }

    #[test]
    fn choosing_a_dimension_keeps_the_cut_and_camera_and_leaves_room_for_export() {
        let cut = LayerRange::new(4, 12);
        let mut app = ready_app(Some(cut));
        let mut counts = metadata(0);
        counts.block_count = 1_234_567_890;
        counts.triangle_count = 12_345_678_901;
        app.preview = Preview::Ready(counts);
        app.sidebar.set_open(true);
        let camera = app.camera_mut().unwrap();
        camera.orbit(31.0, -17.0);
        camera.set_orthographic(true);
        let mut rt = runtime(app);
        rt.set_viewport((680.0, 480.0), 1.0);
        draw(&mut rt);
        let projection = camera_projection(&rt.state);
        let (stats, _) = rt.presented("preview-metadata").unwrap();
        let (controls, _) = rt.presented("export-controls").unwrap();
        assert!(stats[0] + stats[2] <= controls[0]);
        click(&mut rt, "dimension-menu-trigger");
        click(&mut rt, "dimension-nether");
        assert!(!rt.state.dimension_menu.is_open());
        assert_eq!(rt.state.shader_world(), ShaderWorld::Nether);
        assert_eq!(rt.state.section(), Some(cut));
        assert!(projections_match(projection, camera_projection(&rt.state)));
        click(&mut rt, "copy-image");
        assert!(matches!(rt.state.capture, Some(Capture::Copy)));
    }

    #[test]
    fn schematic_demos_keep_independent_dimensions_across_tab_switches() {
        let mut app = App::new();
        let tx = &mut Tx::default();
        app.open_demos(tx);
        let first = app.active.unwrap();
        let second = app.tabs[1].id;
        app.select_dimension(ShaderWorld::End, tx);
        app.activate(second, tx);
        assert_eq!(app.shader_world(), ShaderWorld::Overworld);
        app.select_dimension(ShaderWorld::Nether, tx);
        app.activate(first, tx);
        assert_eq!(app.shader_world(), ShaderWorld::End);
        app.activate(second, tx);
        assert_eq!(app.shader_world(), ShaderWorld::Nether);
    }

    #[test]
    fn regions_keep_their_source_dimension_even_without_streaming() {
        let mut app = App::new();
        app.preferences.world.enabled = false;
        let mut rt = runtime(app);
        for (path, expected) in [
            ("/tmp/loose.MCA", ShaderWorld::Overworld),
            ("/tmp/save/DIM-1/region/r.0.0.mca", ShaderWorld::Nether),
        ] {
            rt.update(|app, tx| {
                let id = app.add_tab(file(path), None);
                app.activate(id, tx);
                app.select_dimension(ShaderWorld::End, tx);
                app.preview = Preview::Ready(metadata(0));
            });
            draw(&mut rt);
            assert_eq!(rt.state.shader_world(), expected);
            assert!(rt.find("dimension-menu-trigger").is_none());
        }
    }

    #[test]
    fn preview_time_moves_the_world_sun_without_orbiting() {
        let mut app = world_app(None);
        let path = std::env::temp_dir().join(format!("{}.json", uuid::Uuid::new_v4()));
        app.preferences_path = path.clone();
        app.preferences = Preferences::default();
        app.apply_preview_preferences();
        app.streamer = Some(world::Streamer::idle(app.load_id, &[(64.5, false)]));
        let shader_time = app.preferences.shader_time;
        let mut rt = runtime(app);
        rt.on_key = Some(App::key);
        rt.set_viewport((680.0, 480.0), 1.0);
        draw(&mut rt);

        let camera = camera_projection(&rt.state);
        let ([x, y, w, h], _) = rt.presented("preview-time").expect("world time slider");
        let (start, end, y) = (x + w * 0.25, x + w * 0.75, y + h * 0.5);
        rt.pointer_move(start, y);
        rt.pointer_down(start, y);
        rt.frame(0.0);
        assert!(rt.state.world_sun().unwrap() < 720.0);
        rt.pointer_move(end, y);
        rt.frame(0.0);
        let afternoon = rt.state.world_sun().unwrap();
        assert!(afternoon > 720.0);
        rt.state.preference_writer.flush();
        assert!(!path.exists(), "dragging is a live preview");
        rt.pointer_up(end, y);
        draw(&mut rt);
        rt.state.preference_writer.flush();
        let saved = Preferences::load(&path).unwrap();
        assert_eq!(saved.world.sun_minute as f32, afternoon);

        rt.update(|_, tx| tx.focus("preview-time", true));
        draw(&mut rt);
        press(&mut rt, Key::Right);
        rt.state.preference_writer.flush();
        let saved = Preferences::load(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(rt.state.world_sun(), Some(afternoon + 15.0));
        assert_eq!(saved.world.sun_minute as f32, afternoon + 15.0);
        assert_eq!(saved.shader_time, shader_time);
        assert!(projections_match(camera, camera_projection(&rt.state)));
    }

    #[test]
    fn preview_time_leaves_room_for_the_camera_and_hides_during_flight() {
        let mut app = world_app(None);
        app.preferences = Preferences::default();
        let mut rt = runtime(app);
        rt.on_key = Some(App::key);
        rt.set_viewport((680.0, 480.0), 1.0);
        draw(&mut rt);
        assert!(rt.find("preview-time").is_none());
        rt.update(|s, _| {
            s.streamer = Some(world::Streamer::idle(s.load_id, &[(64.5, false)]));
        });
        draw(&mut rt);
        let (stats, _) = rt.presented("preview-metadata").unwrap();
        let (time, _) = rt.presented("time-controls").unwrap();
        let (rail, _) = rt.presented("section-rail").unwrap();
        assert!(stats[1] + stats[3] <= time[1]);
        let x = time[0] + time[2] + 12.0;
        let y = time[1] + time[3] * 0.5;
        assert!(x < rail[0]);
        let camera = camera_projection(&rt.state);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_move(x + 24.0, y);
        rt.frame(0.0);
        rt.pointer_up(x + 24.0, y);
        draw(&mut rt);
        assert!(!projections_match(camera, camera_projection(&rt.state)));

        click(&mut rt, "spectator");
        assert!(rt.state.spectator && rt.find("preview-time").is_none());
        press(&mut rt, Key::Escape);
        assert!(rt.find("preview-time").is_some());
    }

    #[test]
    fn empty_pack_pickers_fit_the_narrow_viewer_and_escape_spares_a_loading_tab() {
        let mut app = ready_app(None);
        app.packs.clear();
        app.shader_packs = ShaderPackState::default();
        app.preview = Preview::Loading("Opening schematic", 0, 0);
        app.sidebar.set_open(true);
        app.sidebar.set_width(app.sidebar.max_width());
        let mut rt = runtime(app);
        rt.on_key = Some(App::key);
        rt.set_viewport((680.0, 480.0), 1.0);
        rt.set_system_reduced_motion(true);
        draw(&mut rt);
        let (footer, _) = rt.presented("preview-footer").unwrap();
        let (camera, _) = rt.presented("view-controls").unwrap();
        let (packs, _) = rt.presented("appearance-controls").unwrap();
        assert!(camera[0] + camera[2] <= packs[0]);
        assert!(packs[0] + packs[2] <= footer[0] + footer[2] + 1.0);

        for (toggle, picker) in [
            ("toggle-textures", "texture-picker"),
            ("toggle-shaders", "shader-picker"),
        ] {
            click(&mut rt, toggle);
            assert!(rt.state.page == Page::Viewer);
            let (menu, _) = rt.presented(&format!("{picker}-menu")).unwrap();
            assert!(menu[1] + menu[3] <= footer[1] + 4.0);
            assert!(rt.find(&format!("{picker}-empty")).is_some());
            assert!(rt.find(&format!("{picker}-import")).is_some());
            press(&mut rt, Key::Escape);
            assert!(rt.find(&format!("{picker}-menu")).is_none());
            assert_eq!(rt.state.active, Some(0));
        }

        click(&mut rt, "shader-picker-trigger");
        click(&mut rt, "shader-picker-manage");
        assert!(rt.state.page == Page::ShaderPacks);
        press(&mut rt, Key::Escape);
        assert!(rt.state.page == Page::Viewer);
        assert!(rt.find("shader-picker-menu").is_none());
        click(&mut rt, "texture-picker-trigger");
        click(&mut rt, "texture-picker-manage");
        assert!(rt.state.page == Page::TexturePacks);
    }

    #[test]
    fn texture_picker_edits_the_saved_stack_without_leaving_the_preview() {
        let mut app = ready_app(None);
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        app.pack_library = TexturePackLibrary::new(root.clone());
        let pack = app.pack_library.import("Sky", &test_pack()).unwrap();
        let option = format!("texture-picker-{}", pack.id);
        let archive = app.pack_library.layers().unwrap().remove(0).path;
        app.packs = vec![pack];
        app.started = true;
        app.setup(Arc::new(|| ()));
        let mut rt = runtime(app);
        rt.set_system_reduced_motion(true);
        draw(&mut rt);
        click(&mut rt, "toggle-textures");
        assert!(rt.state.textures_bypassed);
        assert!(rt.state.pack_library.state().unwrap().packs[0].enabled);
        let load = rt.state.load_id;
        click(&mut rt, "texture-picker-trigger");
        click(&mut rt, &option);
        assert!(rt.find("texture-picker-menu").is_none());
        assert!(rt.state.pack_busy.is_some());
        let settle = |rt: &mut Runtime<App>| {
            while rt.state.pack_busy.is_some() {
                let apply = rt
                    .state
                    .receive
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                rt.update(|s, tx| {
                    apply(s, tx);
                });
            }
            draw(rt);
        };
        settle(&mut rt);
        assert!(rt.state.page == Page::Viewer);
        assert!(!rt.state.pack_library.state().unwrap().packs[0].enabled);
        assert!(!rt.state.textures_bypassed);
        assert_eq!(rt.state.load_id, load);

        std::fs::remove_file(archive).unwrap();
        click(&mut rt, "toggle-textures");
        click(&mut rt, &option);
        settle(&mut rt);
        assert!(rt.state.notice_text().unwrap().contains("Sky"));
        assert!(!rt.state.pack_library.state().unwrap().packs[0].enabled);
        assert_eq!(rt.state.load_id, load);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn flight_dismisses_the_pack_picker_before_the_toolbar_returns() {
        let mut rt = runtime(ready_app(None));
        draw(&mut rt);
        click(&mut rt, "shader-picker-trigger");
        assert!(rt.find("shader-picker-built-in").is_some());
        rt.update(App::toggle_flying);
        draw(&mut rt);
        assert!(rt.find("shader-picker-trigger").is_none());
        rt.update(App::toggle_flying);
        draw(&mut rt);
        assert!(rt.find("shader-picker-trigger").is_some());
        assert!(rt.find("shader-picker-menu").is_none());
    }

    #[test]
    fn top_view_survives_a_zoom_key_or_button_during_the_turn() {
        for keyboard in [false, true] {
            let mut app = ready_app(None);
            app.preferences = Preferences::default();
            let mut rt = runtime(app);
            rt.on_key = Some(App::key);
            rt.set_system_reduced_motion(false);
            draw(&mut rt);
            let mut expected = rt.state.tabs[0].camera.clone();
            expected.preset(crate::render::camera::Preset::Top);
            expected.zoom(ZOOM_STEP);
            click(&mut rt, "camera-menu-trigger");
            click(&mut rt, "view-Top");
            rt.update(|s, tx| {
                let camera = &mut s.tabs[0].camera;
                camera.advance(tx.clock() + 0.1);
                assert!(camera.is_animating());
            });
            if keyboard {
                press(&mut rt, Key::Text("=".into()));
            } else {
                click(&mut rt, "zoom-in");
            }
            rt.state.tabs[0].camera.settle_motion();
            assert_eq!(
                rt.state.tabs[0].camera.frame_camera(false),
                expected.frame_camera(false)
            );
        }
    }

    #[test]
    fn camera_angles_and_projection_change_independently_in_the_viewer() {
        let mut rt = runtime(ready_app(Some(LayerRange::new(4, 12))));
        rt.set_system_reduced_motion(true);
        rt.set_viewport((680.0, 480.0), 1.0);
        draw(&mut rt);
        let original = camera_projection(&rt.state);
        click(&mut rt, "camera-menu-trigger");
        click(&mut rt, "view-Front");
        let front = camera_projection(&rt.state);
        assert!(!projections_match(original, front));
        assert!(!rt.state.tabs[0].camera.is_orthographic());

        click(&mut rt, "camera-menu-trigger");
        click(&mut rt, "view-orthographic");
        assert!(rt.state.tabs[0].camera.is_orthographic());
        click(&mut rt, "camera-menu-trigger");
        click(&mut rt, "view-Top");
        assert!(rt.state.tabs[0].camera.is_orthographic());
        click(&mut rt, "camera-menu-trigger");
        click(&mut rt, "view-perspective");
        assert!(!rt.state.tabs[0].camera.is_orthographic());
        click(&mut rt, "camera-menu-trigger");
        click(&mut rt, "view-Front");
        assert!(projections_match(front, camera_projection(&rt.state)));
        assert_eq!(rt.state.section(), Some(LayerRange::new(4, 12)));
    }

    #[test]
    fn the_view_menu_stays_open_while_liquids_are_hidden() {
        let mut rt = runtime(ready_app(None));
        draw(&mut rt);
        click(&mut rt, "view-options-trigger");
        click(&mut rt, "hide-water");
        click(&mut rt, "hide-lava");
        assert!(rt.state.view_menu.is_open());
        assert_eq!(
            rt.state.hidden_liquids(),
            HiddenLiquids {
                water: true,
                lava: true
            }
        );
        click(&mut rt, "hide-water");
        assert!(!rt.state.hidden_liquids().water);

        rt.update(App::toggle_flying);
        draw(&mut rt);
        assert!(rt.find("view-options-trigger").is_none());
        assert!(!rt.state.view_menu.is_open());
    }

    #[test]
    fn the_view_menu_switches_between_a_save_and_its_region_in_the_same_tab() {
        use rune::a11y::Toggled;

        let path = std::env::temp_dir().join(format!("{}.json", uuid::Uuid::new_v4()));
        let mut app = ready_app(None);
        app.preferences_path = path.clone();
        app.preferences = Preferences::default();
        app.world_enabled = app.preferences.world.enabled;
        let mut rt = runtime(app);
        draw(&mut rt);
        click(&mut rt, "view-options-trigger");
        assert!(rt.find("hide-water").is_some());
        assert!(rt.find("save-previews").is_none());

        rt.update(App::open_world_demo);
        draw(&mut rt);
        let id = rt.state.active;
        let region = rt.state.active_tab().unwrap().source.clone();
        for (checked, enabled) in [(Toggled::True, false), (Toggled::False, true)] {
            click(&mut rt, "view-options-trigger");
            let tree = rt.accessibility_tree();
            let (_, option) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.author_id() == Some("save-previews"))
                .unwrap();
            assert_eq!(option.toggled(), Some(checked));
            click(&mut rt, "save-previews");
            assert!(!rt.state.view_menu.is_open());
            assert_eq!(rt.state.active, id);
            let tab = rt.state.active_tab().unwrap();
            assert_eq!(tab.source, region);
            assert_eq!(tab.world.is_some(), enabled);
            rt.state.preference_writer.flush();
            assert_eq!(Preferences::load(&path).unwrap().world.enabled, enabled);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_view_menu_turns_the_cut_highlight_off_for_good_in_worlds_only() {
        let mut rt = runtime(ready_app(None));
        draw(&mut rt);
        click(&mut rt, "view-options-trigger");
        assert!(rt.find("highlight-cut").is_none());

        let path = std::env::temp_dir().join(format!("{}.json", uuid::Uuid::new_v4()));
        let mut app = world_app(None);
        app.preferences_path = path.clone();
        app.preferences.world.highlight_cut = true;
        let mut rt = runtime(app);
        draw(&mut rt);
        click(&mut rt, "view-options-trigger");
        click(&mut rt, "highlight-cut");
        rt.state.preference_writer.flush();
        let saved = Preferences::load(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(!saved.world.highlight_cut);
    }
}
