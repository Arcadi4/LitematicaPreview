//! Browser host for Rune's viewer. DOM callbacks post updates to Rune; only the
//! UI thread owns the camera, GPU resources and incoming mesh stream.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use litematica_preview_core::{MeshBatch, PreviewInfo};
use rune::{AppHandle, Key, KeyEvent, Live, Tx, Waker, wgpu};
use rune_kit::MenuState;
use wasm_bindgen_futures::spawn_local;

use crate::compositor::ViewerCompositor;
use crate::layer_rail::SectionEntry;
use crate::preferences::{Action, Preferences};
use crate::render::camera::Camera;
use crate::render::context::{LiveScene, RenderError};
use crate::section::{self, Bounds, LayerRange, Mode, Rail};
use crate::viewport::{self, FlightKey, VIEWPORT, Viewport};
use crate::web::worker::{Event, Loader};
use crate::web::{io, wire};
use crate::{resources, view};

const PREFERENCES: &str = "litematica-preview.preferences";
const FRAME: Duration = Duration::from_millis(16);

thread_local! {
    static HANDLE: OnceCell<AppHandle<App>> = const { OnceCell::new() };
}

pub(crate) fn run() -> Result<(), String> {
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
        .map_err(|_| "The viewer is already running.")?;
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

pub(crate) fn open_file(name: String, bytes: Vec<u8>) {
    update(move |s| s.open_file(name, bytes));
}

pub(crate) fn drop_hover(inside: bool) {
    update(move |s| s.dropping = inside);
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

pub(crate) struct App {
    pub(crate) preferences: Preferences,
    pub(crate) reduced_motion: Cell<bool>,
    pub(crate) demo_menu: MenuState,
    pub(crate) camera_menu: MenuState,
    pub(crate) options_menu: MenuState,
    pub(crate) logo: Option<rune::Image>,
    pub(crate) dropping: bool,
    pub(crate) name: Option<String>,
    pub(crate) pack_name: Option<String>,
    pub(crate) info: Option<PreviewInfo>,
    pub(crate) camera: Camera,
    pub(crate) section_drag: Option<section::Drag>,
    pub(crate) section_hover: bool,
    pub(crate) section_entry: Option<SectionEntry>,
    pub(crate) section_rail: Live<[f32; 4]>,
    pub(crate) section_wheel_accum: f32,
    pub(crate) spectator: bool,
    pub(crate) look_previous: Option<[f32; 2]>,
    pub(crate) movement: HashSet<(Action, FlightKey)>,
    pub(crate) last_poll: Option<f64>,
    pub(crate) loading: bool,
    pub(crate) download: Option<(u64, Option<u64>)>,
    pub(crate) notice: Option<String>,
    pub(crate) can_retry: bool,
    pub(crate) capturing: bool,
    pub(crate) gpu: GpuSlot,
    loader: Loader,
    /// Consumed when the first drawable chunk takes over the viewport.
    opening: Option<String>,
    waiting_for_device: Option<Vec<u8>>,
    /// Whether the next scene to reach the compositor uses the texture pack.
    first_draw: Option<bool>,
    bounds: Option<Bounds>,
    drag_previous: [f32; 2],
    grid: bool,
}

impl App {
    fn new() -> Self {
        let preferences = storage()
            .and_then(|store| store.get_item(PREFERENCES).ok().flatten())
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        Self {
            preferences,
            reduced_motion: Cell::new(false),
            demo_menu: MenuState::new(),
            camera_menu: MenuState::new(),
            options_menu: MenuState::new(),
            logo: None,
            dropping: false,
            name: None,
            pack_name: None,
            info: None,
            camera: Camera::new(),
            section_drag: None,
            section_hover: false,
            section_entry: None,
            section_rail: Live::new([0.0; 4]),
            section_wheel_accum: 0.0,
            spectator: false,
            look_previous: None,
            movement: HashSet::new(),
            last_poll: None,
            loading: false,
            download: None,
            notice: None,
            can_retry: false,
            capturing: false,
            gpu: GpuSlot::default(),
            loader: Loader::new(),
            opening: None,
            waiting_for_device: None,
            first_draw: None,
            bounds: None,
            drag_previous: [0.0; 2],
            grid: false,
        }
    }

    fn setup(&mut self, wake: Waker) {
        self.logo = Some(rune::ImageCache::new(wake.clone()).load(resources::APP_ICON));
        self.loader.set_waker(wake);
    }

    pub(crate) fn save_preferences(&self) {
        // Privacy settings may disable persistence. Changes still apply for this session.
        if let Some(store) = storage()
            && let Ok(json) = serde_json::to_string(&self.preferences)
        {
            let _ = store.set_item(PREFERENCES, &json);
        }
    }

    pub(crate) fn set_gpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.gpu.replace(Some(GpuResources {
            factory: LiveScene::new(device, queue),
            displayed: None,
            building: None,
            size: None,
        }));
        if let Some(bytes) = self.waiting_for_device.take() {
            self.loader
                .open(bytes, device.limits().max_texture_dimension_2d);
        } else if self.opening.is_some() || self.name.is_some() {
            self.retry();
        }
    }

    pub(crate) fn open_file(&mut self, name: String, bytes: Vec<u8>) {
        if Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            self.pack_name = Some(name);
            self.restart();
            self.loader.set_pack(Some(bytes));
            return;
        }
        self.opening = Some(name);
        self.restart();
        if let Some(gpu) = self.gpu.borrow().as_ref() {
            self.loader.open(bytes, gpu.factory.max_texture_side());
        } else {
            self.waiting_for_device = Some(bytes);
        }
    }

    pub(crate) fn home(&mut self) {
        io::cancel_open();
        self.loader.close();
        self.stop_flying();
        self.reset_camera();
        self.demo_menu.close();
        self.camera_menu.close();
        self.options_menu.close();
        self.name = None;
        self.info = None;
        self.opening = None;
        self.waiting_for_device = None;
        self.restart();
        if let Some(gpu) = self.gpu.borrow_mut().as_mut() {
            gpu.displayed = None;
        }
        if let Some(root) = document_root() {
            let _ = root.remove_attribute("data-scene");
        }
    }

    pub(crate) fn clear_pack(&mut self) {
        self.pack_name = None;
        self.restart();
        self.loader.set_pack(None);
    }

    pub(crate) fn retry(&mut self) {
        self.restart();
        self.loader.retry();
    }

    fn restart(&mut self) {
        self.dismiss();
        // The pack download belongs to the viewer, not the mesh being replaced.
        self.first_draw = None;
        self.loading = self.opening.is_some() || self.name.is_some();
        self.discard_build();
    }

    fn discard_build(&mut self) {
        if let Some(gpu) = self.gpu.borrow_mut().as_mut() {
            gpu.building = None;
            if gpu.displayed.is_none() {
                if self.opening.is_none() {
                    self.opening = self.name.take();
                }
                self.info = None;
                self.bounds = None;
            }
        }
    }

    pub(crate) fn dismiss(&mut self) {
        self.notice = None;
        self.can_retry = false;
    }

    fn show_error(&mut self, message: String, retry: bool) {
        self.notice = Some(message);
        self.can_retry = retry;
    }

    fn fail(&mut self, message: String) {
        self.discard_build();
        self.first_draw = None;
        self.loading = false;
        self.set_download(None);
        self.show_error(message, true);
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
        changed |= self.camera.advance(now);
        if self.camera.is_animating() {
            tx.wake_after(FRAME);
        }
        if self.gpu.borrow().is_none() {
            return changed;
        }
        // Bound upload work per turn so orbiting the previous scene stays responsive.
        let mut uploaded = 0;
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
                    let result = self.attach(&batch);
                    if let Err(error) = result {
                        self.loader.cancel();
                        self.fail(error.to_string());
                        return true;
                    }
                    changed = true;
                    uploaded += batch.geometry.len();
                    if uploaded >= 4 * 1024 * 1024 || !batch.textures.is_empty() {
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
                Event::Progress { received, total } => {
                    self.set_download(Some((
                        received.into(),
                        (total != 0).then_some(total.into()),
                    )));
                    changed = true;
                }
                Event::PackReady => {
                    self.set_download(None);
                    changed = true;
                }
                Event::Failed(message) | Event::TextureFailed(message) => {
                    self.fail(message);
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
        // Keep the complete color scene visible during a texture-only rebuild.
        if self.opening.is_some() && !batch.parts.is_empty() {
            let (min, max) = gpu.building.as_ref().unwrap().model_bounds().unwrap();
            gpu.displayed = None;
            drop(slot);
            self.name = self.opening.take();
            self.stop_flying();
            self.reset_camera();
            self.camera
                .set_orthographic(self.preferences.schematic_orthographic);
            self.camera.set_grid(self.grid);
            self.camera.set_model_bounds(min, max);
            self.info = Some(PreviewInfo {
                min,
                max,
                ..batch.info
            });
        } else if gpu.displayed.is_none()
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
            let mut scene = gpu.building.take().expect("a completed mesh has batches");
            scene.finish(&info);
            gpu.displayed = Some(scene);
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
        self.first_draw = Some(textured);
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
        let scene = gpu.displayed.as_mut().or(gpu.building.as_mut())?;
        self.camera.resize(width, height);
        gpu.size = Some(size);
        match scene.encode(encoder, size, &self.camera) {
            Ok(frame) => Some(frame),
            Err(error) => {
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
        let Some(textured) = self.first_draw.take() else {
            return;
        };
        if let Some(root) = document_root() {
            let _ = root.set_attribute("data-scene", if textured { "textures" } else { "colors" });
        }
        if !textured {
            self.loader.colors_shown();
        }
    }

    pub(crate) fn capture(&mut self) {
        if self.capturing {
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
        let source = self.name.as_deref().unwrap_or("Preview");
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
        self.section_drag = None;
        self.section_hover = false;
        self.section_entry = None;
        self.section_wheel_accum = 0.0;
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

    pub(crate) fn toggle_flying(&mut self, tx: &mut Tx) {
        if self.spectator {
            self.release_flight(tx);
        } else if self.info.is_some() {
            self.camera.set_sensitivity(self.preferences.sensitivity);
            self.camera.enter_flight(self.preferences.fov);
            self.spectator = true;
            self.camera_menu.close();
            self.options_menu.close();
            self.demo_menu.close();
            tx.set_pointer_mode(rune::PointerMode::locked());
            tx.focus(VIEWPORT, false);
        }
    }

    pub(crate) fn stop_flying(&mut self) {
        if self.spectator {
            self.camera.leave_flight(|_, _| None);
            self.spectator = false;
            self.look_previous = None;
            self.movement.clear();
        }
    }

    fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.flight_key(event, tx) {
            return true;
        }
        if self.spectator || tx.text_focused() {
            return false;
        }
        if event.is_command('o') && !event.mods.alt && !event.mods.shift {
            if let Err(message) = io::pick() {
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

    fn fit_camera(&mut self, tx: &mut Tx) {
        self.stop_flying();
        if self.reduced_motion.get() {
            self.camera.fit();
        } else {
            self.camera.animate_fit(tx.clock());
            tx.wake_after(FRAME);
        }
    }

    fn zoom_camera(&mut self, factor: f32, tx: &mut Tx) {
        self.stop_flying();
        if self.reduced_motion.get() {
            self.camera.zoom(factor);
        } else {
            self.camera.animate_zoom(factor, tx.clock());
            tx.wake_after(FRAME);
        }
    }

    fn set_projection(&mut self, orthographic: bool) {
        self.camera.set_orthographic(orthographic);
        self.preferences.schematic_orthographic = orthographic;
        self.save_preferences();
    }
}
