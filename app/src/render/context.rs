//! Reusable GPU scene rendering for the Rune-composited preview.
//!
//! A [`LiveScene`] owns the uploaded geometry and material pipelines, and
//! shares one sRGB presentation target with every scene forked from the same
//! factory. The host encodes one frame into its own command encoder and
//! composites the returned texture view into Rune's compositor, so presentation
//! never reads pixels back. [`LiveScene::capture`] renders the same scene into
//! a one-shot capture target for PNG, JPEG and clipboard export on a background
//! task.
//!
//! Every target uses an `*Srgb` format, so blends and stores encode in linear
//! space. The camera is owned by the host (one per preview tab); this module
//! only consumes it. Scene state lives in [`crate::render::scene::Scene`];
//! camera math lives in [`crate::render::camera::Camera`].

#[cfg(not(target_arch = "wasm32"))]
mod pages;

use crate::preferences::WorldBackground;
use crate::render::Shared;
use crate::render::camera::{Camera, FrameCamera, Frustum};
use crate::render::capture::CaptureJob;
use crate::render::daylight::{Daylight, DaylightFrame};
use crate::render::pack::renderer::{PackRenderer, ScenePack};
#[cfg(target_arch = "wasm32")]
use crate::render::pack::targets::WebError;
use crate::render::pipelines::{CAMERA_UNIFORM_BYTES, Pipelines};
use crate::render::scene::{ColumnTransition, Scene};
use crate::render::sun::ShadowView;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::upload::{DeviceStatus, UploadWindow};
use crate::render::upload::{OwnedView, UploadPermit};
#[cfg(not(target_arch = "wasm32"))]
use crate::terrain::TerrainUpdate;
use litematica_preview_core::{MaterialMaps, MeshBatch, PreviewInfo, Texture};
use litematica_shaderpack::{pack::Pack, source::World};
use litematica_viewer::{HiddenLiquids, LayerRange};
use nucleation::meshing::ResourcePackSource;
use parking_lot::Mutex;
use rune::wgpu;
#[cfg(target_arch = "wasm32")]
use std::cell::{Cell, OnceCell};
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Opaque backdrop for browser thumbnails, which never expose transparency.
#[cfg(not(target_arch = "wasm32"))]
const THUMBNAIL_CLEAR: [f64; 3] = [0.00335, 0.00518, 0.00802];

/// Points between the edge of a cut and the end of the line drawn around it.
const CUT_LINE: f32 = 1.5;

/// Format of every presentation and capture target. The Rune compositor
/// samples the same sRGB view, so its blit pipeline must declare this format.
pub const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// Depth attachment format shared by every scene pass.
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Source of unique scene identities within the process.
static NEXT_SCENE_ID: AtomicU64 = AtomicU64::new(1);

fn next_scene_id() -> u64 {
    NEXT_SCENE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Errors the renderer can hand to the host.
#[derive(Debug)]
pub enum RenderError {
    /// Adapter or device creation failed.
    Initialization(String),
    /// A Core batch did not match the supported geometry layout.
    MalformedBatch(String),
    /// A device error or loss interrupted GPU work.
    Device(String),
    /// The current scene cannot produce a preview image.
    Capture(String),
}

impl RenderError {
    pub(crate) fn malformed_batch(message: &'static str) -> Self {
        Self::MalformedBatch(String::from(message))
    }
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Initialization(message)
            | Self::MalformedBatch(message)
            | Self::Device(message)
            | Self::Capture(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// One device, one progressively uploaded scene and a handle to presentation
/// targets shared with every scene forked from the same factory.
///
/// Uploads only reserve staging credits and write GPU buffers; nothing is
/// drawn or presented here. Each preview tab attaches its stream to its own
/// `LiveScene` and keeps its own [`Camera`]. The host calls [`Self::encode`]
/// whenever it needs a fresh frame for the Rune compositor.
pub struct LiveScene {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipelines: Shared<Pipelines>,
    format: wgpu::TextureFormat,
    samples: u32,
    scene: Option<Scene>,
    #[cfg(not(target_arch = "wasm32"))]
    pages: pages::FilePages,
    #[cfg(not(target_arch = "wasm32"))]
    device_status: Arc<DeviceStatus>,
    /// Source or final model bounds; used to fit canonical thumbnails.
    model_bounds: Option<([f32; 3], [f32; 3])>,
    has_visible_batch: bool,
    fog: bool,
    world: World,
    /// Minute of the day that places the sun over a streamed world.
    sun: Option<f32>,
    /// Whether cut ground stands out from the rest.
    highlight_cut: bool,
    /// Minute of the day of the sky behind the built-in render, and whether it has clouds
    /// underfoot. Not part of the shadow map's content.
    sky: Option<(f32, bool)>,
    /// Sky and orbit around a live diorama, in place of `sky`. Not part of the shadow map's
    /// content.
    diorama: Option<DaylightFrame>,
    /// Created by the first pass that draws a sky.
    daylight: OnceLock<Daylight>,
    /// Seconds of terrain motion so far; ages the shadow map.
    clock: f32,
    transition: ColumnTransition,
    /// The shader pack that replaces the built-in lighting in perspective views.
    pack: ScenePack,
    #[cfg(target_arch = "wasm32")]
    validation: Option<PackValidation>,
    /// Presentation and attachment targets shared by every fork of one scene.
    targets: Shared<Mutex<Targets>>,
    /// Process-unique identity recorded in the shared frame cache.
    id: u64,
    /// Bumped whenever the encoded image would change.
    revision: u64,
}

type RendererSlot = Option<PackRenderer>;

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
struct PackValidation {
    /// A different pack draws here until its first frame passes validation. An empty
    /// slot means it has not yet fit the viewport; committing it still replaces the old pack.
    replacement: Option<Box<RendererSlot>>,
    layers: Option<LayerRange>,
    layers_dirty: bool,
    checked_size: Option<(u32, u32)>,
    reduced_size: Option<(u32, u32)>,
    size_error: Option<String>,
    checks: Rc<PackChecks>,
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
struct PackChecks {
    pending: Cell<usize>,
    submitted: Cell<bool>,
    validated: Cell<bool>,
    error: OnceCell<String>,
}

#[cfg(target_arch = "wasm32")]
impl PackValidation {
    fn fits(
        &mut self,
        pack: &Pack,
        device: &wgpu::Device,
        size: (u32, u32),
        scene: &Scene,
    ) -> Result<bool, String> {
        if self.checked_size != Some(size) {
            self.checks.submitted.set(false);
            self.checks.validated.set(false);
            self.reduced_size = None;
            self.size_error = match PackRenderer::validate_web(pack, device, size, scene) {
                Ok(render_size) => {
                    self.reduced_size = (render_size != size).then_some(render_size);
                    None
                }
                Err(WebError::Size(message)) => Some(message),
                Err(WebError::Pack(message)) => return Err(message),
            };
            self.checked_size = Some(size);
        }
        Ok(self.size_error.is_none())
    }

    fn begin(device: &wgpu::Device) -> [wgpu::ErrorScopeGuard; 3] {
        use wgpu::ErrorFilter::{Internal, OutOfMemory, Validation};

        [Internal, OutOfMemory, Validation].map(|filter| device.push_error_scope(filter))
    }

    fn finish(&self, [internal, memory, validation]: [wgpu::ErrorScopeGuard; 3]) {
        // Pop before yielding so Rune's next submission cannot land in a pack's scopes.
        let scopes = [validation.pop(), memory.pop(), internal.pop()];
        let state = Rc::clone(&self.checks);
        state.pending.set(state.pending.get() + 1);
        wasm_bindgen_futures::spawn_local(async move {
            for scope in scopes {
                if let Some(error) = scope.await {
                    state.error.get_or_init(|| error.to_string());
                }
            }
            state.pending.set(state.pending.get() - 1);
            if state.pending.get() == 0 && state.submitted.get() && state.error.get().is_none() {
                state.validated.set(true);
            }
        });
    }
}

/// Snapshot of the last encoded frame, used to skip redundant GPU work.
#[derive(Clone, Copy, PartialEq)]
struct EncodedFrame {
    size: (u32, u32),
    grid: FrameCamera,
    scene: FrameCamera,
    grid_visible: bool,
    hidden_liquids: HiddenLiquids,
    revision: u64,
    pack: bool,
    #[cfg(not(target_arch = "wasm32"))]
    complete: bool,
    daylight: Option<DaylightFrame>,
}

/// Seconds between shadow redraws while columns move.
const SHADOW_INTERVAL: f32 = 0.1;
const OVERWORLD: i32 = 0;

/// What the shared shadow map currently holds.
#[derive(Clone, Copy)]
struct ShadowContent {
    scene: u64,
    revision: u64,
    animate: bool,
    section: Option<LayerRange>,
    hidden_liquids: HiddenLiquids,
    view: ShadowView,
    drawn: f32,
}

/// One extent's resolved image and lazy depth/MSAA attachments.
struct PresentationTarget {
    #[cfg(target_arch = "wasm32")]
    view: Rc<OwnedView>,
    #[cfg(not(target_arch = "wasm32"))]
    view: OwnedView,
    size: (u32, u32),
    attachments: OnceLock<(OwnedView, Option<OwnedView>)>,
}

impl PresentationTarget {
    fn new(texture: wgpu::Texture, size: (u32, u32)) -> Self {
        let view = OwnedView(texture.create_view(&Default::default()));
        #[cfg(target_arch = "wasm32")]
        let view = Rc::new(view);
        Self {
            view,
            size,
            attachments: OnceLock::new(),
        }
    }
}

#[cfg(target_arch = "wasm32")]
type FrameTarget = Rc<PresentationTarget>;
#[cfg(not(target_arch = "wasm32"))]
type FrameTarget = PresentationTarget;

/// Presentation targets and the last encoded frame, shared by forked scenes.
#[derive(Default)]
struct Targets {
    presentation: Option<FrameTarget>,
    /// Scene identity and snapshot of the frame currently in the presentation.
    content: Option<(u64, EncodedFrame)>,
    shadow: Option<ShadowContent>,
    /// Scene, layer and revision of the cut that `Pipelines::write_ground` last uploaded.
    ground: Option<(u64, i32, u64)>,
    /// The compiled shader pack of the scene drawn last, kept for the next one that uses it.
    pack: RendererSlot,
}

impl LiveScene {
    /// Builds the pipelines and an empty scene on the device Rune renders with.
    ///
    /// The scene never installs device callbacks: the device belongs to Rune,
    /// which keeps its own error and device-lost handlers. Upload waits still
    /// poll the device and report their own failures.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let samples = preferred_samples(device);
        Self {
            device: device.clone(),
            queue: queue.clone(),
            pipelines: Shared::new(Pipelines::new(
                device,
                queue,
                samples,
                TARGET_FORMAT,
                DEPTH_FORMAT,
            )),
            format: TARGET_FORMAT,
            samples,
            scene: None,
            #[cfg(not(target_arch = "wasm32"))]
            pages: pages::FilePages::default(),
            #[cfg(not(target_arch = "wasm32"))]
            device_status: DeviceStatus::passive(device.clone()),
            model_bounds: None,
            has_visible_batch: false,
            fog: false,
            world: World::Overworld,
            sun: None,
            highlight_cut: false,
            sky: None,
            diorama: None,
            daylight: OnceLock::new(),
            clock: 0.0,
            transition: ColumnTransition::default(),
            pack: ScenePack::default(),
            #[cfg(target_arch = "wasm32")]
            validation: None,
            targets: Shared::new(Mutex::new(Targets::default())),
            id: next_scene_id(),
            revision: 0,
        }
    }

    /// Starts an empty scene on the same device, pipelines, error status and
    /// shared presentation targets.
    ///
    /// Forking is cheap and installs no new callbacks, so a tab switch can
    /// hand a fresh scene to the new load while a cancelled job still drains
    /// into the old one. The fork owns no geometry until its own
    /// [`Self::prepare`] runs, and its first [`Self::encode`] renders into the
    /// targets shared with its parent.
    pub fn fork(&self) -> Self {
        Self {
            device: self.device.clone(),
            queue: self.queue.clone(),
            pipelines: Shared::clone(&self.pipelines),
            format: self.format,
            samples: self.samples,
            scene: None,
            #[cfg(not(target_arch = "wasm32"))]
            pages: pages::FilePages::default(),
            #[cfg(not(target_arch = "wasm32"))]
            device_status: Arc::clone(&self.device_status),
            model_bounds: None,
            has_visible_batch: false,
            fog: false,
            world: World::Overworld,
            sun: None,
            highlight_cut: false,
            sky: None,
            diorama: None,
            daylight: OnceLock::new(),
            clock: 0.0,
            transition: self.transition,
            pack: ScenePack::default(),
            #[cfg(target_arch = "wasm32")]
            validation: None,
            targets: Shared::clone(&self.targets),
            id: next_scene_id(),
            revision: 0,
        }
    }

    /// Starts an empty scene that can be encoded into the same command buffer as this one: it
    /// shares the compiled pipelines but has its own cameras and targets.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn sibling(&self) -> Self {
        Self {
            pipelines: Shared::new(self.pipelines.sibling(&self.device, &self.queue)),
            targets: Shared::default(),
            ..self.fork()
        }
    }

    /// Release the browser's cached viewport once the last preview fork has closed.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn release_targets(&mut self) {
        if let Some(targets) = Shared::get_mut(&mut self.targets) {
            *targets.get_mut() = Targets::default();
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn retain_frame(
        &self,
        encoder: &wgpu::CommandEncoder,
        target: Rc<PresentationTarget>,
        redraw: bool,
    ) {
        // Even a cached frame samples the presentation; Rune retains buffers but not textures.
        let draw = redraw.then(|| {
            let textures = self
                .scene
                .as_ref()
                .map(|scene| Rc::clone(&scene.texture_owners));
            (Shared::clone(&self.pipelines), textures)
        });
        encoder.on_submitted_work_done(move || drop((target, draw)));
    }

    /// Monotonic content revision, bumped by every call that can change the
    /// encoded image. The compositor may skip [`Self::encode`] while this and
    /// its own camera state are unchanged.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Largest texture extent this device accepts.
    pub fn max_texture_side(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }

    /// A staging-credit window sized for `workers` concurrent uploaders.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn upload_window(&self, workers: usize) -> Arc<UploadWindow> {
        Arc::new(UploadWindow::with_device(
            &self.device_status,
            workers.max(1),
        ))
    }

    /// Starts a new load and records the source bounds used to frame it.
    ///
    /// Any previously displayed geometry is dropped. Call once before the
    /// first [`Self::attach`] of a stream; the host fits its own camera from
    /// these bounds (or from [`Self::model_bounds`]).
    pub fn prepare(&mut self, min: [f32; 3], max: [f32; 3]) {
        self.scene = Some(Scene::new(self.device.clone(), self.queue.clone()));
        #[cfg(target_arch = "wasm32")]
        {
            self.validation = Some(PackValidation::default());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.pages = pages::FilePages::default();
        }
        self.model_bounds = Some((min, max));
        self.has_visible_batch = false;
        self.revision = self.revision.wrapping_add(1);
    }

    fn upload<T>(&mut self, write: impl FnOnce(&mut Scene, &Pipelines) -> T) -> Option<T> {
        let scene = self.scene.as_mut()?;
        #[cfg(target_arch = "wasm32")]
        let scopes = self.validation.as_mut().map(|state| {
            state.checked_size = None;
            PackValidation::begin(&self.device)
        });
        let result = write(scene, &self.pipelines);
        #[cfg(target_arch = "wasm32")]
        if let Some((state, scopes)) = self.validation.as_ref().zip(scopes) {
            state.finish(scopes);
        }
        Some(result)
    }

    fn expose_layers(&mut self, layers: Option<LayerRange>) {
        let Some(scene) = &mut self.scene else {
            return;
        };
        #[cfg(target_arch = "wasm32")]
        if let Some(state) = &mut self.validation {
            if state.layers == layers && !state.layers_dirty {
                return;
            }
            state.layers = layers;
            state.layers_dirty = false;
            state.checked_size = None;
            let scopes = PackValidation::begin(&self.device);
            scene.expose(layers);
            state.finish(scopes);
            return;
        }
        scene.expose(layers);
    }

    /// Appends one live batch through its upload permit and flushes staging.
    ///
    /// This never draws; the host encodes the next frame itself. A malformed
    /// batch clears the scene so a broken stream cannot leave partial geometry.
    pub fn attach(&mut self, batch: &MeshBatch, permit: UploadPermit) -> Result<(), RenderError> {
        self.attach_geometry(|scene, pipelines| {
            scene.attach_batch(pipelines, batch, permit)?;
            Ok(!batch.parts.is_empty())
        })
    }

    fn attach_geometry(
        &mut self,
        write: impl FnOnce(&mut Scene, &Pipelines) -> Result<bool, RenderError>,
    ) -> Result<(), RenderError> {
        let result = self
            .upload(write)
            .ok_or_else(|| RenderError::malformed_batch(t!("capture.batch_before_load")))?;
        let visible = match result {
            Ok(visible) => visible,
            Err(error) => {
                self.clear();
                return Err(error);
            }
        };
        #[cfg(target_arch = "wasm32")]
        if let Some(state) = &mut self.validation {
            state.layers_dirty = state.layers.is_some();
        }
        self.has_visible_batch |= visible;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    /// Attach a worker-delivered batch directly on the browser's GPU thread.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn attach_web(&mut self, batch: &MeshBatch) -> Result<(), RenderError> {
        self.attach(batch, UploadPermit::web(&self.device))
    }

    /// Convert a raw worker column before uploading its geometry and replacement patches.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn attach_web_column(&mut self, batch: &mut MeshBatch) -> Result<(), RenderError> {
        self.attach_geometry(|scene, pipelines| {
            scene.attach_web_column(pipelines, batch)?;
            Ok(scene.has_visible_batch())
        })
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn remove_web_columns(
        &mut self,
        removed: &[(i32, i32, i32)],
    ) -> Result<(), RenderError> {
        let Some(columns) = self.scene.as_mut().and_then(|s| s.columns.as_mut()) else {
            return Ok(());
        };
        let mut update = columns.remove(removed);
        let permit = UploadPermit::web(&self.device);
        self.has_visible_batch = false;
        self.attach_geometry(|scene, pipelines| {
            scene.update_terrain(pipelines, None, removed, &mut update, permit)?;
            Ok(scene.has_visible_batch())
        })
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn resolve_world_home(&self, camera: &mut Camera, initial: bool) {
        if let Some(columns) = self.scene.as_ref().and_then(|s| s.columns.as_ref()) {
            columns.resolve_home(camera, initial);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn pick_world(&mut self, camera: &Camera, pixel: [f32; 2]) -> Option<[f64; 3]> {
        self.scene.as_mut()?.columns.as_mut()?.pick(camera, pixel)
    }

    /// Publish column and patch replacements together. The scene takes
    /// ownership of the patch draw ranges after validation.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn update_terrain(
        &mut self,
        batch: Option<&MeshBatch>,
        removed: &[(i32, i32, i32)],
        update: &mut TerrainUpdate,
        permit: UploadPermit,
    ) -> Result<(), RenderError> {
        let scene = self
            .scene
            .as_mut()
            .ok_or_else(|| RenderError::malformed_batch(t!("capture.batch_before_load")))?;
        scene.update_terrain(&self.pipelines, batch, removed, update, permit)?;
        self.has_visible_batch = scene.has_visible_batch();
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    /// Finishes the schematic stream and adopts exact geometry bounds.
    pub fn finish(&mut self, metadata: &PreviewInfo) {
        if self.upload(|scene, _| scene.finish(metadata)).is_none() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.pages.finish();
        self.model_bounds = Some((metadata.min, metadata.max));
        self.revision = self.revision.wrapping_add(1);
    }

    /// Uploads one stream texture after [`Self::prepare`]. Batches attached
    /// later reuse the filled slot.
    pub fn upload_texture(&mut self, texture: &Texture) -> Result<(), RenderError> {
        self.upload(|scene, pipelines| scene.upload_texture(pipelines, texture))
            .ok_or_else(|| RenderError::malformed_batch(t!("capture.batch_before_load")))??;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    /// Uploads the PBR maps that line up with texture 0, after [`Self::prepare`].
    pub(crate) fn upload_materials(&mut self, maps: &MaterialMaps) -> Result<(), RenderError> {
        self.upload(|scene, _| scene.upload_materials(maps))
            .ok_or_else(|| RenderError::malformed_batch(t!("capture.batch_before_load")))??;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    /// Records what the geometry is meshed with, after [`Self::prepare`]. Shader packs take the
    /// game's other textures from it.
    pub(crate) fn set_resource_pack(&mut self, pack: Arc<ResourcePackSource>) {
        if let Some(scene) = &mut self.scene {
            scene.set_resource_pack(pack);
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Adopts the current model bounds while streaming; streamed scenes keep
    /// no ground grid.
    pub fn update_scene_bounds(&mut self, info: &PreviewInfo) {
        if self.scene.is_none() {
            return;
        }
        let bounds = (info.min, info.max);
        if self.model_bounds == Some(bounds) {
            return;
        }
        self.model_bounds = Some(bounds);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Drops all displayed geometry. The shared presentation and attachment
    /// targets are kept for the next [`Self::encode`], which clears them.
    pub fn clear(&mut self) {
        self.scene = None;
        #[cfg(target_arch = "wasm32")]
        {
            self.validation = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.pages = pages::FilePages::default();
        }
        self.model_bounds = None;
        self.has_visible_batch = false;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Source or final model bounds, once [`Self::prepare`] or [`Self::finish`]
    /// has recorded them.
    pub fn model_bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        self.model_bounds
    }

    /// Whether any attached batch has drawable parts.
    pub fn has_visible_batch(&self) -> bool {
        self.has_visible_batch
    }

    pub(crate) fn set_world_fog(&mut self, fog: bool) {
        if self.fog != fog {
            self.fog = fog;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    fn dimension(&self) -> i32 {
        match self.world {
            World::Overworld => OVERWORLD,
            World::Nether => -1,
            World::End => 1,
        }
    }

    pub(crate) fn set_world_sun(&mut self, minute: Option<f32>) {
        if self.sun != minute {
            self.sun = minute;
            if self.dimension() == OVERWORLD {
                self.revision = self.revision.wrapping_add(1);
            }
        }
    }

    pub(crate) fn set_highlight_cut(&mut self, highlight: bool) {
        if self.highlight_cut != highlight {
            self.highlight_cut = highlight;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Draws `background` behind the built-in Overworld render, in captures too. Other
    /// dimensions, [`WorldBackground::Original`] and no minute leave the background transparent.
    /// Shader packs draw their own sky.
    pub(crate) fn set_world_sky(&mut self, minute: Option<f32>, background: WorldBackground) {
        let floating_islands = match background {
            WorldBackground::Original => None,
            WorldBackground::Sky => Some(false),
            WorldBackground::FloatingIslands => Some(true),
        };
        self.sky = minute.zip(floating_islands);
    }

    /// Surrounds the live view with a sky and an orbiting sun. Captures leave them out.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_daylight(&mut self, frame: DaylightFrame) {
        self.diorama = Some(frame);
    }

    fn sky_settings(&self) -> Option<(f32, bool)> {
        self.sky.filter(|_| self.dimension() == OVERWORLD)
    }

    fn world_sky(&self, camera: &Camera) -> Option<DaylightFrame> {
        self.sky_settings().map(|(minute, floating_islands)| {
            DaylightFrame::world(camera, minute, floating_islands)
        })
    }

    fn daylight(&self) -> &Daylight {
        self.daylight.get_or_init(|| {
            self.pipelines
                .daylight(&self.device, self.samples, self.format)
        })
    }

    pub(crate) fn set_column_transition(&mut self, transition: ColumnTransition) {
        if self.transition != transition {
            self.transition = transition;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Sets the dimension for both built-in and pack lighting. A matching pack takes over
    /// perspective views once all geometry has the vertex layout packs read.
    pub(crate) fn set_shader_pack(&mut self, pack: Option<Arc<Pack>>, world: World, minute: f32) {
        #[cfg(target_arch = "wasm32")]
        {
            let mut targets = self.targets.lock();
            if pack.is_none() {
                // Explicit removal also clears a renderer cached by an earlier fork.
                targets.pack = None;
            }
            if !self.pack.matches(pack.as_ref())
                && let Some(state) = &mut self.validation
            {
                if self.pack.is_set() {
                    *state = PackValidation::default();
                }
                if let Some(pack) = &pack
                    && !targets.pack.as_ref().is_some_and(|r| r.is_for(pack))
                {
                    state.replacement = Some(Box::default());
                }
            }
        }
        if self.pack.set(pack, minute) || self.world != world {
            self.world = world;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Promote only the accepted candidate. Cancelling a build drops its private slot.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn commit_shader(&mut self) {
        if let Some(slot) = self.validation.as_mut().and_then(|s| s.replacement.take()) {
            self.targets.lock().pack = *slot;
        }
    }

    /// Bypasses the pack for both live frames and captures without dropping its GPU resources.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_shader_paused(&mut self, paused: bool) {
        if self.pack.paused != paused {
            self.pack.paused = paused;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Whether the shader pack wants more frames of an unchanged scene, for effects that build up
    /// over time.
    pub(crate) fn pack_settling(&self) -> bool {
        self.pack.is_settling()
    }

    /// The first WebGPU upload failure or the error that stopped the shader pack.
    pub(crate) fn pack_error(&self) -> Option<&str> {
        #[cfg(target_arch = "wasm32")]
        if let Some(error) = self.validation.as_ref().and_then(|s| s.checks.error.get()) {
            return Some(error);
        }
        self.pack.error()
    }

    /// The pack remains selected but cannot draw at the current viewport size.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn pack_size_error(&self) -> Option<&str> {
        self.validation.as_ref()?.size_error.as_deref()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn pack_reduced_size(&self) -> Option<(u32, u32)> {
        self.validation.as_ref()?.reduced_size
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn pack_pending(&self) -> bool {
        self.validation
            .as_ref()
            .is_some_and(|state| state.checks.pending.get() != 0)
    }

    /// At least one perspective frame of this pack passed WebGPU validation.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn pack_validated(&self) -> bool {
        self.pack_error().is_none()
            && self
                .validation
                .as_ref()
                .is_some_and(|state| state.checks.validated.get())
    }

    /// Advances both animation clocks. Browser hosts also need to request the final settled
    /// frame, whereas the desktop compositor is already drawing the current frame.
    pub(crate) fn advance_terrain(&mut self, dt: f32, reduced_motion: bool) -> bool {
        self.pack.pass_time(dt);
        let Some(scene) = &mut self.scene else {
            return false;
        };
        self.clock += dt;
        let changed = scene.advance(dt, reduced_motion, self.transition);
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        scene.animating() || (cfg!(target_arch = "wasm32") && changed)
    }

    /// The camera of the scene pass for a target this many pixels high.
    fn scene_frame(&self, camera: &Camera, height: u32) -> FrameCamera {
        let mut frame = camera.frame_camera(false);
        if self.highlight_cut && camera.is_world() && camera.section().is_some() {
            let [_, middle] = camera.viewport_center();
            frame.section[3] = CUT_LINE * height as f32 / (middle * 2.0);
        }
        frame
    }

    fn write_ground(&self, content: &mut Option<(u64, i32, u64)>, camera: &Camera) {
        let Some((scene, cut)) = self.scene.as_ref().zip(camera.section()) else {
            return;
        };
        let next = (self.id, cut.high, scene.ground_revision());
        if self.highlight_cut && camera.is_world() && content.replace(next) != Some(next) {
            (self.pipelines).write_ground(&self.queue, &scene.ground(cut.high));
        }
    }

    fn encoded_frame(
        &self,
        size: (u32, u32),
        camera: &Camera,
        scene: FrameCamera,
        pack: bool,
    ) -> EncodedFrame {
        EncodedFrame {
            size,
            grid: camera.frame_camera(true),
            scene,
            grid_visible: camera.grid_visible(),
            hidden_liquids: camera.hidden_liquids(),
            revision: self.revision,
            pack,
            #[cfg(not(target_arch = "wasm32"))]
            complete: self.pages.complete(),
            daylight: self
                .diorama
                .or_else(|| if pack { None } else { self.world_sky(camera) }),
        }
    }

    /// Encodes the scene at `size` and returns an owned clone of the
    /// premultiplied sRGB view to blit. Without a sky, empty and loading scenes
    /// produce a transparent view, so the UI backdrop shows through and readback
    /// can preserve coverage.
    ///
    /// Presentation and depth/MSAA targets are shared with every fork. The
    /// presentation target has `TEXTURE_BINDING | COPY_SRC` usage, so the Rune
    /// compositor samples it directly and exports can still copy it; it is
    /// replaced only when the size changes. Attachments are created lazily on
    /// the first encode with a visible batch or a sky for the current size.
    ///
    /// If the shared presentation already holds this scene's frame at the same
    /// size, both camera frames, grid visibility, hidden liquids, daylight and
    /// [`Self::revision`], no commands are recorded and the second item is
    /// `false`. Encoding any other scene overwrites the cache.
    ///
    /// A shader pack draws in its own submission ahead of `encoder`. Failed packs fall
    /// back to built-in lighting as soon as the device reports the error. On the web,
    /// a pack may return a smaller view to fit the device budget.
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        size: (u32, u32),
        camera: &Camera,
    ) -> Result<(wgpu::TextureView, bool), RenderError> {
        #[cfg(not(target_arch = "wasm32"))]
        self.device_status.check().map_err(RenderError::Device)?;
        let size = backing_size(size, self.max_texture_side());
        #[cfg(not(target_arch = "wasm32"))]
        let scene_frame = self.scene_frame(camera, size.1);
        #[cfg(not(target_arch = "wasm32"))]
        if !self.request_pages(camera, scene_frame) {
            let mut targets = self.targets.lock();
            if targets
                .content
                .is_some_and(|(id, last)| id == self.id && last.complete)
                && let Some(target) = &targets.presentation
            {
                return Ok((target.view.clone(), false));
            }
            // Never show a different tab or a partially loaded frame. A new
            // WebGPU texture reads as transparent until the first draw.
            if targets.content.is_some() {
                targets.presentation = None;
            }
            targets.ensure_presentation(&self.device, self.format, size);
            let target = targets.presentation.as_ref().expect("presentation ensured");
            return Ok((target.view.clone(), true));
        }
        #[cfg(target_arch = "wasm32")]
        self.expose_layers(camera.drawn_layers());
        let pack = self.pack.drawing(self.world, camera, self.scene.as_ref());
        #[cfg(target_arch = "wasm32")]
        let pack = pack.filter(|pack| {
            let state = self.validation.as_mut().expect("selected shader");
            if state.checks.error.get().is_some() {
                return false;
            }
            let scene = self.scene.as_ref().expect("drawable scene");
            match state.fits(pack, &self.device, size, scene) {
                Ok(fits) => fits,
                Err(message) => {
                    self.pack.fail(message);
                    false
                }
            }
        });
        #[cfg(target_arch = "wasm32")]
        let size = if pack.is_some() {
            self.pack_reduced_size().unwrap_or(size)
        } else {
            size
        };
        #[cfg(target_arch = "wasm32")]
        let scene_frame = self.scene_frame(camera, size.1);
        let mut content = self.encoded_frame(size, camera, scene_frame, pack.is_some());
        let mut targets = self.targets.lock();
        #[cfg(target_arch = "wasm32")]
        {
            let replacement = self
                .validation
                .as_mut()
                .and_then(|state| state.replacement.as_deref_mut());
            // A suspended or superseded view need not keep its frame buffers and scene
            // bindings alive. The compiled pipelines can draw again with a fresh view.
            if (pack.is_none() || replacement.is_some())
                && let Some(renderer) = &mut targets.pack
            {
                renderer.release_view();
            }
            if pack.is_none()
                && let Some(renderer) = replacement.and_then(Option::as_mut)
            {
                renderer.release_view();
            }
        }
        targets.ensure_presentation(&self.device, self.format, size);
        let unchanged = targets
            .content
            .as_ref()
            .is_some_and(|(id, last)| *id == self.id && *last == content);
        // Different viewport sizes can round to the same scaled target. A new
        // preflight still needs a submission for its validation scopes.
        #[cfg(target_arch = "wasm32")]
        let unchanged = unchanged
            && (pack.is_none()
                || self
                    .validation
                    .as_ref()
                    .is_some_and(|s| s.checks.submitted.get()));
        // Don't spend settling frames on a submission WebGPU hasn't validated yet.
        #[cfg(target_arch = "wasm32")]
        let waiting = unchanged && self.pack_pending();
        #[cfg(not(target_arch = "wasm32"))]
        let waiting = false;
        let unchanged = waiting || !self.pack.wants_frame(pack.is_some(), !unchanged);
        if pack.is_some() {
            targets.release_attachments();
        }
        let target = targets.presentation.as_ref().expect("presentation ensured");
        #[cfg(target_arch = "wasm32")]
        self.retain_frame(encoder, Rc::clone(target), !unchanged);
        if unchanged {
            return Ok((target.view.0.clone(), false));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.pack.is_set() || self.pack_error().is_some() {
                targets.pack = None;
            }
            if let Some(scene) = &mut self.scene {
                scene.expose(camera.drawn_layers());
            }
        }
        if let (Some(pack), Some(scene)) = (pack, &mut self.scene) {
            #[cfg(target_arch = "wasm32")]
            let scopes = PackValidation::begin(&self.device);
            scene.sort_blended(camera.eye_position());
            let target = targets
                .presentation
                .as_ref()
                .expect("the presentation target was just ensured");
            let view = target.view.0.clone();
            let frame = self
                .pack
                .frame(self.id, self.model_bounds.unwrap_or_default());
            #[cfg(target_arch = "wasm32")]
            let slot = self
                .validation
                .as_mut()
                .expect("selected shader")
                .replacement
                .as_deref_mut()
                .unwrap_or(&mut targets.pack);
            #[cfg(not(target_arch = "wasm32"))]
            let slot = &mut targets.pack;
            let drawn = PackRenderer::shared(slot, &self.device, &self.queue, &pack)
                .and_then(|renderer| renderer.draw(&view, size, camera, scene, &frame));
            #[cfg(target_arch = "wasm32")]
            {
                if drawn.is_err()
                    && let Some(renderer) = slot
                {
                    renderer.release_view();
                }
                let state = self.validation.as_ref().expect("selected shader");
                state.checks.submitted.set(drawn.is_ok());
                state.finish(scopes);
            }
            match drawn {
                Ok(()) => {
                    targets.content = Some((self.id, content));
                    return Ok((view, true));
                }
                Err(error) => {
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        targets.pack = None;
                    }
                    content.pack = false;
                    self.pack.fail(error);
                    content.daylight = self.diorama.or_else(|| self.world_sky(camera));
                }
            }
        }
        self.pipelines
            .write_cameras(&self.queue, content.grid, scene_frame);
        self.write_ground(&mut targets.ground, camera);
        if let Some(frame) = &content.daylight {
            self.daylight().write(&self.queue, frame);
        }
        let sun = self.encode_shadow(encoder, &mut targets.shadow, camera, true);
        self.pipelines.write_environment(
            &self.queue,
            self.dimension(),
            self.fog.then_some(camera),
            self.transition,
            sun.as_ref().map(|(view, frame)| (view, frame)),
        );
        let target = targets
            .presentation
            .as_ref()
            .expect("the presentation target was just ensured");
        self.encode_pass(encoder, target, camera, true)?;
        let view = target.view.0.clone();
        targets.content = Some((self.id, content));
        Ok((view, true))
    }

    #[cfg(target_arch = "wasm32")]
    fn capture_uses_pack(&self, camera: &Camera) -> bool {
        self.pack.is_set() && !camera.is_orthographic() && self.pack_size_error().is_none()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn can_capture(&self, size: (u32, u32), camera: &Camera) -> bool {
        if !self.has_visible_batch {
            return false;
        }
        if !self.capture_uses_pack(camera) {
            return true;
        }
        if !self.pack_validated() || self.pack_pending() || self.pack_settling() {
            return false;
        }
        let size = backing_size(size, self.max_texture_side());
        self.targets
            .lock()
            .content
            .as_ref()
            .is_some_and(|(id, last)| {
                *id == self.id
                    && *last
                        == self.encoded_frame(size, camera, self.scene_frame(camera, size.1), true)
            })
    }

    /// Renders the scene into a one-shot capture target and submits the copy.
    ///
    /// The caller reads back the job outside the render lock. The presentation
    /// texture, its MSAA/depth attachments and the host camera
    /// are untouched; only the shared camera and environment uniforms, the scene's sky
    /// uniform and the shadow map are rewritten, and the next scene pass refreshes them before
    /// it draws. Browser pack captures copy the settled, validated presentation directly.
    pub fn capture(
        &mut self,
        size: (u32, u32),
        camera: &Camera,
    ) -> Result<CaptureJob, RenderError> {
        #[cfg(not(target_arch = "wasm32"))]
        self.device_status.check().map_err(RenderError::Device)?;
        if !self.has_visible_batch || self.scene.is_none() {
            return Err(RenderError::Capture(t!("capture.no_preview").into()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.require_capture_pages(camera)?;
        let (width, height) = backing_size(size, self.max_texture_side());
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let stride = padded_stride(width)
            .ok_or_else(|| RenderError::Capture(t!("capture.row_too_wide").into()))?;
        let bytes = u64::from(stride)
            .checked_mul(u64::from(height))
            .ok_or_else(|| RenderError::Capture(t!("capture.too_large").into()))?;
        if bytes > self.device.limits().max_buffer_size {
            return Err(RenderError::Capture(t!("capture.device_limit").into()));
        }
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("preview capture"),
            });
        let target = self.capture_target(&mut encoder, extent, camera)?;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("preview capture readback"),
            size: bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: target.view.texture(),
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(height),
                },
            },
            extent,
        );
        #[cfg(target_arch = "wasm32")]
        self.retain_frame(&encoder, target, true);
        self.queue.submit(Some(encoder.finish()));
        Ok(CaptureJob::new(
            #[cfg(not(target_arch = "wasm32"))]
            self.device.clone(),
            buffer,
            width,
            height,
            stride,
            self.format,
        ))
    }

    fn capture_target(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        extent: wgpu::Extent3d,
        camera: &Camera,
    ) -> Result<FrameTarget, RenderError> {
        let (width, height) = (extent.width, extent.height);
        #[cfg(target_arch = "wasm32")]
        if self.capture_uses_pack(camera) {
            if !self.can_capture((width, height), camera) {
                return Err(RenderError::Capture(t!("capture.no_preview").into()));
            }
            return Ok(Rc::clone(
                self.targets
                    .lock()
                    .presentation
                    .as_ref()
                    .expect("validated frame"),
            ));
        }
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("preview capture"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target = PresentationTarget::new(target, (width, height));
        // The live view may not have drawn from here yet.
        self.expose_layers(camera.drawn_layers());
        self.encode_capture(encoder, &target, camera)?;
        #[cfg(target_arch = "wasm32")]
        let target = Rc::new(target);
        Ok(target)
    }

    /// Draws a capture with the same lighting as the live frame.
    fn encode_capture(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &PresentationTarget,
        camera: &Camera,
    ) -> Result<(), RenderError> {
        let size = target.size;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pack) = self.pack.drawing(self.world, camera, self.scene.as_ref())
            && let Some(scene) = &mut self.scene
        {
            scene.sort_blended(camera.eye_position());
            let frame = self
                .pack
                .frame(self.id, self.model_bounds.unwrap_or_default());
            return PackRenderer::shared(
                &mut self.targets.lock().pack,
                &self.device,
                &self.queue,
                &pack,
            )
            .and_then(|renderer| renderer.capture(&target.view, size, camera, scene, &frame))
            .map_err(RenderError::Capture);
        }
        self.pipelines.write_cameras(
            &self.queue,
            camera.frame_camera(true),
            self.scene_frame(camera, size.1),
        );
        self.write_ground(&mut self.targets.lock().ground, camera);
        if let Some(frame) = self.world_sky(camera) {
            self.daylight().write(&self.queue, &frame);
        }
        let sun = self.encode_shadow(encoder, &mut self.targets.lock().shadow, camera, false);
        self.pipelines.write_environment(
            &self.queue,
            self.dimension(),
            None,
            ColumnTransition::default(),
            sun.as_ref().map(|(view, frame)| (view, frame)),
        );
        self.encode_pass(encoder, target, camera, false)
    }

    /// Redraws the shared shadow map when `content` is out of date, and returns the sun's
    /// view for the scene pass. `None` without a sun.
    fn encode_shadow(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        content: &mut Option<ShadowContent>,
        camera: &Camera,
        animate: bool,
    ) -> Option<(ShadowView, FrameCamera)> {
        if self.dimension() != OVERWORLD {
            return None;
        }
        let scene = self.scene.as_ref()?;
        let view = ShadowView::new(self.sun?, camera)?;
        let frame = view.frame(camera.frame_camera(false));
        let section = camera.section();
        let hidden_liquids = camera.hidden_liquids();
        let moving = animate && scene.animating();
        let current = content.is_some_and(|last| {
            last.scene == self.id
                && last.animate == animate
                && last.section == section
                && last.hidden_liquids == hidden_liquids
                && last.view == view
                && (last.revision == self.revision
                    || moving && self.clock - last.drawn < SHADOW_INTERVAL)
        });
        if !current {
            *content = Some(ShadowContent {
                scene: self.id,
                revision: self.revision,
                animate,
                section,
                hidden_liquids,
                view,
                drawn: self.clock,
            });
            let map = self
                .pipelines
                .begin_shadow(&self.device, &self.queue, &frame);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sun shadows"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: map,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let frustum = Frustum::from_view_projection(&frame.view_projection, frame.offset);
            scene.draw_shadows(&self.pipelines, &mut pass, camera, frustum, animate);
        }
        Some((view, frame))
    }

    /// Encodes the clear and scene into `target`, resolving MSAA when enabled.
    fn encode_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &PresentationTarget,
        camera: &Camera,
        animate: bool,
    ) -> Result<(), RenderError> {
        let diorama = self.diorama.as_ref().filter(|_| animate);
        let daylight =
            (diorama.is_some() || self.sky_settings().is_some()).then(|| self.daylight());
        let scene = self
            .scene
            .as_ref()
            .filter(|scene| self.has_visible_batch || (animate && scene.animating()));
        let attachments = (scene.is_some() || daylight.is_some()).then(|| {
            target
                .attachments
                .get_or_init(|| attachments(&self.device, target.size, self.format, self.samples))
        });
        let depth = attachments.map(|(depth, _)| &depth.0);
        let color = attachments.and_then(|(_, color)| color.as_deref());
        let target = &target.view.0;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("schematic render"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color.unwrap_or(target),
                depth_slice: None,
                resolve_target: color.map(|_| target),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: if color.is_some() {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            })],
            depth_stencil_attachment: depth.map(|view| wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(daylight) = daylight {
            daylight.draw_behind(&mut pass);
        }
        if let Some(scene) = scene {
            scene.draw_frame(&self.pipelines, &mut pass, camera, animate, self.transition)?;
        }
        if let (Some(daylight), Some(frame)) = (daylight, diorama) {
            daylight.draw_around(&mut pass, frame);
        }
        Ok(())
    }
}

impl Targets {
    fn release_attachments(&mut self) {
        let target = self.presentation.as_mut().expect("presentation ensured");
        if target.attachments.get().is_none() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        target.attachments.take();
        #[cfg(target_arch = "wasm32")]
        if let Some(target) = Rc::get_mut(target) {
            target.attachments.take();
        } else {
            // In-flight built-in frames still own their attachments until submission completes.
            *target = Rc::new(PresentationTarget {
                view: Rc::clone(&target.view),
                size: target.size,
                attachments: OnceLock::new(),
            });
        }
    }

    /// Reuses the presentation texture at `size`, replacing it (and dropping
    /// stale attachments and cached frame) only when the effect size changes.
    fn ensure_presentation(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) {
        if self
            .presentation
            .as_ref()
            .is_some_and(|target| target.size == size)
        {
            return;
        }
        self.presentation = None;
        self.content = None;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("preview presentation"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target = PresentationTarget::new(texture, size);
        #[cfg(target_arch = "wasm32")]
        let target = Rc::new(target);
        self.presentation = Some(target);
    }
}

/// Builds depth and MSAA attachments for one target extent.
fn attachments(
    device: &wgpu::Device,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
    samples: u32,
) -> (OwnedView, Option<OwnedView>) {
    let (width, height) = (width.max(1), height.max(1));
    let depth = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("depth view"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default());
    let color = (samples > 1).then(|| {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("multisample color view"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default())
    });
    (OwnedView(depth), color.map(OwnedView))
}

/// Use 4x MSAA only when both attachments support it.
fn preferred_samples(device: &wgpu::Device) -> u32 {
    let features = device.features();
    if [TARGET_FORMAT, DEPTH_FORMAT].into_iter().all(|format| {
        format
            .guaranteed_format_features(features)
            .flags
            .sample_count_supported(4)
    }) {
        4
    } else {
        1
    }
}

/// Renders a scene into an opaque square sRGB texture with the default fitted
/// orientation and submits a copy for readback. The grid is omitted: browser
/// thumbnails show only the model. Camera uniforms are left holding this
/// canonical frame; callers sharing them with a live view must restore.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn capture_scene_thumbnail(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipelines: &Pipelines,
    format: wgpu::TextureFormat,
    samples: u32,
    side: u32,
    (min, max): ([f32; 3], [f32; 3]),
    scene: &Scene,
) -> Result<CaptureJob, RenderError> {
    let side = side.clamp(1, device.limits().max_texture_dimension_2d);
    let mut camera = Camera::new();
    camera.set_model_bounds(min, max);
    camera.resize(side as f32, side as f32);
    let frame = camera.frame_camera(false);
    let extent = wgpu::Extent3d {
        width: side,
        height: side,
        depth_or_array_layers: 1,
    };
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("thumbnail color"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let (depth, multisample) = attachments(device, (side, side), format, samples);
    let stride = padded_stride(side)
        .ok_or_else(|| RenderError::Capture(t!("capture.thumbnail.row_too_wide").into()))?;
    let bytes = u64::from(stride)
        .checked_mul(u64::from(side))
        .ok_or_else(|| RenderError::Capture(t!("capture.thumbnail.too_large").into()))?;
    if bytes > device.limits().max_buffer_size {
        return Err(RenderError::Capture(
            t!("capture.thumbnail.device_limit").into(),
        ));
    }
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("thumbnail readback"),
        size: bytes,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    pipelines.write_cameras(queue, frame, frame);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("thumbnail capture"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("thumbnail render"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: multisample.as_deref().unwrap_or(&view),
                depth_slice: None,
                resolve_target: multisample.as_ref().map(|_| &view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: THUMBNAIL_CLEAR[0],
                        g: THUMBNAIL_CLEAR[1],
                        b: THUMBNAIL_CLEAR[2],
                        a: 1.0,
                    }),
                    store: if multisample.is_some() {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(0.0, 0.0, side as f32, side as f32, 0.0, 1.0);
        scene.draw(pipelines, &mut pass, &camera)?;
    }
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(side),
            },
        },
        extent,
    );
    queue.submit(Some(encoder.finish()));
    Ok(CaptureJob::new(
        device.clone(),
        buffer,
        side,
        side,
        stride,
        format,
    ))
}

/// Reusable square thumbnail renderer for the browse grid.
///
/// It owns the same pipeline family and streaming scene as a live renderer,
/// accepts decoded batches, and captures one canonical square image with no
/// presentation state or host camera. [`Self::from_device`] builds one on a
/// shared device; [`Self::new`] requests a headless device of its own.
#[cfg(not(target_arch = "wasm32"))]
pub struct ThumbnailRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipelines: Pipelines,
    format: wgpu::TextureFormat,
    samples: u32,
    scene: Scene,
    uploads: Arc<UploadWindow>,
    status: Arc<DeviceStatus>,
    bounds: Option<([f32; 3], [f32; 3])>,
    has_geometry: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl ThumbnailRenderer {
    /// Requests a dedicated headless device (Metal on macOS, Vulkan on Linux,
    /// DX12 on Windows) and starts an empty scene. This crate owns that device,
    /// so it also installs the device error and device-lost handlers.
    pub fn new() -> Result<Self, RenderError> {
        let (device, queue, _adapter) = request_headless_device()?;
        Ok(Self::with_status(
            &device,
            &queue,
            DeviceStatus::new(device.clone()),
        ))
    }

    /// Builds pipelines and a scene on an existing device and queue without
    /// touching its device callbacks, for a device shared with Rune or a live
    /// scene.
    pub fn from_device(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self::with_status(device, queue, DeviceStatus::passive(device.clone()))
    }

    fn with_status(device: &wgpu::Device, queue: &wgpu::Queue, status: Arc<DeviceStatus>) -> Self {
        let samples = preferred_samples(device);
        let pipelines = Pipelines::new(device, queue, samples, TARGET_FORMAT, DEPTH_FORMAT);
        let scene = Scene::new(device.clone(), queue.clone());
        let uploads = Arc::new(UploadWindow::with_device(&status, 1));
        Self {
            device: device.clone(),
            queue: queue.clone(),
            pipelines,
            format: TARGET_FORMAT,
            samples,
            scene,
            uploads,
            status,
            bounds: None,
            has_geometry: false,
        }
    }

    /// Largest texture extent this device accepts; the stream uses it to size
    /// decoded batches before upload.
    pub fn max_texture_side(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }

    /// Selects the bounds that fit the canonical camera, once source or final
    /// geometry bounds are known.
    pub fn prepare(&mut self, min: [f32; 3], max: [f32; 3]) {
        self.bounds = Some((min, max));
    }

    /// Clears the scene so the same device, pipelines and credit window can
    /// render another neighbor. Call only after the previous capture finished.
    pub fn reset(&mut self) {
        self.scene = Scene::new(self.device.clone(), self.queue.clone());
        self.bounds = None;
        self.has_geometry = false;
    }

    /// Uploads one streamed batch through this renderer's one-credit window,
    /// waiting through the same bounded credit and staging-byte admission as
    /// the live scene while checking `current` before every wait. No GPU
    /// allocation happens before admission.
    pub fn attach_checked(
        &mut self,
        batch: &MeshBatch,
        current: impl Fn() -> Result<(), String>,
    ) -> Result<(), RenderError> {
        let bytes = batch
            .textures
            .iter()
            .try_fold(batch.geometry.len(), |bytes, texture| {
                bytes.checked_add(texture.pixels.len())
            })
            .ok_or_else(|| RenderError::malformed_batch(t!("capture.thumbnail.upload_overflow")))?;
        let permit = self
            .uploads
            .acquire(bytes, &current)
            .map_err(RenderError::Device)?;
        self.scene.attach_batch(&self.pipelines, batch, permit)?;
        if !batch.parts.is_empty() {
            self.has_geometry = true;
        }
        Ok(())
    }

    /// Waits for every submitted upload to complete, checking `current` while
    /// waiting. Call before capturing after a large stream.
    pub fn drain_checked(
        &mut self,
        current: impl Fn() -> Result<(), String>,
    ) -> Result<(), RenderError> {
        self.uploads.drain(&current).map_err(RenderError::Device)
    }

    /// Finishes the stream with final geometry bounds. The thumbnail omits the
    /// grid, so no grid geometry is built.
    pub fn finish(&mut self, metadata: &PreviewInfo) {
        self.bounds = Some((metadata.min, metadata.max));
    }

    /// Submits one square canonical capture after draining pending uploads,
    /// checking `current` while waiting for a large stream's uploads. Wait for
    /// [`CaptureJob::finish`] outside any caller lock.
    pub fn begin_capture_checked(
        &mut self,
        side: u32,
        current: impl Fn() -> Result<(), String>,
    ) -> Result<CaptureJob, RenderError> {
        self.status.check().map_err(RenderError::Device)?;
        self.drain_checked(current)?;
        let bounds = self
            .bounds
            .ok_or_else(|| RenderError::Capture(t!("capture.thumbnail.bounds_pending").into()))?;
        if !self.has_geometry {
            return Err(RenderError::Capture(
                t!("capture.thumbnail.no_geometry").into(),
            ));
        }
        capture_scene_thumbnail(
            &self.device,
            &self.queue,
            &self.pipelines,
            self.format,
            self.samples,
            side,
            bounds,
            &self.scene,
        )
    }
}

/// Requests the platform adapter and device used by a headless thumbnail
/// renderer.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_headless_device()
-> Result<(wgpu::Device, wgpu::Queue, wgpu::Adapter), RenderError> {
    let (backends, backend_label) = headless_backend();
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backends;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::default(),
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|_| {
        RenderError::Initialization(t!("capture.backend_unavailable", backend = backend_label))
    })?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("schematic offscreen renderer"),
        required_features: wgpu::Features::empty(),
        required_limits: headless_limits(&adapter),
        memory_hints: wgpu::MemoryHints::Performance,
        ..Default::default()
    }))
    .map_err(|error| RenderError::Initialization(t!("capture.device_init", error = error)))?;
    Ok((device, queue, adapter))
}

#[cfg(not(target_arch = "wasm32"))]
fn headless_limits(adapter: &wgpu::Adapter) -> wgpu::Limits {
    let adapter_limits = adapter.limits();
    let max_buffer_size = adapter_limits.max_buffer_size;
    let mut limits = wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter_limits);
    limits.max_buffer_size = max_buffer_size;
    limits
}

#[cfg(not(target_arch = "wasm32"))]
fn headless_backend() -> (wgpu::Backends, &'static str) {
    cfg_select! {
        windows => (wgpu::Backends::DX12, "Direct3D 12"),
        target_os = "linux" => (wgpu::Backends::VULKAN, "Vulkan"),
        target_os = "macos" => (wgpu::Backends::METAL, "Metal"),
        _ => (wgpu::Backends::PRIMARY, t!("capture.graphics_backend")),
    }
}

fn backing_size((width, height): (u32, u32), max_dimension: u32) -> (u32, u32) {
    (
        width.clamp(1, max_dimension),
        height.clamp(1, max_dimension),
    )
}

/// Rounds a row of RGBA pixels up to the copy alignment.
fn padded_stride(width: u32) -> Option<u32> {
    let bytes = u64::from(width) * 4;
    let aligned = bytes.checked_add(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) - 1)?
        & !u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT - 1);
    u32::try_from(aligned).ok()
}

/// Matches the camera buffer size to `FrameCamera::encode`.
const _: () = {
    assert!(CAMERA_UNIFORM_BYTES == 96, "camera uniform layout drifted");
};

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod tests {
    use super::{LiveScene, backing_size, padded_stride};
    use crate::preferences::WorldBackground;
    use crate::render::camera::{Camera, Preset};
    use crate::terrain::{Caps, Cells, TerrainUpdate};
    use litematica_preview_core::{
        CapRange, CutGroup, CutSide, Liquid, MeshBatch, MeshPart, PartClass, PreviewInfo, Texture,
    };
    use litematica_shaderpack::source::World;
    use litematica_viewer::{HiddenLiquids, LayerRange};
    use rune::wgpu;

    pub(crate) const SIDE: u32 = 256;

    /// A grey column with one part per `([low, high], layer)`: a square between those block
    /// edges on both axes, facing up from the top of a layer in `0..=4`.
    pub(crate) fn column((x, z): (i32, i32), squares: &[([f32; 2], i32)]) -> MeshBatch {
        let origin = [x as f32 * 16.0 - 0.5, 0.5, z as f32 * 16.0 - 0.5];
        let extent = [16.0, 4.0, 16.0];
        let max = std::array::from_fn(|axis| origin[axis] + extent[axis]);
        let mut geometry = Vec::new();
        let mut parts = Vec::new();
        for &([low, high], layer) in squares {
            let vertex_offset = geometry.len();
            for [x, z] in [[low, low], [low, high], [high, high], [high, low]] {
                for (value, extent) in [x, layer as f32, z].into_iter().zip(extent) {
                    let value = (value / extent * 65535.0).round() as u16;
                    geometry.extend_from_slice(&value.to_le_bytes());
                }
                geometry.extend_from_slice(&[0; 10]);
                geometry.extend_from_slice(&[0, 127, 0, 0]);
                geometry.extend_from_slice(&[255; 4]);
            }
            let index_offset = geometry.len();
            for index in [0u16, 1, 2, 0, 2, 3] {
                geometry.extend_from_slice(&index.to_le_bytes());
            }
            parts.push(MeshPart {
                vertex_offset,
                index_offset,
                vertex_count: 4,
                index_count: 6,
                index_size: 2,
                alpha_mode: 0,
                texture_index: 0,
                cut_side: CutSide::None,
                cut_group: CutGroup::None,
                min: origin,
                max,
                liquid: None,
                cap: false,
                class: PartClass::Terrain,
            });
        }
        MeshBatch {
            geometry,
            vertex_stride: 24,
            vertex_count: parts.len() as u32 * 4,
            index_count: parts.len() as u32 * 6,
            parts,
            textures: vec![Texture {
                index: 0,
                width: 1,
                height: 1,
                pixels: vec![128, 128, 128, 255],
                repeat: false,
            }],
            origin,
            extent,
            source_min: origin,
            source_max: max,
            chunk_coord: Some((x, 0, z)),
            caps: Vec::new(),
            shaded_caps: None,
            info: PreviewInfo {
                min: origin,
                max,
                ..PreviewInfo::default()
            },
        }
    }

    /// Looks straight down at the middle `span` blocks of a column.
    fn overhead((x, z): (i32, i32), span: f32) -> Camera {
        let mut camera = Camera::new();
        camera.resize(SIDE as f32, SIDE as f32);
        let focus = [x as f32 * 16.0 + 7.5, 0.5, z as f32 * 16.0 + 7.5];
        camera.set_world(focus, span, true);
        camera.preset(Preset::Top);
        camera
    }

    pub(crate) fn load(gpu: &rune::Gpu, batch: &MeshBatch, caps: Caps) -> LiveScene {
        let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
        scene.prepare(batch.info.min, batch.info.max);
        attach(&mut scene, batch, caps);
        scene
    }

    fn attach(scene: &mut LiveScene, batch: &MeshBatch, caps: Caps) {
        let bytes = batch.geometry.len() + caps.instances.len() + 4;
        let permit = scene
            .upload_window(1)
            .acquire(bytes, &|| Ok(()))
            .expect("an empty window admits the batch");
        let mut update = TerrainUpdate {
            caps,
            ..TerrainUpdate::default()
        };
        scene
            .update_terrain(Some(batch), &[], &mut update, permit)
            .expect("the batch is well formed");
    }

    pub(crate) fn capture(scene: &mut LiveScene, camera: &Camera) -> Vec<u8> {
        let job = scene.capture((SIDE, SIDE), camera).unwrap();
        job.finish().unwrap().into_rgba()
    }

    #[test]
    fn a_replayed_file_view_matches_resident_pixels_and_never_exports_a_hole() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut reference = LiveScene::new(&gpu.device, &gpu.queue);
        let mut paged = reference.fork();
        let mut batches = [0, 20].map(|x| column((x, 0), &[([0.0, 16.0], 0)]));
        batches[1].parts[0].texture_index = 1;
        batches[1].textures[0].index = 1;
        batches[1].textures[0].pixels = vec![255, 32, 32, 255];
        let bounds = PreviewInfo {
            min: batches[0].info.min,
            max: batches[1].info.max,
            ..PreviewInfo::default()
        };
        let window = paged.upload_window(4);
        let permit = |batch: &MeshBatch| {
            let bytes = batch.geometry.len() + batch.textures.len() * 4;
            window.acquire(bytes, &|| Ok(())).unwrap()
        };
        let limit = batches[0].geometry.len() + 8;
        for (scene, budget) in [(&mut reference, usize::MAX), (&mut paged, limit)] {
            scene.prepare(bounds.min, bounds.max);
            for batch in &batches {
                scene.attach_file(batch, permit(batch), budget).unwrap();
            }
            scene.finish(&bounds);
        }
        let cameras = [0, 20].map(|x| overhead((x, 0), 8.0));
        let expected = cameras
            .each_ref()
            .map(|camera| capture(&mut reference, camera));
        assert!(expected[0] != expected[1]);
        // Core never republishes first-use pixels, even for the initially deferred page.
        for batch in &mut batches {
            batch.textures.clear();
        }
        let (sender, requests) = std::sync::mpsc::sync_channel(1);
        paged.watch_pages(sender);
        let encode = |scene: &mut LiveScene, camera: &Camera| {
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let frame = scene.encode(&mut encoder, (SIDE, SIDE), camera).unwrap();
            gpu.queue.submit(Some(encoder.finish()));
            frame
        };
        let mut shown = None;
        for index in [1, 0, 1] {
            let camera = &cameras[index];
            assert!(paged.capture((SIDE, SIDE), camera).is_err());
            let (waiting, changed) = encode(&mut paged, camera);
            if let Some(previous) = shown {
                assert!(!changed && waiting == previous);
            }
            requests.try_recv().unwrap();
            assert_eq!(paged.missing_page().unwrap(), Some(index));
            let batch = &batches[index];
            paged.restore_page(index, batch, permit(batch)).unwrap();
            assert_eq!(paged.missing_page().unwrap(), None);
            let (frame, changed) = encode(&mut paged, camera);
            assert!(changed);
            shown = Some(frame);
            assert!(capture(&mut paged, camera) == expected[index]);
        }
    }

    #[test]
    fn a_world_cut_keeps_what_lies_below_the_rail() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let batch = column((0, 0), &[([0.0, 16.0], 0)]);
        let mut scene = load(&gpu, &batch, Caps::default());
        let mut camera = overhead((0, 0), 8.0);
        let whole = middle(&capture(&mut scene, &camera), SIDE);
        camera.set_section(Some(LayerRange::new(3, 4)));
        assert_eq!(middle(&capture(&mut scene, &camera), SIDE), whole);
    }

    #[test]
    fn hiding_a_caster_alone_clears_its_shadow() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut batch = column((0, 0), &[([0.0, 16.0], 0), ([6.0, 10.0], 4)]);
        batch.parts[1].liquid = Some(Liquid::Lava);
        let mut scene = load(&gpu, &batch, Caps::default());
        scene.set_world_sun(Some(600.0));
        // The ten o'clock sun moves the caster's shadow about 2.5 blocks toward the low corner.
        let floor = |image: &[u8], block: u32| {
            let pixel = (block - 4) * 32;
            image[((pixel * SIDE + pixel) * 4) as usize]
        };
        let hide: [fn(&mut Camera); 2] = [
            |camera| camera.set_section(Some(LayerRange::new(-64, 0))),
            |camera| {
                camera.set_hidden_liquids(HiddenLiquids {
                    lava: true,
                    ..HiddenLiquids::default()
                });
            },
        ];
        for hide in hide {
            let mut camera = overhead((0, 0), 8.0);
            let image = capture(&mut scene, &camera);
            let (shaded, open) = (floor(&image, 5), floor(&image, 11));
            assert!(shaded + 20 < open, "no shadow to clear: {shaded} {open}");
            hide(&mut camera);
            let image = capture(&mut scene, &camera);
            assert_eq!(floor(&image, 5), open, "a hidden caster still shades");
        }
    }

    #[test]
    fn the_sides_of_blocks_above_a_cut_leave_no_trace_on_it() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let floor = column((0, 0), &[([0.0, 16.0], 0)]);
        let mut walled = column((0, 0), &[([0.0, 16.0], 0), ([5.0, 11.0], 1)]);
        // Turns the upper square into a red side that stands on the lower one.
        let start = walled.parts[1].vertex_offset;
        let side = walled.geometry[start..start + 96].as_chunks_mut::<24>().0;
        for (vertex, y) in side.iter_mut().zip([u16::MAX / 4, 0, 0, u16::MAX / 4]) {
            vertex[2..4].copy_from_slice(&y.to_le_bytes());
            vertex[4..6].copy_from_slice(&(u16::MAX / 2).to_le_bytes());
            vertex[16..20].copy_from_slice(&[0, 0, 127, 0]);
            vertex[20..24].copy_from_slice(&[255, 0, 0, 255]);
        }
        let [mut floor, mut walled] =
            [floor, walled].map(|batch| load(&gpu, &batch, Caps::default()));
        let mut camera = overhead((0, 0), 24.0);
        camera.preset(Preset::Isometric);
        assert!(capture(&mut floor, &camera) != capture(&mut walled, &camera));
        camera.set_section(Some(LayerRange::new(-64, 0)));
        let images = [&mut floor, &mut walled].map(|scene| capture(scene, &camera));
        let pairs = images[0].chunks(4).zip(images[1].chunks(4));
        assert_eq!(pairs.filter(|(clean, cut)| clean != cut).count(), 0);
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Surface {
        Water,
        Glass,
        GlassCap,
    }

    /// A blended red surface high in one column and a blended blue one low in the next.
    fn stacked(upper: Surface, lower: Surface) -> [MeshBatch; 2] {
        [
            (upper, 0, 4, [255, 0, 0, 160]),
            (lower, 1, 0, [0, 0, 255, 160]),
        ]
        .map(|(surface, x, layer, tint)| {
            let mut batch = column((x, 0), &[([0.0, 16.0], layer)]);
            batch.textures[0].pixels = vec![255; 4];
            let part = &mut batch.parts[0];
            part.alpha_mode = 2;
            part.liquid = (surface == Surface::Water).then_some(Liquid::Water);
            part.cap = surface == Surface::GlassCap;
            for vertex in batch.geometry[..part.index_offset].chunks_mut(24) {
                vertex[20..].copy_from_slice(&tint);
            }
            if part.cap {
                batch.caps.push(CapRange {
                    part: 0,
                    layer,
                    first_index: 0,
                    index_count: 6,
                });
            }
            batch
        })
    }

    /// Looks east at the lowest pitch, through the high surface at the low one behind it.
    fn across() -> Camera {
        let mut camera = Camera::new();
        camera.resize(SIDE as f32, SIDE as f32);
        camera.set_world([10.0, 4.5, 7.5], 8.0, true);
        camera.set_orientation(-std::f32::consts::FRAC_PI_2, 0.0);
        camera.set_section(Some(LayerRange::new(-64, 4)));
        camera
    }

    fn middle(image: &[u8], side: u32) -> [u8; 4] {
        let at = ((side / 2 * side + side / 2) * 4) as usize;
        image[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn blending_across_columns_does_not_depend_on_their_load_order() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        for (upper, lower) in [
            (Surface::Glass, Surface::Water),
            (Surface::GlassCap, Surface::Water),
            (Surface::GlassCap, Surface::Glass),
        ] {
            let batches = stacked(upper, lower);
            let shown = [[0, 1], [1, 0]].map(|order| {
                let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
                scene.prepare(batches[0].info.min, batches[1].info.max);
                for index in order {
                    attach(&mut scene, &batches[index], Caps::default());
                }
                capture(&mut scene, &across())
            });
            let [red, _, blue, _] = middle(&shown[0], SIDE);
            assert!(blue > 0, "{lower:?} is not behind {upper:?}");
            assert!(red > blue, "{lower:?} covers {upper:?}: {red} {blue}");
            assert!(shown[0] == shown[1], "{upper:?} over {lower:?}");
        }
    }

    #[test]
    fn leaving_water_still_blends_under_the_glass_in_front_of_it() {
        use crate::world::terrain::tests::animated_frame;

        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        for upper in [Surface::Glass, Surface::GlassCap] {
            let batches = stacked(upper, Surface::Water);
            let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
            scene.prepare(batches[0].info.min, batches[1].info.max);
            for batch in &batches {
                attach(&mut scene, batch, Caps::default());
            }
            let mut camera = across();
            camera.resize(128.0, 128.0);
            let frame = |scene: &mut LiveScene, dt| {
                animated_frame(&gpu.device, &gpu.queue, scene, &camera, dt).into_rgba()
            };
            frame(&mut scene, 1.0);
            let settled = frame(&mut scene, 0.0);
            let permit = scene.upload_window(1).acquire(4, &|| Ok(())).unwrap();
            scene
                .update_terrain(None, &[(1, 0, 0)], &mut TerrainUpdate::default(), permit)
                .unwrap();
            let leaving = frame(&mut scene, 0.0);
            let [red, _, blue, _] = middle(&leaving, 128);
            assert!(blue > 0, "the leaving water is gone already");
            assert!(red > blue, "water covers {upper:?}: {red} {blue}");
            assert_eq!(middle(&leaving, 128), middle(&settled, 128));
        }
    }

    #[test]
    fn hiding_a_liquid_alone_reencodes_the_frame() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
        let mut camera = Camera::new();
        encode_once(&gpu.device, &mut scene, &camera);
        assert!(!encode_once(&gpu.device, &mut scene, &camera).1);
        camera.set_hidden_liquids(HiddenLiquids {
            water: true,
            ..HiddenLiquids::default()
        });
        assert!(encode_once(&gpu.device, &mut scene, &camera).1);
        assert!(!encode_once(&gpu.device, &mut scene, &camera).1);
    }

    #[test]
    fn switching_dimensions_relights_translucent_blocks_without_a_pack() {
        use crate::world::terrain::tests::animated_frame;

        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut batch = column((0, 0), &[([4.0, 12.0], 2)]);
        batch.parts[0].alpha_mode = 2;
        batch.textures[0].pixels[3] = 160;
        let mut scene = load(&gpu, &batch, Caps::default());
        scene.advance_terrain(1.0, true);
        let mut camera = Camera::new();
        camera.resize(128.0, 128.0);
        camera.set_model_bounds(batch.info.min, batch.info.max);
        camera.preset(Preset::Top);
        let mut render = |world| {
            scene.set_shader_pack(None, world, 720.0);
            let image = capture(&mut scene, &camera);
            let live =
                animated_frame(&gpu.device, &gpu.queue, &mut scene, &camera, 0.0).into_rgba();
            let pixel = middle(&image, SIDE);
            assert_eq!(pixel, middle(&live, 128), "{world:?}");
            assert_eq!(&image[..4], &[0; 4]);
            assert_eq!(&live[..4], &[0; 4]);
            assert!(pixel[3].abs_diff(160) <= 1, "{world:?}: {pixel:?}");
            pixel
        };
        let neutral = render(World::Overworld);
        assert_eq!(neutral[0], neutral[1]);
        assert_eq!(neutral[1], neutral[2]);
        let [red, green, blue, _] = render(World::Nether);
        assert!(red > green && green > blue, "Nether: {red} {green} {blue}");
        let [red, green, blue, _] = render(World::End);
        assert!(blue > red && red > green, "End: {red} {green} {blue}");
        assert_eq!(render(World::Overworld), neutral);
    }

    #[test]
    fn sunless_worlds_ignore_the_sky_and_changes_to_the_time() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let batch = column((0, 0), &[([0.0, 16.0], 0)]);
        let mut scene = load(&gpu, &batch, Caps::default());
        let camera = overhead((0, 0), 32.0);
        for world in [World::Nether, World::End] {
            scene.set_shader_pack(None, world, 600.0);
            scene.set_world_sun(Some(600.0));
            scene.set_world_sky(Some(600.0), WorldBackground::Sky);
            assert!(encode_once(&gpu.device, &mut scene, &camera).1);
            let morning = capture(&mut scene, &camera);
            assert_eq!(&morning[..4], &[0; 4]);
            scene.set_world_sun(Some(1020.0));
            scene.set_world_sky(Some(1020.0), WorldBackground::FloatingIslands);
            scene.set_shader_pack(None, world, 1020.0);
            assert!(!encode_once(&gpu.device, &mut scene, &camera).1);
            assert!(capture(&mut scene, &camera) == morning);
        }
        scene.set_shader_pack(None, World::Overworld, 1020.0);
        assert_eq!(capture(&mut scene, &camera)[3], 255);
    }

    #[test]
    fn the_world_sky_fills_only_the_background_of_captures_and_follows_the_view() {
        use std::f32::consts::FRAC_PI_2;

        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let batch = column((0, 0), &[([0.0, 16.0], 0)]);
        let evening = 1020.0;
        for orthographic in [true, false] {
            let mut scene = load(&gpu, &batch, Caps::default());
            scene.set_world_sun(Some(evening));
            let mut camera = Camera::new();
            camera.resize(SIDE as f32, SIDE as f32);
            camera.set_world([7.5, 0.5, 7.5], 32.0, orthographic);
            let west = FRAC_PI_2;
            camera.set_orientation(west, 0.0);
            let clear = capture(&mut scene, &camera);
            assert_eq!(clear[..4], [0; 4], "the background is not transparent");
            assert_eq!(middle(&clear, SIDE)[3], 255, "no terrain in view");

            for background in [WorldBackground::Sky, WorldBackground::FloatingIslands] {
                camera.set_orientation(west, 0.0);
                scene.set_world_sky(Some(evening), background);
                let toward_sun = capture(&mut scene, &camera);
                let mut alphas = toward_sun.iter().skip(3).step_by(4);
                assert!(alphas.all(|alpha| *alpha == 255), "the sky has holes");
                assert_eq!(middle(&toward_sun, SIDE), middle(&clear, SIDE));
                camera.set_orientation(-west, 0.0);
                let away = capture(&mut scene, &camera);
                assert!(
                    toward_sun[0] > away[0].saturating_add(8),
                    "the sky ignores the view: {} {}",
                    toward_sun[0],
                    away[0]
                );
            }

            camera.set_orientation(west, 0.0);
            scene.set_world_sky(Some(evening), WorldBackground::Original);
            assert!(
                capture(&mut scene, &camera) == clear,
                "the sky left a trace"
            );
        }
    }

    #[test]
    fn only_floating_islands_have_clouds_underfoot() {
        use std::f32::consts::FRAC_PI_4;

        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let batch = column((0, 0), &[([0.0, 16.0], 0)]);
        let mut scene = load(&gpu, &batch, Caps::default());
        // Far from the terrain, which captures need but these views must not show.
        let mut camera = Camera::new();
        camera.resize(SIDE as f32, SIDE as f32);
        camera.set_world([2000.0, 0.5, 2000.0], 32.0, false);
        camera.enter_flight(70.0);
        // The largest step between neighbours in a row: the edge of a cloud, or just dither.
        let sharpest = |image: &[u8]| {
            image
                .as_chunks::<{ SIDE as usize * 4 }>()
                .0
                .iter()
                .flat_map(|row| row.iter().zip(&row[4..]))
                .map(|(left, right)| left.abs_diff(*right))
                .max()
                .unwrap()
        };
        let brightness = |row: &[u8]| row.iter().map(|value| u32::from(*value)).sum::<u32>();
        for minute in [870.0, 1020.0] {
            let mut views = |pitch| {
                camera.set_orientation(0.0, pitch);
                [WorldBackground::Sky, WorldBackground::FloatingIslands].map(|background| {
                    scene.set_world_sky(Some(minute), background);
                    capture(&mut scene, &camera)
                })
            };
            // Both views stop 10 degrees short of the horizon.
            let [sky, islands] = views(-FRAC_PI_4);
            assert!(sky == islands, "the upper hemispheres differ at {minute}");
            assert!(sharpest(&sky) > 24, "no clouds overhead at {minute}");

            let [sky, islands] = views(FRAC_PI_4);
            let (haze, clouds) = (sharpest(&sky), sharpest(&islands));
            assert!(haze <= 8, "the haze has edges at {minute}: {haze}");
            assert!(clouds > 24, "no clouds underfoot at {minute}: {clouds}");
            let row = SIDE as usize * 4;
            let (top, bottom) = (&sky[..row], &sky[sky.len() - row..]);
            assert!(
                brightness(top) > brightness(bottom),
                "the haze does not fade toward the nadir at {minute}"
            );
        }
    }

    #[test]
    fn sky_changes_alone_reencode_the_frame_and_stay_with_their_scene() {
        use crate::world::terrain::tests::animated_frame;

        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut world = LiveScene::new(&gpu.device, &gpu.queue);
        let mut schematic = world.fork();
        let mut camera = Camera::new();
        camera.resize(SIDE as f32, SIDE as f32);
        camera.set_world([0.0; 3], 32.0, false);
        encode_once(&gpu.device, &mut world, &camera);
        // Each step changes only the minute or only the background.
        for (minute, background) in [
            (Some(600.0), WorldBackground::Sky),
            (Some(600.0), WorldBackground::FloatingIslands),
            (Some(1020.0), WorldBackground::FloatingIslands),
            (Some(1020.0), WorldBackground::Original),
            (Some(1020.0), WorldBackground::Sky),
            (None, WorldBackground::Sky),
        ] {
            for changed in [true, false] {
                world.set_world_sky(minute, background);
                let encoded = encode_once(&gpu.device, &mut world, &camera).1;
                assert_eq!(encoded, changed, "{minute:?} {background:?}");
            }
        }

        world.set_world_sky(Some(600.0), WorldBackground::Sky);
        let frame = |scene: &mut LiveScene| {
            animated_frame(&gpu.device, &gpu.queue, scene, &camera, 0.0).into_rgba()
        };
        let sky = frame(&mut world);
        assert!(sky.iter().skip(3).step_by(4).all(|alpha| *alpha == 255));
        assert!(frame(&mut schematic).iter().all(|value| *value == 0));
        assert!(frame(&mut world) == sky, "the sky changed after a switch");
    }

    /// The top of layer 0 under a cut at that layer, as an ordinary face or as a cap.
    fn cut_face(
        gpu: &rune::Gpu,
        span: f32,
        (alpha_mode, liquid): (u32, Option<Liquid>),
        cap: bool,
    ) -> Vec<u8> {
        let mut batch = column((0, 0), &[([0.0, 16.0], 0)]);
        let part = &mut batch.parts[0];
        (part.alpha_mode, part.liquid, part.cap) = (alpha_mode, liquid, cap);
        if cap {
            batch.caps.push(CapRange {
                part: 0,
                layer: 0,
                first_index: 0,
                index_count: 6,
            });
        }
        let mut camera = overhead((0, 0), span);
        camera.set_section(Some(LayerRange::new(-64, 0)));
        capture(&mut load(gpu, &batch, Caps::default()), &camera)
    }

    /// Spans whose blocks are large and small on screen.
    const NEAR: f32 = 2.0;
    const FAR: f32 = 32.0;

    #[test]
    fn cut_ground_and_its_outline_look_the_same_at_every_distance() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut batch = column((0, 0), &[([0.0, 16.0], 0)]);
        // A grainy texture on every block, and uneven shade over them.
        let corners = [[0.0, 0.0], [0.0, 16.0], [16.0, 16.0], [16.0, 0.0f32]];
        for (vertex, uv) in batch
            .geometry
            .as_chunks_mut::<24>()
            .0
            .iter_mut()
            .zip(corners)
        {
            vertex[8..12].copy_from_slice(&uv[0].to_le_bytes());
            vertex[12..16].copy_from_slice(&uv[1].to_le_bytes());
            vertex[20..23].fill(255 - uv[0] as u8 * 6);
        }
        batch.textures[0] = Texture {
            index: 0,
            width: 16,
            height: 16,
            pixels: (0..256u32)
                .flat_map(|i| [100 + (i * 37 % 70) as u8, 100, 100, 255])
                .collect(),
            repeat: true,
        };
        let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
        scene.prepare(batch.info.min, batch.info.max);
        // Solid up to the middle of the view, open beyond it, and nothing loaded around it.
        let mut update = TerrainUpdate {
            ground: Cells::flat(0, 0..8, 0..16).into(),
            ..TerrainUpdate::default()
        };
        let permit = scene.upload_window(1).acquire(4096, &|| Ok(())).unwrap();
        scene
            .update_terrain(Some(&batch), &[], &mut update, permit)
            .unwrap();
        let mut row = |span, highlight| -> Vec<u8> {
            let mut camera = overhead((0, 0), span);
            camera.set_section(Some(LayerRange::new(-64, 0)));
            scene.set_highlight_cut(highlight);
            let image = capture(&mut scene, &camera);
            let start = (SIDE / 2 * SIDE) as usize;
            let row = &image.as_chunks::<4>().0[start..start + SIDE as usize];
            row.iter().map(|pixel| pixel[0]).collect()
        };
        let edge = SIDE as usize / 2;
        let [near, middle, far] = [NEAR, 8.0, FAR].map(|span| {
            let (plain, cut) = (row(span, false), row(span, true));
            assert_eq!(plain[edge..], cut[edge..], "open ground across {span}");
            let ground = edge - 24..edge - 2;
            let tone = cut[ground.start];
            assert!(cut[ground.clone()].iter().all(|value| *value == tone));
            assert!(plain[ground].iter().all(|value| *value > tone));
            (tone, cut.iter().filter(|value| **value > 175).count())
        });
        assert_eq!(near.1, 2);
        assert_eq!((near, middle), (middle, far));
    }

    #[test]
    fn cut_liquids_look_like_uncut_ones() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        for span in [NEAR, FAR] {
            for material in [(2, Some(Liquid::Water)), (0, Some(Liquid::Lava))] {
                let plain = cut_face(&gpu, span, material, false);
                assert!(plain.iter().any(|value| *value != 0));
                let capped = cut_face(&gpu, span, material, true);
                assert!(plain == capped, "{material:?} is marked as cut");
            }
        }
    }

    #[test]
    fn instanced_caps_far_from_the_origin_match_indexed_ones_at_it() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let far = (262_144, -262_144);
        let mut instances = Vec::new();
        instances.extend_from_slice(&i32::to_le_bytes(far.0));
        instances.extend_from_slice(&i32::to_le_bytes(far.1));
        instances.extend_from_slice(&[0, 0]);
        instances.extend_from_slice(&1i16.to_le_bytes());
        instances.extend_from_slice(&[16, 0, 16, 0]);
        instances.extend_from_slice(&[0, 127, 0, 0]);
        instances.extend_from_slice(&[255; 4]);
        for span in [NEAR, 4.0, FAR] {
            let caps = Caps {
                instances: instances.clone(),
                draws: vec![(0, (0, 0..1))],
            };
            let mut camera = overhead(far, span);
            camera.set_section(Some(LayerRange::new(-64, 0)));
            let instanced = capture(&mut load(&gpu, &column(far, &[]), caps), &camera);
            let indexed = cut_face(&gpu, span, (0, None), true);
            assert!(instanced == indexed, "caps differ across {span} blocks");
        }
    }

    fn encode_once(
        device: &wgpu::Device,
        scene: &mut LiveScene,
        camera: &Camera,
    ) -> (wgpu::TextureView, bool) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("shared targets test"),
        });
        let result = scene
            .encode(&mut encoder, (64, 64), camera)
            .expect("encoding a scene succeeds");
        let _ = encoder.finish();
        result
    }

    #[test]
    fn siblings_keep_their_own_view_in_one_command_buffer() {
        use crate::render::daylight::{DaylightFrame, DaylightView};

        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let frame = |minute: f32| {
            let mut camera = Camera::new();
            camera.resize(64.0, 64.0);
            camera.set_island([0.0; 3], 72.0, 122.0, 0.1);
            let view = DaylightView {
                centre: [0.0; 3],
                orbit: 54.0,
                minute,
                first: 420.0,
                last: 1020.0,
                clock: 0.0,
                glow: 0.0,
                size: [64.0; 2],
                scale: 1.0,
                corner: 0.0,
            };
            (DaylightFrame::new(&camera, &view), camera)
        };
        let render = |minutes: &[f32]| -> Vec<Vec<u8>> {
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let mut scenes: Vec<_> = minutes.iter().map(|_| factory.sibling()).collect();
            let mut buffers = Vec::new();
            for (scene, &minute) in scenes.iter_mut().zip(minutes) {
                let (daylight, camera) = frame(minute);
                scene.prepare([-1.0; 3], [1.0; 3]);
                scene.set_daylight(daylight);
                let (view, _) = scene.encode(&mut encoder, (64, 64), &camera).unwrap();
                let pixels = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: 256 * 64,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                encoder.copy_texture_to_buffer(
                    view.texture().as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &pixels,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(256),
                            rows_per_image: None,
                        },
                    },
                    view.texture().size(),
                );
                buffers.push(pixels);
            }
            gpu.queue.submit(Some(encoder.finish()));
            for buffer in &buffers {
                buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            }
            gpu.device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            buffers
                .iter()
                .map(|buffer| buffer.slice(..).get_mapped_range().unwrap().to_vec())
                .collect()
        };
        let together = render(&[450.0, 720.0]);
        assert!(together[0] != together[1]);
        assert!(together[0] == render(&[450.0])[0] && together[1] == render(&[720.0])[0]);
    }

    #[test]
    fn forks_share_presentation_and_reencode_when_another_scene_overwrites_it() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let factory = LiveScene::new(&gpu.device, &gpu.queue);
        let mut a = factory.fork();
        let mut b = factory.fork();
        let camera = Camera::new();

        let (view_a1, changed_a1) = encode_once(&gpu.device, &mut a, &camera);
        let (view_b, changed_b) = encode_once(&gpu.device, &mut b, &camera);
        let (view_a2, changed_a2) = encode_once(&gpu.device, &mut a, &camera);
        let (view_a3, changed_a3) = encode_once(&gpu.device, &mut a, &camera);

        assert_eq!(view_a1, view_b);
        assert_eq!(view_a1, view_a2);
        assert_eq!(view_a2, view_a3);
        assert!(changed_a1);
        assert!(changed_b);
        assert!(changed_a2);
        assert!(!changed_a3);
    }

    #[test]
    fn backing_size_preserves_supported_extents_and_bounds_oversized_targets() {
        assert_eq!(backing_size((1200, 800), 16384), (1200, 800));
        assert_eq!(backing_size((12000, 9000), 16384), (12000, 9000));
        assert_eq!(backing_size((24000, 9000), 16384), (16384, 9000));
        assert_eq!(backing_size((9000, 24000), 16384), (9000, 16384));
        assert_eq!(backing_size((24000, 24000), 16384), (16384, 16384));
        assert_eq!(backing_size((0, 0), 16384), (1, 1));
    }

    #[test]
    fn stride_is_aligned_and_rejects_widths_that_exceed_u32() {
        assert_eq!(padded_stride(1), Some(256));
        assert_eq!(padded_stride(64), Some(256));
        assert_eq!(padded_stride(65), Some(512));
        assert_eq!(padded_stride(16384), Some(65536));
        assert_eq!(padded_stride(u32::MAX), None);
    }
}
