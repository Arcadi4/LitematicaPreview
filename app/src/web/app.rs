//! Browser host for Rune's viewer. DOM callbacks post updates to Rune; only the
//! UI thread owns the camera, GPU resources and incoming mesh stream.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use litematica_preview_core::{MeshBatch, PreviewInfo};
use rune::{AppHandle, Key, KeyEvent, Tx, Waker, wgpu};
use rune_kit::MenuState;
use wasm_bindgen_futures::spawn_local;
use web_sys::Blob;

use crate::compositor::ViewerCompositor;
use crate::i18n::{self, Language};
use crate::layer_rail::RailInput;
use crate::materials::Materials;
use crate::preferences::{Action, Preferences, Theme};
use crate::render::camera::Camera;
use crate::render::context::{LiveScene, RenderError};
use crate::resources::Demo;
use crate::section::{Bounds, LayerRange, Mode, Rail};
use crate::view;
use crate::viewport::{self, FlightKey, VIEWPORT, Viewport};
use crate::web::worker::{Event, Failure, Loader};
use crate::web::{io, wire};

const PREFERENCES: &str = "litematica-preview.preferences";
const FRAME: Duration = Duration::from_millis(16);
const NOTICE_SECONDS: f64 = 5.0;

thread_local! {
    static HANDLE: OnceCell<AppHandle<App>> = const { OnceCell::new() };
}

pub(crate) fn run() -> Result<(), String> {
    rune::text::add_static_font(include_bytes!("../../fonts/NotoSansSC.ttf"));
    let spec = rune::AppSpec {
        setup: Some(App::setup),
        poll: Some(App::poll),
        on_key: Some(App::key),
        ..rune::AppSpec::new("Litematica Preview", (1120.0, 740.0), App::new, view::view)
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
        .gpu_power_preference(wgpu::PowerPreference::HighPerformance)
        .compositor(ViewerCompositor::default());
    HANDLE
        .with(|slot| slot.set(app.handle()))
        .map_err(|_| t!("web.already_running"))?;
    io::install()?;
    app.try_run()
}

fn update(f: impl FnOnce(&mut App) + Send + 'static) {
    HANDLE.with(|slot| {
        slot.get()
            .expect("viewer installed")
            .update(move |s, _| f(s))
    });
}

pub(crate) fn open_file(name: String, bytes: Blob) {
    let id = io::stash_file(&name, bytes);
    update(move |s| {
        if let Some(bytes) = io::take_file(id) {
            s.open_file(LocalFile {
                name,
                bytes,
                demo: None,
            });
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
    size: Option<(u32, u32)>,
}

impl GpuResources {
    fn prepare(&mut self, min: [f32; 3], max: [f32; 3]) {
        let mut scene = self.factory.fork();
        scene.prepare(min, max);
        self.building = Some(scene);
    }

    fn attach(&mut self, batch: &MeshBatch) -> Result<(), RenderError> {
        if self.building.is_none() {
            self.prepare(batch.info.min, batch.info.max);
        }
        let scene = self.building.as_mut().unwrap();
        scene.attach_web(batch)
    }
}

struct LocalFile {
    name: String,
    bytes: Blob,
    // Only the built-in examples have translated filenames.
    demo: Option<Demo>,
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

// While a replacement streams, the committed file and GPU scene stay in
// active and displayed. Only the interactive view needs to move aside.
struct PreviousView {
    camera: Camera,
    info: Option<PreviewInfo>,
    bounds: Option<Bounds>,
    materials: Materials,
}

pub(crate) enum Notice {
    MaterialsCopied { since: Option<f64> },
    Error { message: String, retry: bool },
}

pub(crate) struct App {
    pub(crate) preferences: Preferences,
    pub(crate) reduced_motion: Cell<bool>,
    pub(crate) presented: bool,
    pub(crate) demo_menu: MenuState,
    pub(crate) language_menu: MenuState,
    pub(crate) camera_menu: MenuState,
    pub(crate) view_menu: MenuState,
    pub(crate) texture_menu: MenuState,
    pub(crate) dropping: bool,
    pub(crate) info: Option<PreviewInfo>,
    pub(crate) materials: Materials,
    pub(crate) camera: Camera,
    pub(crate) rail_input: RailInput,
    pub(crate) spectator: bool,
    pub(crate) movement: HashSet<(Action, FlightKey)>,
    pub(crate) last_poll: Option<f64>,
    pub(crate) loading: bool,
    pub(crate) download: Option<(u64, Option<u64>)>,
    pub(crate) download_error: Option<String>,
    pub(crate) notice: Option<Notice>,
    pub(crate) capturing: bool,
    pub(crate) gpu: GpuSlot,
    loader: Loader,
    active: Option<LocalFile>,
    pending: Option<LocalFile>,
    previous_view: Option<PreviousView>,
    retry_file: Option<LocalFile>,
    overlay: Option<LocalFile>,
    pending_overlay: Option<LocalFile>,
    presentation: Presentation,
    bounds: Option<Bounds>,
    drag_previous: [f32; 2],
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
            camera_menu: MenuState::new(),
            view_menu: MenuState::new(),
            texture_menu: MenuState::new(),
            dropping: false,
            info: None,
            materials: Materials::default(),
            camera: Camera::new(),
            rail_input: RailInput::new(),
            spectator: false,
            movement: HashSet::new(),
            last_poll: None,
            loading: false,
            download: None,
            download_error: None,
            notice: None,
            capturing: false,
            gpu: GpuSlot::default(),
            loader: Loader::new(),
            active: None,
            pending: None,
            previous_view: None,
            retry_file: None,
            overlay: None,
            pending_overlay: None,
            presentation: Presentation::Incomplete,
            bounds: None,
            drag_previous: [0.0; 2],
            grid: false,
        }
    }

    fn setup(&mut self, wake: Waker) {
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
        self.gpu.replace(Some(GpuResources {
            factory: LiveScene::new(device, queue),
            displayed: None,
            building: None,
            size: None,
        }));
        if self.active.is_some() {
            self.presentation = Presentation::Interrupted;
        }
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

    pub(crate) fn open_demo(&mut self, demo: Demo) {
        io::cancel_open();
        match io::blob(demo.info().bytes) {
            Ok(bytes) => self.open_file(LocalFile {
                name: demo.filename(),
                bytes,
                demo: Some(demo),
            }),
            Err(error) => self.show_error(error, false),
        }
    }

    fn open_file(&mut self, file: LocalFile) {
        self.dismiss();
        if Path::new(&file.name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            self.pending_overlay = Some(file);
            if self.loader.has_textures() {
                self.rebuild();
            } else {
                self.retry_download();
            }
        } else {
            self.pending = Some(file);
            self.rebuild();
        }
    }

    pub(crate) fn home(&mut self) {
        io::cancel_open();
        self.loader.cancel();
        self.stop_flying();
        self.reset_camera();
        self.close_menus();
        self.info = None;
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
            gpu.factory.release_targets();
        }
        if let Some(root) = document_root() {
            let _ = root.remove_attribute("data-scene");
        }
    }

    pub(crate) fn materials_available(&self) -> bool {
        self.bounds.is_some() && !self.spectator
    }

    pub(crate) fn request_materials(&mut self) {
        let Some(file) = &self.active else { return };
        if self.loading || !self.materials.begin(self.loader.has_textures()) {
            return;
        }
        if let Err(error) = self.loader.materials(&file.bytes) {
            self.materials.finish(Err(error));
        }
    }

    pub(crate) fn pack_name(&self) -> Option<&str> {
        self.pending_overlay
            .as_ref()
            .or(self.overlay.as_ref())
            .map(|pack| pack.name.as_str())
    }

    pub(crate) fn clear_pack(&mut self) {
        self.dismiss();
        self.pending_overlay = None;
        self.overlay = None;
        if self.loader.has_textures() {
            self.rebuild();
        }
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
        self.pending = self.retry_file.take();
        self.dismiss();
        self.rebuild();
    }

    fn upgrade(&mut self) {
        if self.presentation == Presentation::Colors && !self.loading && self.loader.has_textures()
        {
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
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
        let overlay = self
            .pending_overlay
            .as_ref()
            .or(self.overlay.as_ref())
            .map(|pack| &pack.bytes);
        if let Err(error) =
            self.loader
                .build(&file.bytes, self.pending.is_some(), overlay, max_side)
        {
            self.fail(Failure::Worker, error);
        }
    }

    fn discard_build(&mut self) {
        if let Some(gpu) = self.gpu.borrow_mut().as_mut() {
            gpu.building = None;
        }
        if let Some(view) = self.previous_view.take() {
            self.close_menus();
            self.stop_flying();
            self.rail_input.reset();
            self.camera = view.camera;
            self.camera.set_grid(self.grid);
            self.info = view.info;
            self.bounds = view.bounds;
            self.materials = view.materials;
        }
    }

    pub(crate) fn dismiss(&mut self) {
        self.notice = None;
        self.retry_file = None;
    }

    pub(crate) fn show_error(&mut self, message: String, retry: bool) {
        self.notice = Some(Notice::Error { message, retry });
    }

    pub(crate) fn materials_copy_result(&mut self, error: Option<String>) {
        self.dismiss();
        if let Some(message) = error {
            self.show_error(message, false);
        } else {
            self.notice = Some(Notice::MaterialsCopied { since: None });
        }
    }

    fn fail(&mut self, kind: Failure, message: String) {
        self.loader.cancel();
        self.discard_build();
        self.loading = false;
        let recover = if kind == Failure::Vanilla {
            self.download_error = Some(message);
            true
        } else if kind == Failure::Overlay {
            if self.pending_overlay.take().is_none() {
                self.overlay = None;
            }
            self.show_error(message, false);
            true
        } else {
            let failed = self.pending.take();
            let replacing = failed.is_some() && self.active.is_some();
            if kind == Failure::Worker {
                self.retry_file = failed;
            }
            self.show_error(message, kind == Failure::Worker);
            replacing
        };
        if recover {
            if self.pending.is_some() || self.presentation == Presentation::Interrupted {
                self.rebuild();
            } else {
                self.upgrade();
            }
        }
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

    fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let dt = self
            .last_poll
            .replace(now)
            .map_or(0.0, |last| (now - last).clamp(0.0, 0.1));
        let mut changed = self.poll_flight(dt, tx);
        if let Some(Notice::MaterialsCopied { since }) = &mut self.notice {
            let left = *since.get_or_insert(now) + NOTICE_SECONDS - now;
            if left > 0.0 {
                tx.wake_after(Duration::from_secs_f64(left));
            } else {
                self.dismiss();
                tx.animated();
                changed = true;
            }
        }
        changed |= self.camera.advance(now);
        if self.camera.is_animating() {
            tx.wake_after(FRAME);
        }
        if self.gpu.borrow().is_none() {
            return changed;
        }
        // Bound upload work per turn so orbiting the previous scene stays responsive.
        let mut uploaded = 0;
        let mut batches = 0;
        while let Some(event) = self.loader.next() {
            match event {
                Event::Mesh {
                    data: wire::Event::Bounds { min, max },
                    ..
                } => self.gpu.borrow_mut().as_mut().unwrap().prepare(min, max),
                Event::Mesh {
                    data: wire::Event::Batch(batch),
                    ..
                } => {
                    let was_home = self.info.is_none();
                    if let Err(error) = self.attach(&batch) {
                        self.fail(Failure::Model, error.to_string());
                        return true;
                    }
                    if was_home && self.info.is_some() {
                        tx.animated();
                    }
                    changed = true;
                    uploaded += batch.geometry.len();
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
                            min_layer,
                            max_layer,
                        },
                    textured,
                } => {
                    self.finish(
                        info,
                        Bounds {
                            min: min_layer,
                            max: max_layer,
                        },
                        textured,
                    );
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

    fn attach(&mut self, batch: &MeshBatch) -> Result<(), RenderError> {
        let mut slot = self.gpu.borrow_mut();
        let gpu = slot.as_mut().unwrap();
        gpu.attach(batch)?;
        if self.pending.is_some() && !batch.parts.is_empty() && self.previous_view.is_none() {
            let (min, max) = gpu.building.as_ref().unwrap().model_bounds().unwrap();
            drop(slot);
            self.close_menus();
            self.stop_flying();
            self.rail_input.reset();
            self.previous_view = Some(PreviousView {
                camera: std::mem::take(&mut self.camera),
                info: self.info.take(),
                bounds: self.bounds.take(),
                materials: std::mem::take(&mut self.materials),
            });
            self.camera
                .set_orthographic(self.preferences.schematic_orthographic);
            self.camera.set_grid(self.grid);
            self.camera.set_model_bounds(min, max);
            self.info = Some(PreviewInfo {
                min,
                max,
                ..batch.info
            });
        } else if self.previous_view.is_some()
            && let Some(info) = &mut self.info
        {
            info.triangle_count += batch.info.triangle_count;
        }
        Ok(())
    }

    fn finish(&mut self, info: PreviewInfo, bounds: Bounds, textured: bool) {
        {
            let mut slot = self.gpu.borrow_mut();
            let gpu = slot.as_mut().unwrap();
            let Some(mut scene) = gpu.building.take().filter(LiveScene::has_visible_batch) else {
                drop(slot);
                self.fail(Failure::Model, t!("web.no_geometry").into());
                return;
            };
            scene.finish(&info);
            gpu.displayed = Some(scene);
        }
        if let Some(file) = self.pending.take() {
            self.active = Some(file);
            self.previous_view = None;
        }
        if self
            .info
            .is_none_or(|old| old.min != info.min || old.max != info.max)
        {
            self.camera.update_model_bounds(info.min, info.max);
        }
        self.bounds = Some(bounds);
        self.apply_section(self.camera.section());
        self.info = Some(info);
        self.loading = false;
        if textured && let Some(pack) = self.pending_overlay.take() {
            self.overlay = Some(pack);
        }
        self.presentation = Presentation::FirstFrame { textured };
        self.request_materials();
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
        let scene = if self.previous_view.is_some() {
            gpu.building.as_mut()
        } else {
            gpu.displayed.as_mut().or(gpu.building.as_mut())
        }?;
        self.camera.resize(width, height);
        gpu.size = Some(size);
        match scene.encode(encoder, size, &self.camera) {
            Ok(frame) => Some(frame),
            Err(error) => {
                if self.previous_view.is_some() {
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
        if self.previous_view.is_some() {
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
        if !textured && self.loader.has_textures() {
            // Start the upgrade on the next UI turn, after the color frame was composed.
            update(Self::upgrade);
        }
    }

    pub(crate) fn can_capture(&self) -> bool {
        !self.capturing
            && !self.loading
            && self.previous_view.is_none()
            && self
                .gpu
                .borrow()
                .as_ref()
                .is_some_and(|gpu| gpu.displayed.is_some())
    }

    pub(crate) fn capture(&mut self) {
        if !self.can_capture() {
            return;
        }
        let job = {
            let mut slot = self.gpu.borrow_mut();
            let Some(gpu) = slot.as_mut() else { return };
            let (Some(scene), Some(size)) = (&mut gpu.displayed, gpu.size) else {
                return;
            };
            scene.capture(size, &self.camera)
        };
        let job = match job {
            Ok(job) => job,
            Err(error) => {
                self.show_error(error.to_string(), false);
                return;
            }
        };
        self.capturing = true;
        let source = self.name().unwrap_or_else(|| t!("settings.mode.preview"));
        let name = Path::new(source)
            .with_extension("png")
            .to_string_lossy()
            .into_owned();
        spawn_local(async move {
            let result = job.png().await.and_then(|png| io::download(&name, &png));
            update(move |s| {
                s.capturing = false;
                if let Err(message) = result {
                    s.show_error(message, false);
                }
            });
        });
    }

    fn reset_camera(&mut self) {
        self.camera = Camera::new();
        self.bounds = None;
        self.rail_input.reset();
    }

    pub(crate) fn rail(&self) -> Option<Rail> {
        Some(Rail {
            bounds: self.bounds?,
            mode: Mode::Range,
        })
    }

    pub(crate) fn section(&self) -> Option<LayerRange> {
        self.camera.section()
    }

    pub(crate) fn apply_section(&mut self, section: Option<LayerRange>) {
        self.camera
            .set_section(self.bounds.and_then(|b| b.section(section?)));
    }

    pub(crate) fn toggle_grid(&mut self) {
        self.grid = !self.grid;
        self.camera.set_grid(self.grid);
    }

    fn close_menus(&mut self) {
        self.camera_menu.close();
        self.view_menu.close();
        self.texture_menu.close();
        self.demo_menu.close();
        self.language_menu.close();
    }

    pub(crate) fn toggle_flying(&mut self, tx: &mut Tx) {
        if self.spectator {
            self.release_flight(tx);
        } else if self.info.is_some() {
            self.close_materials(tx);
            self.camera.set_sensitivity(self.preferences.sensitivity);
            self.camera.enter_flight(self.preferences.fov);
            self.spectator = true;
            self.close_menus();
            tx.focus(VIEWPORT, false);
        }
    }

    pub(crate) fn stop_flying(&mut self) {
        if self.spectator {
            self.camera.leave_flight(|_, _| None);
            self.spectator = false;
            self.movement.clear();
        }
    }

    fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.flight_key(event, tx) {
            return true;
        }
        if matches!(event.key, Key::Escape) && self.close_materials(tx) {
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
        if matches!(event.key, Key::Escape) && self.notice.is_some() {
            self.dismiss();
            return true;
        }
        self.info.is_some() && viewport::key(self, event, tx)
    }
}

impl Viewport for App {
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
        self.preferences.schematic_orthographic = orthographic;
        self.save_preferences();
    }
}
