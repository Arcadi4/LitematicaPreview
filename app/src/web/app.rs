//! Browser host for Rune's viewer. DOM callbacks post updates to Rune; only the
//! UI thread owns the camera, GPU resources and incoming mesh stream.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use litematica_preview_core::{MeshBatch, PreviewInfo};
use litematica_shaderpack::source::World;
use litematica_viewer::{Bounds, Details, LayerRange};
use rune::{AppHandle, Key, KeyEvent, Tx, Waker, wgpu};
use rune_kit::MenuState;
use web_sys::{Blob, File};

use crate::compositor::ViewerCompositor;
use crate::i18n::{self, Language};
use crate::modrinth::{Loader as PackLoader, Project};
use crate::preferences::{Action, Preferences, Theme};
use crate::resources::Demo;
use crate::ui::information::Information;
use crate::ui::layer_rail::RailInput;
use crate::ui::materials::Materials;
use crate::ui::section::{Mode, Rail};
use crate::ui::viewport::flight::FlightKey;
use crate::ui::viewport::{self, Viewport};
use crate::web::recommendations::Recommendations;
use crate::web::shaders::{Compiled, ShaderCompiler};
use crate::web::view;
use crate::web::worker::{Event, Failure, Loader};
use crate::web::{io, wire};
use litematica_render::camera::Camera;
use litematica_render::context::LiveScene;

pub(crate) mod export;
pub(crate) mod navigation;
pub(crate) mod pack_controls;
pub(crate) mod recommended;

pub(crate) use navigation::open_collection;

const PREFERENCES: &str = "litematica-preview.preferences";
const FRAME: Duration = Duration::from_millis(16);
const NOTICE_SECONDS: f64 = 5.0;

thread_local! {
    static HANDLE: OnceCell<AppHandle<App>> = const { OnceCell::new() };
}

pub fn run() -> Result<(), String> {
    rune::text::add_static_font(include_bytes!("../../fonts/NotoSansSC.ttf"));
    let spec = rune::AppSpec {
        setup: Some(App::setup),
        poll: Some(App::poll),
        on_key: Some(App::key),
        ..rune::AppSpec::new("Litematica Preview", (1120.0, 740.0), App::new, view::view)
    };
    let power = if document_root().is_some_and(|root| root.has_attribute("data-low-power")) {
        wgpu::PowerPreference::LowPower
    } else {
        wgpu::PowerPreference::HighPerformance
    };
    let app = rune::App::new(spec)
        .cpu_first(rune::CpuFirst::Off)
        .modifier_keys()
        .srgb_blend(false)
        .on_focus(|s, focused, tx| {
            if !focused {
                s.release_flight(tx);
            }
        })
        .gpu_power_preference(power)
        .gpu_limits(crate::compositor::shader_limits)
        .compositor(ViewerCompositor::default());
    HANDLE
        .with(|slot| slot.set(app.handle()))
        .map_err(|_| t!("web.already_running"))?;
    io::install()?;
    app.try_run()
}

pub(crate) fn update(f: impl FnOnce(&mut App) + Send + 'static) {
    HANDLE.with(|slot| {
        slot.get().expect("viewer installed").update(move |s, tx| {
            f(s);
            tx.animated();
        })
    });
}

pub(crate) fn open_file(name: String, bytes: Blob) {
    let take = io::stash_file(bytes);
    update(move |s| {
        if let Some(bytes) = take() {
            s.dismiss();
            s.cancel_project(PackLoader::Minecraft);
            s.apply_pack(LocalFile::new(name, bytes));
        }
    });
}

pub(crate) fn open_shader(file: File) {
    let take = io::stash_shader(file);
    update(move |s| {
        if let Some(file) = take() {
            s.select_shader(file);
        }
    });
}

pub(crate) fn error(message: String) {
    update(move |s| s.show_error(message, false));
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn document_root() -> Option<web_sys::Element> {
    web_sys::window()?.document()?.document_element()
}

fn apply_language(language: Language) {
    language.apply();
    if let Some(root) = document_root() {
        let locale = if i18n::is_chinese() { "zh-Hans" } else { "en" };
        let _ = root.set_attribute("lang", locale);
    }
}

fn apply_theme(theme: Theme) {
    if let Some(root) = document_root() {
        let value = match theme {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        };
        let _ = root.set_attribute("data-theme", value);
    }
}

/// Shared with the compositor so Rune can release the old device even between polls.
pub(crate) type GpuSlot = Rc<RefCell<Option<GpuResources>>>;

pub(crate) struct GpuResources {
    factory: LiveScene,
    displayed: Option<LiveScene>,
    building: Option<LiveScene>,
    validating: Option<Validation>,
    poll_pack: bool,
    size: Option<(u32, u32)>,
}

impl GpuResources {
    fn prepare(&mut self, min: [f32; 3], max: [f32; 3]) {
        let mut scene = self.factory.fork();
        scene.prepare(min, max);
        self.building = Some(scene);
    }

    fn receiving(&mut self, loading: bool) -> &mut LiveScene {
        if loading {
            &mut self.building
        } else {
            &mut self.displayed
        }
        .as_mut()
        .expect("scene prepared")
    }
}

struct LocalFile {
    name: String,
    bytes: Blob,
    // Only the built-in examples have translated filenames.
    demo: Option<Demo>,
    source: Option<navigation::Selection>,
    world: Option<crate::web::worker::WorldRequest>,
}

impl LocalFile {
    fn new(name: String, bytes: Blob) -> Self {
        Self {
            name,
            bytes,
            demo: None,
            source: None,
            world: None,
        }
    }
}

impl Demo {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::MedievalCottage => t!("web.examples.medieval_cottage"),
            Self::Cmis | Self::IrisSundae | Self::Yams => self.info().name,
        }
    }

    fn filename(self) -> String {
        format!("{}.litematic", self.label())
    }
}

#[derive(PartialEq)]
enum Presentation {
    Incomplete,
    Interrupted,
    FirstFrame { textured: bool },
    Colors,
    Textures,
}

struct Completion {
    info: PreviewInfo,
    details: Option<Box<Details>>,
    geometry_bytes: u64,
    bounds: Bounds,
    textured: bool,
}

enum Validation {
    Uploads(Completion),
    Frame(Completion),
}

enum Change<T> {
    Apply(T),
    Clear,
}

impl<T> Change<T> {
    fn candidate<'a>(change: Option<&'a Self>, active: Option<&'a T>) -> Option<&'a T> {
        match change {
            Some(Self::Apply(selection)) => Some(selection),
            Some(Self::Clear) => None,
            None => active,
        }
    }

    fn selection(self) -> Option<T> {
        match self {
            Self::Apply(selection) => Some(selection),
            Self::Clear => None,
        }
    }
}

// While a replacement streams, the committed file and GPU scene stay in
// active and displayed. Only the interactive view needs to move aside.
struct PreviousView {
    camera: Camera,
    info: Option<PreviewInfo>,
    bounds: Option<Bounds>,
    materials: Materials,
    details: Option<Box<Details>>,
    information: Information,
}

pub(crate) enum Notice {
    Copied {
        message: rune_i18n::Key,
        since: Option<f64>,
    },
    Error {
        message: String,
        retry: bool,
    },
}

pub(crate) enum Modal {
    Settings {
        confirm_reset: bool,
    },
    Shader,
    Recommended {
        loader: PackLoader,
        delete: Option<&'static Project>,
    },
    Share(web_sys::ShareData),
}

/// What the work that [`App::poll`] finishes puts on screen. Progress stays out of it, because
/// a commit that differs from the last one animates.
#[derive(PartialEq)]
struct Showing {
    preview: bool,
    opening: bool,
    loading: bool,
    capturing: bool,
    download: bool,
    download_error: bool,
    notice: bool,
    shader_pending: bool,
    shader_download: bool,
    shader_size_warning: bool,
    reduced_shader_size: bool,
    projects: [(bool, bool); 2],
    materials_loading: bool,
}

pub(crate) struct App {
    pub(crate) preferences: Preferences,
    pub(crate) reduced_motion: Cell<bool>,
    pub(crate) presented: bool,
    pub(crate) demo_menu: MenuState,
    pub(crate) language_menu: MenuState,
    pub(crate) theme_menu: MenuState,
    pub(crate) collection_menu: MenuState,
    pub(crate) dimension_menu: MenuState,
    pub(crate) time_start: Option<u32>,
    pub(crate) export_menu: MenuState,
    pub(crate) modal: Option<Modal>,
    pub(crate) packs: pack_controls::State,
    pub(crate) shader_editor: crate::ui::viewer_ui::shader::Editor,
    pub(crate) navigation: navigation::Navigation,
    pub(crate) camera_menu: MenuState,
    pub(crate) view_menu: MenuState,
    pub(crate) texture_menu: MenuState,
    pub(crate) shader_menu: MenuState,
    pub(crate) recommendations: Recommendations,
    pub(crate) shaders: ShaderCompiler,
    pub(crate) dropping: bool,
    pub(crate) info: Option<PreviewInfo>,
    details: Option<Box<Details>>,
    pub(crate) information: Information,
    pub(crate) materials: Materials,
    pub(crate) camera: Camera,
    pub(crate) rail_input: RailInput,
    pub(crate) spectator: bool,
    pub(crate) movement: HashSet<(Action, FlightKey)>,
    pub(crate) last_poll: Option<f64>,
    shown: Option<Showing>,
    pub(crate) loading: bool,
    defer_uploads: bool,
    pub(crate) download: Option<(u64, Option<u64>)>,
    pub(crate) download_error: Option<String>,
    pub(crate) notice: Option<Notice>,
    pub(crate) shader_size_warning: Option<String>,
    resolution_dismissed: bool,
    pub(crate) capturing: bool,
    pub(crate) capture_id: u64,
    pub(crate) gpu: GpuSlot,
    loader: Loader,
    wake: Option<Waker>,
    active_shader: Option<Box<Compiled>>,
    queued_shader: Option<Box<Compiled>>,
    staged_shader: Option<Box<Compiled>>,
    restoring_shader: bool,
    replayed_shader: bool,
    active: Option<LocalFile>,
    pending: Option<LocalFile>,
    previous_view: Option<PreviousView>,
    retry_file: Option<LocalFile>,
    overlay: Option<LocalFile>,
    pending_overlay: Option<Change<LocalFile>>,
    presentation: Presentation,
    bounds: Option<Bounds>,
    drag_previous: [f32; 2],
    pub(crate) drag_height: f64,
    pub(crate) grid: bool,
}

impl App {
    fn new() -> Self {
        let preferences: Preferences = storage()
            .and_then(|store| store.get_item(PREFERENCES).ok().flatten())
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        apply_language(preferences.language);
        apply_theme(preferences.theme);
        Self {
            preferences,
            reduced_motion: Cell::new(false),
            presented: false,
            demo_menu: MenuState::new(),
            language_menu: MenuState::new(),
            theme_menu: MenuState::new(),
            collection_menu: MenuState::new(),
            dimension_menu: MenuState::new(),
            time_start: None,
            export_menu: MenuState::new(),
            modal: None,
            packs: Default::default(),
            shader_editor: Default::default(),
            navigation: Default::default(),
            camera_menu: MenuState::new(),
            view_menu: MenuState::new(),
            texture_menu: MenuState::new(),
            shader_menu: MenuState::new(),
            recommendations: Recommendations::default(),
            shaders: ShaderCompiler::default(),
            dropping: false,
            info: None,
            details: None,
            information: Information::default(),
            materials: Materials::default(),
            camera: Camera::new(),
            rail_input: RailInput::new(),
            spectator: false,
            movement: HashSet::new(),
            last_poll: None,
            shown: None,
            loading: false,
            defer_uploads: false,
            download: None,
            download_error: None,
            notice: None,
            shader_size_warning: None,
            resolution_dismissed: false,
            capturing: false,
            capture_id: 0,
            gpu: GpuSlot::default(),
            loader: Loader::new(),
            wake: None,
            active_shader: None,
            queued_shader: None,
            staged_shader: None,
            restoring_shader: false,
            replayed_shader: false,
            active: None,
            pending: None,
            previous_view: None,
            retry_file: None,
            overlay: None,
            pending_overlay: None,
            presentation: Presentation::Incomplete,
            bounds: None,
            drag_previous: [0.0; 2],
            drag_height: 0.0,
            grid: false,
        }
    }

    fn setup(&mut self, wake: Waker) {
        self.wake = Some(wake.clone());
        self.shaders.set_waker(wake.clone());
        self.loader.set_waker(wake);
        self.retry_download();
    }

    pub(crate) fn save_preferences(&self) {
        // Privacy settings may disable persistence. Changes still apply for this session.
        if let Some(store) = storage()
            && let Ok(json) = serde_json::to_string(&self.preferences)
        {
            let _ = store.set_item(PREFERENCES, &json);
        }
    }

    pub(crate) fn set_theme(&mut self, theme: Theme) {
        self.preferences.set_theme(theme);
        apply_theme(theme);
        self.save_preferences();
    }

    pub(crate) fn set_language(&mut self, language: Language) {
        self.preferences.language = language;
        apply_language(language);
        for file in [&mut self.active, &mut self.pending, &mut self.retry_file]
            .into_iter()
            .flatten()
        {
            if let Some(demo) = file.demo {
                file.name = demo.filename();
            }
        }
        self.save_preferences();
    }

    pub(crate) fn set_gpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        // Device limits affect compilation. Retain only the latest ZIP and requested settings.
        let pending = self.shaders.cancel();
        // Rune releases the GPU slot before restoring the device, even during validation.
        let exposed = pending.is_none()
            && self.queued_shader.is_none()
            && (self.staged_shader.is_some()
                || self.active_shader.is_some()
                    && self.previous_view.is_none()
                    && !self.camera.is_orthographic()
                    && self.shader_size_warning.is_none());
        let active = self.active_shader.take();
        let candidate = self.queued_shader.take().or(self.staged_shader.take());
        let replay = if pending.is_some() {
            pending
        } else {
            let selection = if candidate.is_some() {
                candidate
            } else if self.pending.is_some() && !self.restoring_shader {
                None
            } else {
                self.restoring_shader = active.is_some();
                active
            };
            selection.map(|shader| (shader.file, shader.values))
        };
        let replay = if exposed && self.replayed_shader {
            self.restoring_shader = false;
            self.show_error(t!("web.shaders.device_lost").into(), false);
            None
        } else {
            self.replayed_shader |= exposed;
            replay
        };
        self.shader_size_warning = None;
        self.shaders
            .set_workgroup_limit(device.limits().max_compute_workgroup_storage_size);
        self.gpu.replace(Some(GpuResources {
            factory: LiveScene::new(device, queue),
            displayed: None,
            building: None,
            validating: None,
            poll_pack: false,
            size: None,
        }));
        if self.active.is_some() {
            self.presentation = Presentation::Interrupted;
        }
        if let Some((file, values)) = replay
            && let Err(message) = self.shaders.start(file, values, self.dimension())
        {
            self.restoring_shader = false;
            self.shader_failed(message);
        }
        // Commit a usable unshaded scene before attempting the device-specific candidate.
        self.rebuild();
    }

    pub(crate) fn name(&self) -> Option<&str> {
        let file = if self.previous_view.is_some() {
            &self.pending
        } else {
            &self.active
        };
        file.as_ref().map(|file| file.name.as_str())
    }

    pub(crate) fn details(&self) -> Option<&Details> {
        self.details.as_deref()
    }

    pub(crate) fn open_demo(&mut self, demo: Demo) {
        io::cancel_open();
        match io::blob(demo.info().bytes) {
            Ok(bytes) => {
                self.navigation = Default::default();
                self.collection_menu.close();
                self.dismiss();
                self.open_model(LocalFile {
                    demo: Some(demo),
                    ..LocalFile::new(demo.filename(), bytes)
                });
            }
            Err(error) => self.show_error(error, false),
        }
    }

    fn apply_pack(&mut self, file: LocalFile) {
        self.forget_paused_texture();
        self.pending_overlay = Some(Change::Apply(file));
        if self.loader.has_textures() {
            self.rebuild();
        } else {
            self.retry_download();
        }
        self.defer_uploads = self.loading;
    }

    fn open_model(&mut self, file: LocalFile) {
        self.close_modal();
        self.cancel_project(PackLoader::Iris);
        if self.restoring_shader {
            // A second open can interrupt the remesh or a device-specific recompile.
            io::cancel_shader();
        } else {
            self.reset_shader_request();
            self.restoring_shader = self.active_shader.is_some();
        }
        self.pending = Some(file);
        self.rebuild();
        self.defer_uploads = self.loading;
    }

    pub(crate) fn home(&mut self) {
        io::cancel_open();
        io::cancel_pack();
        self.close_modal();
        self.collection_menu.close();
        self.navigation = Default::default();
        self.reset_capture();
        self.keep_shader_selection();
        self.cancel_project(PackLoader::Minecraft);
        self.cancel_project(PackLoader::Iris);
        self.reset_shader_request();
        self.shaders.shutdown();
        if self.active.is_some() {
            self.pending_overlay = None;
        }
        self.active_shader = None;
        self.replayed_shader = false;
        self.loader.cancel();
        self.stop_flying();
        self.reset_camera();
        self.close_view_menus();
        self.info = None;
        self.details = None;
        self.information = Information::default();
        self.materials = Materials::default();
        self.active = None;
        self.pending = None;
        self.previous_view = None;
        self.presentation = Presentation::Incomplete;
        self.loading = false;
        self.dismiss();
        if let Some(gpu) = self.gpu.borrow_mut().as_mut() {
            gpu.displayed = None;
            gpu.building = None;
            gpu.validating = None;
            gpu.poll_pack = false;
            gpu.factory.release_targets();
        }
        if let Some(root) = document_root() {
            let _ = root.remove_attribute("data-scene");
        }
    }

    pub(crate) fn materials_available(&self) -> bool {
        self.bounds.is_some() && !self.spectator && !self.is_world()
    }

    pub(crate) fn request_materials(&mut self) {
        let Some(file) = &self.active else { return };
        if file.world.is_some() || self.loading || !self.materials.begin(self.loader.has_textures())
        {
            return;
        }
        if let Err(error) = self.loader.materials(&file.bytes) {
            self.materials.finish(Err(error));
        }
    }

    pub(crate) fn open_recommendations(&mut self, loader: PackLoader) {
        self.close_view_menus();
        self.modal = Some(Modal::Recommended {
            loader,
            delete: None,
        });
        self.recommendations
            .open(loader, self.wake.as_ref().expect("viewer installed"));
    }

    pub(crate) fn close_modal(&mut self) {
        match self.modal.take() {
            Some(Modal::Recommended { .. }) => self.recommendations.close(),
            Some(Modal::Shader) => self.shader_editor = Default::default(),
            _ => {}
        }
    }

    pub(crate) fn choose_project(&mut self, loader: PackLoader, project: &'static Project) {
        if loader == PackLoader::Iris && !self.can_start_shader() {
            return;
        }
        self.close_modal();
        self.dismiss();
        match loader {
            PackLoader::Minecraft => io::cancel_pack(),
            PackLoader::Iris => self.cancel_shader(),
        }
        if let Some(pack) = self.recommendations.saved(project) {
            let file = pack.file.clone();
            self.cancel_project(loader);
            self.apply_project(loader, file);
            return;
        }
        self.recommendations.start(
            loader,
            project,
            self.wake.as_ref().expect("viewer installed"),
        );
    }

    fn apply_project(&mut self, loader: PackLoader, file: File) {
        match loader {
            PackLoader::Minecraft => self.apply_pack(LocalFile::new(file.name(), file.into())),
            PackLoader::Iris => self.select_shader(file),
        }
    }

    pub(crate) fn cancel_project(&mut self, loader: PackLoader) {
        self.recommendations.cancel(loader);
    }

    pub(crate) fn retry_project(&mut self, loader: PackLoader) {
        if let Some((project, _)) = self.recommendations.error(loader) {
            self.choose_project(loader, project);
        }
    }

    pub(crate) fn dismiss_project_error(&mut self, loader: PackLoader) {
        if self.recommendations.error(loader).is_some() {
            self.cancel_project(loader);
        }
    }

    pub(crate) fn active_shader(&self) -> Option<&Compiled> {
        self.active_shader.as_deref()
    }

    pub(crate) fn dismiss_shader_warning(&mut self) {
        if let Some(shader) = &mut self.active_shader {
            shader.warning_dismissed = true;
        }
    }

    pub(crate) fn reduced_shader_size(&self) -> Option<(u32, u32)> {
        if self.resolution_dismissed
            || self.camera.is_orthographic()
            || self.previous_view.is_some()
        {
            return None;
        }
        let slot = self.gpu.borrow();
        let gpu = slot.as_ref()?;
        if gpu.validating.is_some() {
            return None;
        }
        // The chosen size is synchronous even while WebGPU revalidates a resize or layer cut.
        gpu.displayed.as_ref()?.pack_reduced_size()
    }

    pub(crate) fn dismiss_resolution_warning(&mut self) {
        self.resolution_dismissed = true;
    }

    pub(crate) fn can_start_shader(&self) -> bool {
        self.pending.is_none()
            && self.presentation != Presentation::Interrupted
            && self.gpu.borrow().is_some()
    }

    pub(crate) fn shader_pending(&self) -> bool {
        self.packs.edit.is_some()
            || self.shaders.busy()
            || self.queued_shader.is_some()
            || self.staged_shader.is_some()
            || self.pending.is_some() && self.restoring_shader
    }

    pub(crate) fn pack_lights_view(&self) -> bool {
        self.active_shader.is_some()
            && !self.camera.is_orthographic()
            && self.previous_view.is_none()
            && self.gpu.borrow().as_ref().is_some_and(|gpu| {
                gpu.validating.is_none()
                    && gpu
                        .displayed
                        .as_ref()
                        .is_some_and(LiveScene::pack_validated)
            })
    }

    fn reset_shader_request(&mut self) {
        io::cancel_shader();
        self.packs.edit = None;
        let _ = self.shaders.cancel();
        self.restoring_shader = false;
        self.queued_shader = None;
        self.staged_shader = None;
    }

    pub(crate) fn cancel_shader(&mut self) {
        self.cancel_project(PackLoader::Iris);
        self.stop_shader_change();
    }

    fn stop_shader_change(&mut self) {
        let pending = self.shader_pending();
        let building = self.staged_shader.is_some();
        self.reset_shader_request();
        if building {
            self.loader.cancel();
            self.discard_build();
            self.loading = false;
        }
        if pending {
            self.release_unused_shader();
            self.upgrade();
            self.request_materials();
        }
    }

    fn release_unused_shader(&mut self) {
        if self.active_shader.is_none()
            && self.queued_shader.is_none()
            && self.staged_shader.is_none()
            && let Some(gpu) = self.gpu.borrow_mut().as_mut()
        {
            if let Some(scene) = &mut gpu.displayed {
                scene.set_shader_pack(None, World::Overworld, 720.0);
            }
            gpu.poll_pack = false;
            self.shader_size_warning = None;
        }
    }

    fn begin_shader_change(&mut self) {
        // Independent model and texture transactions must finish before a cancellable remesh.
        if self.loading
            || self.active.is_none()
            || matches!(
                self.presentation,
                Presentation::Interrupted | Presentation::FirstFrame { .. }
            )
            || self.queued_shader.is_none()
            || !self.loader.has_textures()
        {
            return;
        }
        // Both downloads can finish before vanilla textures arrive. Validate the
        // overlay separately so a failure of either selection only rolls it back.
        if self.pending_overlay.is_some() {
            self.rebuild();
            return;
        }
        self.staged_shader = self.queued_shader.take();
        self.build();
    }

    fn build_shader(&self) -> Option<&Compiled> {
        if self.pending.is_some() {
            return None;
        }
        self.staged_shader
            .as_deref()
            .or(self.active_shader.as_deref())
    }

    pub(crate) fn dismiss_download_error(&mut self) {
        self.download_error = None;
    }

    pub(crate) fn retry_download(&mut self) {
        self.download_error = self.loader.download_pack().err();
    }

    pub(crate) fn applying_textures(&self) -> bool {
        self.loading
            && self.pending.is_none()
            && matches!(
                self.presentation,
                Presentation::FirstFrame { .. } | Presentation::Colors | Presentation::Textures
            )
    }

    pub(crate) fn retry(&mut self) {
        let file = self.retry_file.take();
        self.dismiss();
        if let Some(file) = file {
            self.open_model(file);
        } else {
            self.rebuild();
        }
    }

    fn upgrade(&mut self) {
        self.begin_shader_change();
        if self.presentation == Presentation::Colors
            && !self.loading
            && self.queued_shader.is_none()
            && self.staged_shader.is_none()
            && self.loader.has_textures()
        {
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        if let Some(change) = self.staged_shader.take() {
            self.queued_shader = Some(change);
        }
        self.build();
    }

    fn build(&mut self) {
        self.discard_build();
        let file = self.pending.as_ref().or(self.active.as_ref());
        let Some(file) = file else { return };
        self.materials.interrupt();
        self.loading = true;
        let Some(max_side) = self
            .gpu
            .borrow()
            .as_ref()
            .map(|gpu| gpu.factory.max_texture_side())
        else {
            self.loader.cancel();
            return;
        };
        let overlay = Change::candidate(self.pending_overlay.as_ref(), self.overlay.as_ref());
        let shader = self.build_shader().map(|shader| Arc::clone(&shader.pack));
        let overlay = overlay.map(|pack| &pack.bytes);
        let result = if let Some(world) = &file.world {
            self.loader
                .build_world(world, overlay, max_side, shader.as_deref())
        } else {
            self.loader.build(
                &file.bytes,
                self.pending.is_some(),
                overlay,
                max_side,
                shader.as_deref(),
            )
        };
        if let Err(error) = result {
            self.fail(Failure::Worker, error);
        }
    }

    fn discard_build(&mut self) {
        if let Some(gpu) = self.gpu.borrow_mut().as_mut() {
            gpu.building = None;
            gpu.validating = None;
        }
        if let Some(view) = self.previous_view.take() {
            self.close_view_menus();
            self.stop_flying();
            self.rail_input.reset();
            self.camera = view.camera;
            self.camera.set_grid(self.grid);
            self.info = view.info;
            self.bounds = view.bounds;
            self.materials = view.materials;
            self.details = view.details;
            self.information = view.information;
        }
    }

    pub(crate) fn has_notice(&self) -> bool {
        self.notice.is_some() || self.shader_size_warning.is_some()
    }

    pub(crate) fn dismiss(&mut self) {
        self.notice = None;
        self.shader_size_warning = None;
        self.retry_file = None;
    }

    pub(crate) fn show_error(&mut self, message: String, retry: bool) {
        self.notice = Some(Notice::Error { message, retry });
    }

    pub(crate) fn copy_result(&mut self, message: rune_i18n::Key, error: Option<String>) {
        self.dismiss();
        if let Some(message) = error {
            self.show_error(message, false);
        } else {
            self.notice = Some(Notice::Copied {
                message,
                since: None,
            });
        }
    }

    fn fail(&mut self, kind: Failure, message: String) {
        self.loader.cancel();
        self.discard_build();
        self.loading = false;
        let recover = match kind {
            Failure::Vanilla => {
                self.materials.interrupt();
                self.download_error = Some(message);
                true
            }
            // A shaded remesh can overflow an atlas that fits the same overlay unshaded.
            Failure::Overlay if self.pending_overlay.is_some() || self.staged_shader.is_none() => {
                if self.pending_overlay.take().is_none() {
                    self.pending_overlay = Some(Change::Clear);
                }
                self.show_error(message, false);
                true
            }
            Failure::Model | Failure::Worker | Failure::Overlay => {
                let replacing = self.pending.is_some();
                if !replacing && self.staged_shader.is_some() {
                    self.remember_shader_failure(&message);
                }
                let shader_change = !replacing && self.staged_shader.take().is_some();
                let overlay_change =
                    !replacing && !shader_change && self.pending_overlay.take().is_some();
                let retry = kind == Failure::Worker && !shader_change && !overlay_change;
                if replacing {
                    io::cancel_shader();
                    let failed = self.pending.take();
                    if retry {
                        self.retry_file = failed;
                    }
                }
                if shader_change || replacing && self.active_shader.is_some() {
                    self.restoring_shader = false;
                }
                self.show_error(message, retry);
                replacing && self.active.is_some() || shader_change || overlay_change
            }
        };
        if recover {
            if self.pending.is_some()
                || self.presentation == Presentation::Interrupted
                || self.pending_overlay.is_some() && self.loader.has_textures()
            {
                self.rebuild();
            } else {
                if let Some(shader) = self.staged_shader.take() {
                    self.queued_shader = Some(shader);
                }
                self.upgrade();
            }
        } else if self.presentation == Presentation::Interrupted {
            self.reset_shader_request();
        }
        self.release_unused_shader();
        self.request_materials();
    }

    fn set_download(&mut self, progress: Option<(u64, Option<u64>)>) {
        if self.download == progress {
            return;
        }
        self.download = progress;
        if let Some(root) = document_root() {
            if let Some((received, _)) = progress {
                let _ = root.set_attribute("data-pack-bytes", &received.to_string());
            } else {
                let _ = root.remove_attribute("data-pack-bytes");
            }
        }
    }

    /// Files are being found or read, before any of them loads.
    pub(crate) fn opening(&self) -> bool {
        io::discovering() || self.navigation.reading()
    }

    fn showing(&self) -> Showing {
        let shader_pending = self.shader_pending();
        Showing {
            preview: self.info.is_some(),
            opening: self.opening(),
            loading: self.loading,
            capturing: self.capturing,
            download: self.download.is_some(),
            download_error: self.download_error.is_some(),
            notice: self.notice.is_some(),
            shader_pending,
            shader_download: shader_pending && self.shaders.progress().is_some(),
            shader_size_warning: self.notice.is_none() && self.shader_size_warning.is_some(),
            reduced_shader_size: self.active_shader.is_some()
                && !shader_pending
                && !self.loading
                && !self.capturing
                && !self.has_notice()
                && !self.spectator
                && !self.shader_menu.is_open()
                && self.reduced_shader_size().is_some(),
            projects: [PackLoader::Minecraft, PackLoader::Iris].map(|loader| {
                (
                    self.recommendations.download(loader).is_some(),
                    self.recommendations.error(loader).is_some(),
                )
            }),
            materials_loading: self.materials.open && self.materials.loading(),
        }
    }

    fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let changed = self.poll_work(now, tx);
        if changed {
            let showing = Some(self.showing());
            if self.shown != showing {
                self.shown = showing;
                tx.animated();
            }
        }
        changed
    }

    fn poll_work(&mut self, now: f64, tx: &mut Tx) -> bool {
        let dt = self
            .last_poll
            .replace(now)
            .map_or(0.0, |last| (now - last).clamp(0.0, 0.1));
        let mut changed = self.poll_flight(dt, tx);
        if let Some(Notice::Copied { since, .. }) = &mut self.notice {
            let left = *since.get_or_insert(now) + NOTICE_SECONDS - now;
            if left > 0.0 {
                tx.wake_after(Duration::from_secs_f64(left));
            } else {
                self.dismiss();
                changed = true;
            }
        }
        changed |= self.camera.advance(now);
        changed |= self.poll_navigation();
        if self.recommendations.poll_library() | self.recommendations.poll_icons() {
            if matches!(self.modal, Some(Modal::Recommended { .. })) {
                tx.animated();
            }
            changed = true;
        }
        if self.camera.is_animating() {
            crate::ui::motion::next_frame(tx);
        }
        if self.gpu.borrow().is_none() {
            return changed;
        }
        if let Some(file) = self
            .recommendations
            .poll_download(PackLoader::Minecraft, &mut changed)
        {
            self.apply_project(PackLoader::Minecraft, file);
        }
        // During device recovery, restore the previous shader before replacing it.
        if self.recommendations.download(PackLoader::Iris).is_some()
            && self.can_start_shader()
            && !self.shader_pending()
            && !io::shader_pick_pending()
            && let Some(file) = self
                .recommendations
                .poll_download(PackLoader::Iris, &mut changed)
        {
            self.apply_project(PackLoader::Iris, file);
        }
        changed |= self.poll_shader_edit(now, tx);
        // Give the loading indicator and camera one turn before draining worker replies.
        if std::mem::take(&mut self.defer_uploads) {
            tx.wake_after(Duration::ZERO);
            return true;
        }
        if self.shaders.busy() {
            if let Some(result) = self.shaders.poll() {
                match result {
                    Ok(shader) => self.queued_shader = Some(Box::new(shader)),
                    Err(message) => {
                        self.restoring_shader = false;
                        self.shader_failed(message);
                        self.upgrade();
                    }
                }
            }
            changed = true;
        }
        changed |= self.poll_shader_frame(tx);
        if self.gpu.borrow().as_ref().unwrap().validating.is_none() {
            changed |= self.poll_loader(tx);
        }
        if let Some(gpu) = self.gpu.borrow_mut().as_mut() {
            for (scene, hidden) in [
                (&mut gpu.displayed, false),
                (&mut gpu.building, self.pending.is_none()),
            ] {
                if let Some(scene) = scene
                    && scene.advance_terrain(dt as f32, hidden || self.reduced_motion.get())
                {
                    crate::ui::motion::next_frame(tx);
                    changed = true;
                }
            }
        }
        self.begin_shader_change();
        changed
    }

    fn poll_shader_frame(&mut self, tx: &mut Tx) -> bool {
        let mut slot = self.gpu.borrow_mut();
        let gpu = slot.as_mut().unwrap();
        let uploading = matches!(gpu.validating, Some(Validation::Uploads(_)));
        let validating = gpu.validating.is_some();
        if !validating && self.active_shader.is_none() {
            return false;
        }
        let scene = if validating {
            gpu.building.as_mut()
        } else {
            gpu.displayed.as_mut()
        };
        let Some(scene) = scene else { return false };
        if !uploading && !gpu.poll_pack {
            return false;
        }
        if let Some(message) = scene.pack_error().map(str::to_owned) {
            gpu.poll_pack = false;
            if validating {
                drop(slot);
                self.fail(Failure::Model, message);
            } else {
                scene.set_shader_pack(None, World::Overworld, 720.0);
                drop(slot);
                self.remember_shader_failure(&message);
                self.active_shader = None;
                self.shader_size_warning = None;
                self.show_error(message, false);
                if self.loading && self.pending.is_none() && self.staged_shader.is_none() {
                    self.rebuild();
                }
            }
            return true;
        }
        if scene.pack_pending() {
            tx.wake_after(FRAME);
            return false;
        }
        gpu.poll_pack = false;
        match gpu.validating.take() {
            Some(Validation::Uploads(completion)) => {
                drop(slot);
                self.validate_shader(completion);
            }
            Some(Validation::Frame(completion)) => {
                let valid = scene.pack_validated() || scene.pack_size_error().is_some();
                drop(slot);
                if valid {
                    self.commit_scene(completion);
                } else {
                    self.fail(Failure::Model, t!("web_worker.response_failed").into());
                }
            }
            None => {
                // A transient resize or device fallback is not a return to native resolution.
                if self.resolution_dismissed
                    && scene.pack_validated()
                    && !scene.pack_settling()
                    && scene.pack_reduced_size().is_none()
                {
                    self.resolution_dismissed = false;
                }
            }
        }
        true
    }

    fn poll_loader(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        // Bound upload work per turn so orbiting the previous scene stays responsive.
        let mut uploaded = 0;
        let mut batches = 0;
        while let Some(event) = self.loader.next() {
            match event {
                Event::Mesh {
                    data: wire::Event::Bounds { min, max },
                    ..
                } => {
                    self.gpu.borrow_mut().as_mut().unwrap().prepare(min, max);
                    self.refresh_lighting();
                }
                Event::Mesh {
                    data: wire::Event::Resources(resources),
                    ..
                } => {
                    self.upload_resource(tx, |scene| {
                        scene.set_resource_pack(resources.into_pack()?);
                        Ok(())
                    });
                    return true;
                }
                Event::Mesh {
                    data: wire::Event::Materials(maps),
                    ..
                } => {
                    self.upload_resource(tx, |scene| {
                        scene
                            .upload_materials(&maps)
                            .map_err(|error| error.to_string())
                    });
                    return true;
                }
                Event::Mesh {
                    data: wire::Event::Release(removed),
                    ..
                } => {
                    let result = self
                        .gpu
                        .borrow_mut()
                        .as_mut()
                        .unwrap()
                        .receiving(self.loading)
                        .remove_web_columns(&removed);
                    if let Err(error) = result {
                        self.fail(Failure::Model, error.to_string());
                        return true;
                    }
                    changed = true;
                }
                Event::Mesh {
                    data: wire::Event::Batch(mut batch),
                    ..
                } => {
                    uploaded += batch.geometry.len();
                    match self.attach(&mut batch) {
                        Err(error) => {
                            self.fail(Failure::Model, error);
                            return true;
                        }
                        Ok(true) => {
                            tx.wake_after(Duration::ZERO);
                            return true;
                        }
                        Ok(false) => {}
                    }
                    changed = true;
                    batches += 1;
                    if batches >= 16 || uploaded >= 4 * 1024 * 1024 || !batch.textures.is_empty() {
                        tx.wake_after(Duration::ZERO);
                        break;
                    }
                }
                Event::Mesh {
                    data:
                        wire::Event::Done {
                            info,
                            details,
                            geometry_bytes,
                            min_layer,
                            max_layer,
                        },
                    textured,
                } => {
                    if !self.loading {
                        self.info = Some(info);
                        if let Some(bounds) = &mut self.bounds
                            && info.part_count != 0
                        {
                            bounds.min = bounds.min.min(min_layer);
                            bounds.max = bounds.max.max(max_layer);
                        }
                        tx.wake_after(Duration::ZERO);
                        return true;
                    }
                    self.finish(Completion {
                        info,
                        details,
                        geometry_bytes,
                        bounds: Bounds {
                            min: min_layer,
                            max: max_layer,
                        },
                        textured,
                    });
                    return true;
                }
                Event::Materials(result) => {
                    self.materials.finish(result);
                    changed = true;
                }
                Event::Progress { received, total } => {
                    self.set_download(Some((
                        received.into(),
                        (total != 0).then_some(total.into()),
                    )));
                    changed = true;
                }
                Event::PackReady => {
                    self.set_download(None);
                    self.upgrade();
                    changed = true;
                }
                Event::DownloadFailed(message) => {
                    self.set_download(None);
                    self.stop_shader_change();
                    self.download_error = Some(message);
                    changed = true;
                }
                Event::Failed(kind, message) => {
                    self.fail(kind, message);
                    return true;
                }
            }
        }
        changed
    }

    fn upload_resource(
        &mut self,
        tx: &mut Tx,
        upload: impl FnOnce(&mut LiveScene) -> Result<(), String>,
    ) {
        let result = self
            .gpu
            .borrow_mut()
            .as_mut()
            .unwrap()
            .building
            .as_mut()
            .ok_or_else(|| t!("capture.batch_before_load").to_owned())
            .and_then(upload);
        if let Err(error) = result {
            self.fail(Failure::Model, error);
        } else {
            tx.wake_after(Duration::ZERO);
        }
    }

    /// Returns true for the first frame that can be orbited.
    fn attach(&mut self, batch: &mut MeshBatch) -> Result<bool, String> {
        let mut slot = self.gpu.borrow_mut();
        let gpu = slot.as_mut().unwrap();
        let visible = !batch.parts.is_empty();
        let world = self
            .pending
            .as_ref()
            .or(self.active.as_ref())
            .is_some_and(|f| f.world.is_some());
        if self.loading && gpu.building.is_none() {
            gpu.prepare(batch.info.min, batch.info.max);
        }
        let scene = gpu.receiving(self.loading);
        if world {
            scene.attach_web_column(batch)
        } else {
            scene.attach_web(batch)
        }
        .map_err(|error| error.to_string())?;
        if self.pending.is_some() && visible && self.previous_view.is_none() {
            let (min, max) = gpu.building.as_ref().unwrap().model_bounds().unwrap();
            drop(slot);
            self.preview_model(PreviewInfo {
                min,
                max,
                ..batch.info
            });
            return Ok(true);
        }
        if self.previous_view.is_some()
            && let Some(info) = &mut self.info
        {
            info.triangle_count += batch.info.triangle_count;
        }
        Ok(false)
    }

    fn preview_model(&mut self, info: PreviewInfo) {
        self.close_view_menus();
        self.stop_flying();
        self.reset_capture();
        self.save_view();
        self.rail_input.reset();
        self.previous_view = Some(PreviousView {
            camera: std::mem::take(&mut self.camera),
            info: self.info.take(),
            bounds: self.bounds.take(),
            materials: std::mem::take(&mut self.materials),
            details: self.details.take(),
            information: std::mem::take(&mut self.information),
        });
        self.frame_selection(&info);
        self.info = Some(info);
    }

    fn finish(&mut self, completion: Completion) {
        let world = self
            .pending
            .as_ref()
            .or(self.active.as_ref())
            .is_some_and(|f| f.world.is_some());
        if world && self.pending.is_some() && self.previous_view.is_none() {
            self.preview_model(completion.info);
        }
        let mut slot = self.gpu.borrow_mut();
        let gpu = slot.as_mut().unwrap();
        let Some(scene) = gpu
            .building
            .as_mut()
            .filter(|scene| world || scene.has_visible_batch())
        else {
            drop(slot);
            self.fail(Failure::Model, t!("web.no_geometry").into());
            return;
        };
        if !world {
            scene.finish(&completion.info);
        } else if self.pending.is_none() {
            scene.advance_terrain(0.0, true);
        }
        if self.build_shader().is_some() || scene.pack_pending() || scene.pack_error().is_some() {
            gpu.validating = Some(Validation::Uploads(completion));
            gpu.poll_pack = false;
            self.wake.as_ref().expect("viewer installed")();
            return;
        }
        drop(slot);
        self.commit_scene(completion);
    }

    fn validate_shader(&mut self, completion: Completion) {
        let mut slot = self.gpu.borrow_mut();
        let gpu = slot.as_mut().unwrap();
        let scene = gpu.building.as_mut().unwrap();
        if let Some(shader) = self.build_shader() {
            scene.set_shader_pack(
                Some(Arc::clone(&shader.pack)),
                self.dimension(),
                self.sun_minute(),
            );
            if !self.camera.is_orthographic()
                || self.staged_shader.is_some() && !self.restoring_shader
            {
                gpu.validating = Some(Validation::Frame(completion));
                return;
            }
        }
        drop(slot);
        self.commit_scene(completion);
    }

    fn commit_scene(
        &mut self,
        Completion {
            info,
            details,
            geometry_bytes,
            bounds,
            textured,
        }: Completion,
    ) {
        {
            let mut slot = self.gpu.borrow_mut();
            let gpu = slot.as_mut().unwrap();
            gpu.building
                .as_mut()
                .expect("completed scene")
                .commit_shader();
            gpu.displayed = gpu.building.take();
            self.shader_size_warning = gpu
                .displayed
                .as_ref()
                .and_then(LiveScene::pack_size_error)
                .map(str::to_owned);
            gpu.poll_pack = false;
        }
        if let Some(shader) = self.staged_shader.take() {
            self.active_shader = Some(shader);
            if !self.restoring_shader {
                self.resolution_dismissed = false;
                self.camera.set_orthographic(false);
            }
            self.restoring_shader = false;
            self.shader_committed();
        }
        let initial = self.pending.is_some();
        if let Some(file) = self.pending.take() {
            io::cancel_shader();
            self.active = Some(file);
            self.previous_view = None;
            self.restore_file_shader();
        }
        if self.is_world() {
            if let Some(scene) = self
                .gpu
                .borrow()
                .as_ref()
                .and_then(|gpu| gpu.displayed.as_ref())
            {
                scene.resolve_world_home(&mut self.camera, initial && !self.navigation.restored);
            }
        } else if self
            .info
            .is_none_or(|old| old.min != info.min || old.max != info.max)
        {
            self.camera.update_model_bounds(info.min, info.max);
        }
        self.bounds = Some(bounds);
        self.apply_section(self.camera.section());
        self.info = Some(info);
        if let Some(details) = details {
            self.details = Some(details);
        }
        if let Some(details) = &mut self.details {
            details.triangles = info.triangle_count;
            details.textures = info.texture_count;
            details.geometry_bytes = geometry_bytes;
        }
        self.loading = false;
        if (textured || matches!(self.pending_overlay, Some(Change::Clear)))
            && let Some(change) = self.pending_overlay.take()
        {
            self.overlay = change.selection();
        }
        self.presentation = Presentation::FirstFrame { textured };
        if self.queued_shader.is_none() {
            self.request_materials();
        }
    }

    pub(crate) fn render_preview(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        width: f32,
        height: f32,
        size: (u32, u32),
    ) -> Option<(wgpu::TextureView, bool)> {
        let mut slot = self.gpu.borrow_mut();
        let gpu = slot.as_mut()?;
        let validating = matches!(gpu.validating, Some(Validation::Frame(_)));
        let scene = if self.previous_view.is_some() || validating {
            gpu.building.as_mut()
        } else if self.build_shader().is_some() {
            gpu.displayed.as_mut()
        } else {
            gpu.displayed.as_mut().or(gpu.building.as_mut())
        }?;
        self.camera.resize(width, height);
        let orthographic = validating && self.camera.is_orthographic();
        if orthographic {
            self.camera.set_orthographic(false);
        }
        let was_limited = scene.pack_size_error().is_some();
        let rendered = scene.encode(encoder, size, &self.camera);
        if orthographic {
            self.camera.set_orthographic(true);
        }
        match rendered {
            Ok(frame) => {
                let extent = frame.0.texture().size();
                gpu.size = Some((extent.width, extent.height));
                let limited = scene.pack_size_error().is_some();
                if !validating && limited != was_limited {
                    self.shader_size_warning = scene.pack_size_error().map(str::to_owned);
                }
                if !gpu.poll_pack
                    && (validating
                        || self.active_shader.is_some()
                            && (limited != was_limited
                                || scene.pack_pending()
                                || !limited && scene.pack_settling()
                                || scene.pack_error().is_some()))
                {
                    gpu.poll_pack = true;
                    self.wake.as_ref().expect("viewer installed")();
                }
                Some(frame)
            }
            Err(error) => {
                if self.previous_view.is_some() || validating {
                    drop(slot);
                    self.fail(Failure::Model, error.to_string());
                    return None;
                }
                gpu.displayed = None;
                let message = error.to_string();
                // The scene that failed may already be getting replaced. Its
                // error must not discard a newer stream's uploaded batches.
                update(move |s| {
                    if !s.loading
                        && s.gpu
                            .borrow()
                            .as_ref()
                            .is_some_and(|gpu| gpu.displayed.is_none())
                    {
                        s.show_error(message, true);
                    }
                });
                None
            }
        }
    }

    pub(crate) fn preview_drawn(&mut self) {
        if self.previous_view.is_some()
            || self
                .gpu
                .borrow()
                .as_ref()
                .is_some_and(|gpu| gpu.validating.is_some())
        {
            return;
        }
        let Presentation::FirstFrame { textured } = self.presentation else {
            return;
        };
        if let Some(root) = document_root() {
            let _ = root.set_attribute("data-scene", if textured { "textures" } else { "colors" });
        }
        self.presentation = if textured {
            Presentation::Textures
        } else {
            Presentation::Colors
        };
        if self.queued_shader.is_some() || !textured && self.loader.has_textures() {
            // Keep the first frame interactive before starting a second mesh pass.
            update(Self::upgrade);
        }
    }

    pub(crate) fn can_capture(&self) -> bool {
        !self.capturing
            && !self.navigation.reading()
            && !self.loading
            && self.previous_view.is_none()
            && self.gpu.borrow().as_ref().is_some_and(|gpu| {
                gpu.displayed.as_ref().is_some_and(|scene| {
                    gpu.size
                        .is_some_and(|size| scene.can_capture(size, &self.camera))
                })
            })
    }

    fn reset_capture(&mut self) {
        self.capture_id += 1;
        self.capturing = false;
        if matches!(self.modal, Some(Modal::Share(_))) {
            self.close_modal();
        }
    }

    fn reset_camera(&mut self) {
        self.camera = Camera::new();
        self.bounds = None;
        self.rail_input.reset();
    }

    pub(crate) fn rail(&self) -> Option<Rail> {
        Some(Rail {
            bounds: self.bounds?,
            mode: if self.is_world() {
                Mode::Ceiling {
                    marker: self.rail_input.drag.map_or_else(
                        || self.info.map(|info| info.max[1].ceil() as i32 - 1),
                        crate::ui::section::Drag::marker,
                    ),
                }
            } else {
                Mode::Range
            },
        })
    }

    pub(crate) fn section(&self) -> Option<LayerRange> {
        self.camera.section()
    }

    pub(crate) fn apply_section(&mut self, section: Option<LayerRange>) {
        let section = self.bounds.and_then(|bounds| {
            if self.is_world() {
                bounds.ceiling(section?.high)
            } else {
                bounds.section(section?)
            }
        });
        self.camera.set_section(section);
    }

    pub(crate) fn toggle_grid(&mut self) {
        self.grid = !self.grid;
        self.camera.set_grid(self.grid);
    }

    fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.modal.is_some() {
            return false;
        }
        if self.flight_key(event, tx) {
            return true;
        }
        if matches!(event.key, Key::Escape)
            && (self.close_materials(tx) || self.close_information(tx))
        {
            return true;
        }
        if self.spectator || tx.text_focused() {
            return false;
        }
        if event.is_command('o') && !event.mods.alt && !event.mods.shift {
            if let Err(message) = io::pick(false) {
                self.show_error(message, false);
            }
            return true;
        }
        if matches!(event.key, Key::Escape) && self.has_notice() {
            self.dismiss();
            return true;
        }
        for (action, delta) in [(Action::PreviousFile, -1), (Action::NextFile, 1)] {
            if self.preferences.matches_binding(action, event, tx) {
                return self.step_file(delta);
            }
        }
        self.info.is_some() && viewport::key(self, event, tx)
    }
}

impl Viewport for App {
    fn camera(&self) -> Option<&Camera> {
        Some(&self.camera)
    }

    fn flight_camera(&mut self) -> Option<&mut Camera> {
        self.info.as_ref()?;
        Some(&mut self.camera)
    }

    fn leave_flight(&mut self) {
        let hit = self.pick(self.camera.viewport_center());
        self.camera.leave_flight(|_, _| hit);
    }

    fn view_menus(&mut self) -> impl IntoIterator<Item = &mut MenuState> {
        [
            &mut self.camera_menu,
            &mut self.view_menu,
            &mut self.texture_menu,
            &mut self.shader_menu,
            &mut self.demo_menu,
            &mut self.language_menu,
            &mut self.theme_menu,
            &mut self.collection_menu,
            &mut self.dimension_menu,
            &mut self.export_menu,
        ]
    }

    fn camera_mut(&mut self) -> Option<&mut Camera> {
        self.camera.has_bounds().then_some(&mut self.camera)
    }

    fn preferences(&self) -> &Preferences {
        &self.preferences
    }

    fn drag_previous(&mut self) -> &mut [f32; 2] {
        &mut self.drag_previous
    }

    fn reduced_motion(&self) -> bool {
        self.reduced_motion.get()
    }

    fn prepare_orbit(&mut self, _fitting: bool) {
        self.stop_flying();
    }

    fn set_projection(&mut self, orthographic: bool) {
        self.camera.set_orthographic(orthographic);
        if self.is_world() {
            self.preferences.world_orthographic = orthographic;
        } else {
            self.preferences.schematic_orthographic = orthographic;
        }
        self.save_preferences();
    }
}
