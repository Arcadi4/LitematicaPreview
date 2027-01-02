//! Draws frames with a shader pack.
//!
//! [`Kit`] is what a pack compiles to, shared by the live view and captures. [`View`] holds the
//! buffers, history and bind groups of one picture. [`Draws`] is the geometry of one frame.
//!
//! Row 0 of every pack texture is the bottom one, as in OpenGL. Only [`View::present`] turns the
//! picture over.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f32::consts::{LN_2, TAU};
#[cfg(not(target_arch = "wasm32"))]
use std::num::NonZero;
use std::ops::Range;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::{panic, thread};

use litematica_preview_core::{PartClass, SHADER_VERTEX_STRIDE};
use litematica_shaderpack::expr::{self, CustomUniforms, Inputs};
use litematica_shaderpack::options::render_stage;
use litematica_shaderpack::pack::{FullProgram, Pack, SceneSlot, sampler_name};
use litematica_shaderpack::properties::{BackFaces, Stage};
use litematica_shaderpack::source::World;
use litematica_shaderpack::types::{
    Access, Blend, ComputeModule, DrawModules, Factor, Layout, ProgramSettings, Scalar, Target,
    TextureSlot, UniformType, Viewport, WorkGroups,
};
use rune::wgpu;

use super::bindings::{
    Bindings, GameTextures, HOST_DRAW_BYTES, HOST_FRAME_BYTES, Host, HostDraw, LIGHTMAP_SIDE,
    Source, Textures, image, lightmap, write,
};
use super::sky::{self, SkyDraw, SkyFlags, SkyFrame, SkyPart};
use super::targets::{
    self, Buffers, Demand, DepthCopy, FlipState, Resource, Role, Side, Sides, Targets,
    image_target, own_blend,
};
use super::uniforms::{self, FrameInput, StandardUniforms, Value};
use crate::camera::{Camera, FrameCamera, Frustum};
#[cfg(not(target_arch = "wasm32"))]
use crate::context::ResourcePackFallback;
use crate::context::TARGET_FORMAT;
use crate::math::{Mat4, Vec3, add3, multiply4};
use crate::scene::{PackDraw, Scene};
use crate::upload::{OwnedBuffer, OwnedView};
use crate::{Shared, shader};

/// Frames drawn after the last change, for effects that build up over time.
const SETTLE_FRAMES: u32 = 60;
/// Frames drawn before the one a capture keeps.
#[cfg(not(target_arch = "wasm32"))]
const WARM_UP_FRAMES: u32 = 48;
/// Large `frameTime` steps overshoot in packs that interpolate exposure linearly.
const WARM_UP_SECONDS: f32 = 0.25;
/// Shortest `frameTime` of an unchanged picture, so that exposure is done once it settles.
const SETTLE_SECONDS: f32 = 0.05;
/// Shortest and longest `frameTime`. Packs divide by it.
const FRAME_SECONDS: [f32; 2] = [0.001, 0.05];
const TICKS_PER_SECOND: f32 = 20.0;
/// Where the lowest layer of a schematic stands, just above sea level. Packs take less for a cave.
const GROUND: i32 = 64;
/// Core height of vanilla's horizon in worlds.
const WORLD_HORIZON: f32 = 62.5;

/// Colour buffers one program can draw to.
pub(super) const MAX_OUTPUTS: usize = 8;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// The format `final` draws to, like the window it draws to in the game.
pub(super) const SCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const CENTER_DEPTH: &str = "centerDepthSmooth";
/// Shader compilers recurse over nested code, so threads get what a main thread usually has.
#[cfg(not(target_arch = "wasm32"))]
const COMPILER_STACK: usize = 8 << 20;

const fn attribute(
    shader_location: u32,
    offset: u64,
    format: wgpu::VertexFormat,
) -> wgpu::VertexAttribute {
    wgpu::VertexAttribute {
        format,
        offset,
        shader_location,
    }
}

const SCENE_VERTEX: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: SHADER_VERTEX_STRIDE as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[
        attribute(0, 0, wgpu::VertexFormat::Unorm16x4),
        attribute(1, 8, wgpu::VertexFormat::Float32x2),
        attribute(2, 16, wgpu::VertexFormat::Snorm8x4),
        attribute(3, 20, wgpu::VertexFormat::Unorm8x4),
        attribute(4, 24, wgpu::VertexFormat::Unorm8x4),
        attribute(5, 28, wgpu::VertexFormat::Snorm8x4),
        attribute(6, 32, wgpu::VertexFormat::Unorm16x2),
        attribute(7, 36, wgpu::VertexFormat::Sint8x4),
        attribute(8, 40, wgpu::VertexFormat::Sint32),
    ],
};

/// Full-screen programs by the point of the frame at which they run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Setup,
    Begin,
    ShadowComposite,
    Prepare,
    Deferred,
    Composite,
    Final,
}

impl Family {
    fn programs(self, pack: &Pack) -> &[FullProgram] {
        match self {
            Self::Setup => &pack.setup,
            Self::Begin => &pack.begin,
            Self::ShadowComposite => &pack.shadowcomp,
            Self::Prepare => &pack.prepare,
            Self::Deferred => &pack.deferred,
            Self::Composite => &pack.composite,
            Self::Final => pack.last.as_slice(),
        }
    }

    fn role(self, program: &FullProgram) -> Role {
        match (self, &program.draw) {
            (_, None) if program.compute.is_empty() => Role::Virtual,
            (_, None) => Role::Compute,
            (Self::ShadowComposite, Some(_)) => Role::ShadowComposite,
            (Self::Final, Some(_)) => Role::Final,
            (_, Some(_)) => Role::Composite,
        }
    }
}

/// One entry of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Program(Family, usize),
    Clear,
    /// Everything but water, seen from the light.
    Shadow,
    ShadowWater,
    ShadowMips,
    /// The sky, then opaque geometry.
    Opaque,
    Translucent,
    Copy(DepthCopy),
}

impl Step {
    /// How [`FlipState`] sees the step. `none` stands for the settings of steps without a program.
    fn role<'a>(self, pack: &'a Pack, none: &'a ProgramSettings) -> (Role, &'a ProgramSettings) {
        match self {
            Self::Program(family, index) => {
                let program = &family.programs(pack)[index];
                (family.role(program), &program.settings)
            }
            _ => (Role::Scene, none),
        }
    }
}

/// A frame in execution order. The setup programs at its start run only for new buffers.
fn plan(pack: &Pack) -> Vec<Step> {
    let mut steps = Vec::new();
    let run = |steps: &mut Vec<Step>, family: Family| {
        let programs = 0..family.programs(pack).len();
        steps.extend(programs.map(|index| Step::Program(family, index)));
    };
    let draws_scene = !pack.flags.skip_all_rendering;

    run(&mut steps, Family::Setup);
    steps.push(Step::Clear);
    run(&mut steps, Family::Begin);
    if pack.scene.keys().any(|slot| slot.is_shadow()) {
        steps.extend([
            Step::Shadow,
            Step::Copy(DepthCopy::ShadowOpaque),
            Step::ShadowWater,
            Step::ShadowMips,
        ]);
    }
    run(&mut steps, Family::ShadowComposite);
    run(&mut steps, Family::Prepare);
    if draws_scene {
        steps.push(Step::Opaque);
    }
    steps.extend([DepthCopy::BeforeHand, DepthCopy::BeforeTranslucent].map(Step::Copy));
    run(&mut steps, Family::Deferred);
    if draws_scene {
        steps.push(Step::Translucent);
    }
    run(&mut steps, Family::Composite);
    run(&mut steps, Family::Final);
    steps
}

/// Whether the picture ends up on the screen instead of in `colortex0`.
fn draws_screen(pack: &Pack) -> bool {
    pack.last.as_ref().is_some_and(|last| last.draw.is_some())
}

/// Where a pack keeps one of its module sets.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// The first slot of a scene program.
    Scene(SceneSlot),
    /// A program of a family and one of its compute modules.
    Compute(Family, usize, usize, Buffers),
    Screen(Family, usize, Buffers),
}

enum Modules<'a> {
    Draw(&'a DrawModules),
    Compute(&'a ComputeModule),
}

impl Place {
    fn written(self) -> Buffers {
        match self {
            Self::Scene(_) => Buffers::default(),
            Self::Compute(_, _, _, written) | Self::Screen(_, _, written) => written,
        }
    }

    /// The name by which the pack binds textures, and the modules.
    fn modules(self, pack: &Pack) -> (&str, Modules<'_>) {
        match self {
            Self::Scene(slot) => {
                let program = &pack.scene[&slot];
                (&program.name, Modules::Draw(&program.modules))
            }
            Self::Compute(family, index, module, _) => {
                let module = &family.programs(pack)[index].compute[module];
                (&module.name, Modules::Compute(module))
            }
            Self::Screen(family, index, _) => {
                let program = &family.programs(pack)[index];
                let modules = program.draw.as_ref().expect("it has a fragment stage");
                (&program.name, Modules::Draw(modules))
            }
        }
    }

    fn layout(self, pack: &Pack) -> (&str, &Layout) {
        let (name, modules) = self.modules(pack);
        let layout = match modules {
            Modules::Draw(modules) => &modules.layout,
            Modules::Compute(module) => &module.layout,
        };
        (name, layout)
    }

    fn settings(self, pack: &Pack) -> &ProgramSettings {
        match self {
            Self::Scene(slot) => &pack.scene[&slot].settings,
            Self::Compute(family, index, ..) | Self::Screen(family, index, _) => {
                &family.programs(pack)[index].settings
            }
        }
    }

    fn role(self, pack: &Pack) -> Role {
        match self {
            Self::Scene(slot) if slot.is_shadow() => Role::Shadow,
            Self::Scene(_) => Role::Scene,
            Self::Compute(..) => Role::Compute,
            Self::Screen(family, index, _) => family.role(&family.programs(pack)[index]),
        }
    }
}

/// Every module set once: the scene programs, then those of each step. Also returns the range of
/// each step.
fn places(pack: &Pack, steps: &[Step]) -> (Vec<Place>, Vec<Range<usize>>) {
    let mut places: Vec<Place> = Vec::new();
    for &slot in pack.scene.keys() {
        if scene_place(pack, &places, slot).is_none() {
            places.push(Place::Scene(slot));
        }
    }
    let mut runs = Vec::with_capacity(steps.len());
    let mut stage = None;
    let mut written = Buffers::default();
    let record_images = |written: &mut Buffers, layout: &Layout| {
        for image in &layout.images {
            if image.access != Access::Read
                && let Some(target) = image_target(&image.name)
            {
                written.set(target, true);
            }
        }
    };
    for &step in steps {
        let start = places.len();
        if let Step::Program(family, index) = step {
            let program = &family.programs(pack)[index];
            // `final` continues the composite stage. A writer still samples the previous input.
            let next = Stage::of_program(&program.name);
            if stage != next {
                stage = next;
                written = Buffers::default();
            }
            for (module, compute) in program.compute.iter().enumerate() {
                places.push(Place::Compute(family, index, module, written));
                record_images(&mut written, &compute.layout);
            }
            if let Some(draw) = &program.draw
                && !program.settings.outputs.is_empty()
            {
                places.push(Place::Screen(family, index, written));
                record_images(&mut written, &draw.layout);
                written.record_draw(family.role(program), &program.settings);
            }
        }
        runs.push(start..places.len());
    }
    (places, runs)
}

/// The position of the program that draws `slot`.
fn scene_place(pack: &Pack, places: &[Place], slot: SceneSlot) -> Option<usize> {
    let program = pack.scene.get(&slot)?;
    places.iter().position(
        |place| matches!(place, Place::Scene(known) if Arc::ptr_eq(&pack.scene[known], program)),
    )
}

/// How the geometry of a slot blends unless the pack says otherwise.
fn alpha_modes(slot: SceneSlot) -> &'static [AlphaMode] {
    use AlphaMode::{Additive, Blended, Opaque};
    match slot {
        SceneSlot::SkyBasic => &[Opaque, Blended, Additive],
        SceneSlot::SkyTextured => &[Additive],
        SceneSlot::Water
        | SceneSlot::BlockTranslucent
        | SceneSlot::EntitiesTranslucent
        | SceneSlot::ShadowWater => &[Blended],
        SceneSlot::ShadowBlock | SceneSlot::ShadowEntities => &[Opaque, Blended],
        _ => &[Opaque],
    }
}

/// What the pack's programs touch, and whether any samples `watershadow`.
fn demand(pack: &Pack, steps: &[Step], places: &[Place]) -> (Demand, bool) {
    let mut demand = Demand::default();
    let mut water_shadow = false;
    for step in steps {
        if let Step::Program(family, index) = *step {
            let program = &family.programs(pack)[index];
            demand.program(family.role(program), &program.settings, false);
        }
    }
    for (index, place) in places.iter().enumerate() {
        if let Place::Scene(_) = place {
            let blends = SceneSlot::ALL.iter().any(|&slot| {
                scene_place(pack, places, slot) == Some(index)
                    && alpha_modes(slot) != [AlphaMode::Opaque]
            });
            demand.program(place.role(pack), place.settings(pack), blends);
        }
        let (name, layout) = place.layout(pack);
        let slots = layout.textures.iter();
        for slot in slots.filter(|slot| pack.texture(name, slot).is_none()) {
            demand.sampler(sampler_name(name, &slot.name));
            water_shadow |= slot.name == "watershadow";
        }
        for image in &layout.images {
            demand.image(&image.name);
        }
    }
    if !draws_screen(pack) {
        demand.sampler("colortex0");
    }
    (demand, water_shadow)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn web_demand(pack: &Pack) -> Demand {
    let steps = plan(pack);
    let (places, _) = places(pack, &steps);
    demand(pack, &steps, &places).0
}

/// The buffers a geometry program both samples and draws to, which it has to sample from a copy:
/// a texture cannot be an attachment and a binding of one pass.
fn feedback(role: Role, settings: &ProgramSettings, sources: &[Source]) -> Vec<Resource> {
    let (color, depth): (fn(u8) -> Target, Resource) = match role {
        Role::Shadow => (Target::Shadow, Resource::ShadowDepth(0)),
        Role::Scene => (Target::Color, Resource::Depth(0)),
        _ => return Vec::new(),
    };
    let mut feedback = Vec::new();
    for source in sources {
        let Source::Buffer(resource) = *source else {
            continue;
        };
        let mut outputs = settings.outputs.iter();
        let is_drawn =
            resource == depth || outputs.any(|&index| resource == Resource::Target(color(index)));
        if is_drawn && !feedback.contains(&resource) {
            feedback.push(resource);
        }
    }
    feedback
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dispatch {
    Direct([u32; 3]),
    /// Three counts at an offset of a `bufferObject`.
    Indirect {
        buffer: u8,
        offset: u64,
    },
}

pub(super) fn dispatch(groups: WorkGroups, local_size: [u32; 3], view: [u32; 2]) -> Dispatch {
    match groups {
        WorkGroups::Fixed(groups) => Dispatch::Direct(groups),
        WorkGroups::Indirect { buffer, offset } => Dispatch::Indirect { buffer, offset },
        WorkGroups::Relative(scale) => {
            let [x, y] = [0, 1].map(|axis| {
                let invocations = (view[axis] as f32 * scale[axis]).ceil() as u32;
                invocations.div_ceil(local_size[axis])
            });
            Dispatch::Direct([x, y, 1])
        }
    }
}

/// Left, bottom, width and height in pixels.
fn viewport_rect(size: wgpu::Extent3d, viewport: Viewport) -> [f32; 4] {
    let [width, height] = [size.width, size.height].map(|side| side as f32);
    let [x, y] = viewport.offset;
    [
        x * width,
        y * height,
        viewport.scale * width,
        viewport.scale * height,
    ]
}

/// How geometry mixes with the buffers, unless the program's settings say otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AlphaMode {
    Opaque,
    Blended,
    /// The sun, the moon and the stars.
    Additive,
}

impl AlphaMode {
    fn blend(self) -> Option<wgpu::BlendState> {
        use Factor::{One, OneMinusSrcAlpha, SrcAlpha, Zero};
        match self {
            Self::Opaque => None,
            Self::Blended => Some(blend_state([
                SrcAlpha,
                OneMinusSrcAlpha,
                One,
                OneMinusSrcAlpha,
            ])),
            Self::Additive => Some(blend_state([SrcAlpha, One, One, Zero])),
        }
    }
}

/// Takes the arguments of `glBlendFuncSeparate`.
fn blend_state(factors: [Factor; 4]) -> wgpu::BlendState {
    use wgpu::BlendFactor as F;
    let [src, dst, src_alpha, dst_alpha] = factors.map(|factor| match factor {
        Factor::Zero => F::Zero,
        Factor::One => F::One,
        Factor::SrcColor => F::Src,
        Factor::OneMinusSrcColor => F::OneMinusSrc,
        Factor::DstColor => F::Dst,
        Factor::OneMinusDstColor => F::OneMinusDst,
        Factor::SrcAlpha => F::SrcAlpha,
        Factor::OneMinusSrcAlpha => F::OneMinusSrcAlpha,
        Factor::DstAlpha => F::DstAlpha,
        Factor::OneMinusDstAlpha => F::OneMinusDstAlpha,
        Factor::SrcAlphaSaturate => F::SrcAlphaSaturated,
    });
    let component = |src_factor, dst_factor| wgpu::BlendComponent {
        src_factor,
        dst_factor,
        operation: wgpu::BlendOperation::Add,
    };
    wgpu::BlendState {
        color: component(src, dst),
        alpha: component(src_alpha, dst_alpha),
    }
}

/// Everything that sets the pipelines of scene geometry apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PipelineKey {
    /// Position of the program in [`Kit::units`].
    unit: usize,
    formats: [Option<wgpu::TextureFormat>; MAX_OUTPUTS],
    alpha_mode: AlphaMode,
    culls: bool,
    writes_depth: bool,
}

impl PipelineKey {
    fn new(
        unit: usize,
        formats: [Option<wgpu::TextureFormat>; MAX_OUTPUTS],
        slot: SceneSlot,
        alpha_mode: AlphaMode,
        back_faces: BackFaces,
    ) -> Self {
        Self {
            unit,
            formats,
            alpha_mode,
            // Entity models have open sides, and shadows of closed ones leak less with both
            // sides drawn.
            culls: match slot {
                SceneSlot::TerrainSolid => !back_faces.solid,
                SceneSlot::TerrainCutout => !back_faces.cutout,
                SceneSlot::Water => !back_faces.translucent,
                _ => false,
            },
            writes_depth: !matches!(slot, SceneSlot::SkyBasic | SceneSlot::SkyTextured),
        }
    }
}

/// The `renderStage` of a slot's geometry. The sky's parts have their own.
fn stage(slot: SceneSlot) -> i32 {
    match slot {
        SceneSlot::SkyBasic | SceneSlot::SkyTextured => render_stage::SKY,
        SceneSlot::TerrainSolid | SceneSlot::ShadowSolid => render_stage::TERRAIN_SOLID,
        SceneSlot::TerrainCutout | SceneSlot::ShadowCutout => render_stage::TERRAIN_CUTOUT,
        SceneSlot::Water | SceneSlot::ShadowWater => render_stage::TERRAIN_TRANSLUCENT,
        SceneSlot::Entities | SceneSlot::EntitiesTranslucent | SceneSlot::ShadowEntities => {
            render_stage::ENTITIES
        }
        SceneSlot::Block | SceneSlot::BlockTranslucent | SceneSlot::ShadowBlock => {
            render_stage::BLOCK_ENTITIES
        }
    }
}

/// Runs `work` and fails when the device reports an error on this thread meanwhile. Errors in
/// passes are only reported once `work` finishes their encoder.
#[cfg(not(target_arch = "wasm32"))]
fn guarded<T>(
    device: &wgpu::Device,
    work: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let scopes = [
        wgpu::ErrorFilter::OutOfMemory,
        wgpu::ErrorFilter::Validation,
        wgpu::ErrorFilter::Internal,
    ]
    .map(|filter| device.push_error_scope(filter));
    let result = work();
    // Scopes close in the reverse order of opening.
    let mut error = None;
    for scope in scopes.into_iter().rev() {
        error = pollster::block_on(scope.pop()).or(error);
    }
    let value = result?;
    match error {
        Some(error) => Err(error.to_string()),
        None => Ok(value),
    }
}

// LiveScene owns WebGPU error scopes, whose promises can only settle after returning to JS.
#[cfg(target_arch = "wasm32")]
fn guarded<T>(
    _device: &wgpu::Device,
    work: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    work()
}

/// Calls `work` for every index below `count` on as many threads as the machine runs at once.
/// Returns the results in order, or the first error.
#[cfg(not(target_arch = "wasm32"))]
fn parallel<T: Send>(
    count: usize,
    work: impl Fn(usize) -> Result<T, String> + Sync,
) -> Result<Vec<T>, String> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= count {
                return done;
            }
            done.push((index, work(index)));
        }
    };
    let threads = thread::available_parallelism()
        .map_or(1, NonZero::get)
        .min(count);
    let mut done: Vec<(usize, Result<T, String>)> = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                thread::Builder::new()
                    .stack_size(COMPILER_STACK)
                    .spawn_scoped(scope, worker)
                    .expect("the system can start a thread per core")
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|payload| panic::resume_unwind(payload))
            })
            .collect()
    });
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(target_arch = "wasm32")]
fn parallel<T>(count: usize, work: impl Fn(usize) -> Result<T, String>) -> Result<Vec<T>, String> {
    (0..count).map(work).collect()
}

/// One colour attachment of a program.
#[derive(Clone, Copy)]
struct Output {
    /// `None` is the screen.
    target: Option<Target>,
    format: wgpu::TextureFormat,
    /// Empty for a location the program never writes.
    mask: wgpu::ColorWrites,
}

enum Code {
    /// Geometry gets a pipeline per [`PipelineKey`].
    Scene {
        vertex: wgpu::ShaderModule,
        fragment: wgpu::ShaderModule,
        layout: Box<wgpu::PipelineLayout>,
    },
    Screen(wgpu::RenderPipeline),
    Compute {
        pipeline: wgpu::ComputePipeline,
        groups: WorkGroups,
        local_size: [u32; 3],
    },
}

/// One compiled module set.
struct Unit {
    place: Place,
    role: Role,
    bindings: Bindings,
    outputs: Vec<Output>,
    feedback: Vec<Resource>,
    /// Offset of the pack uniforms in [`View::uniforms`].
    uniforms: u64,
    /// Offset of [`CENTER_DEPTH`] in the pack uniforms.
    center_depth: Option<usize>,
    code: Code,
}

impl Unit {
    /// Whether this geometry can go on in a pass that was opened for `leader`.
    fn joins(&self, leader: &Self, pack: &Pack) -> bool {
        let settings = self.place.settings(pack);
        self.feedback.is_empty()
            && settings.mipmaps.is_empty()
            && settings.outputs == leader.place.settings(pack).outputs
    }
}

struct Compiler<'a> {
    host: Host<'a>,
    /// Group 1 of scene programs.
    per_draw: &'a wgpu::BindGroupLayout,
    /// Group 1 of the others.
    empty: &'a wgpu::BindGroupLayout,
}

impl Compiler<'_> {
    fn unit(&self, place: Place) -> Result<Unit, String> {
        let Host { device, pack, .. } = self.host;
        let (name, modules) = place.modules(pack);
        let (role, settings) = (place.role(pack), place.settings(pack));
        let pipeline_layout = |bindings: &Bindings, per_draw: &wgpu::BindGroupLayout| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(name),
                bind_group_layouts: &[
                    Some(&bindings.frame),
                    Some(per_draw),
                    Some(&bindings.textures),
                    Some(&bindings.storage),
                ],
                immediate_size: 0,
            })
        };
        let (layout, bindings, outputs, code) = match modules {
            Modules::Compute(module) => {
                let stages = [(wgpu::ShaderStages::COMPUTE, module.source.as_str())];
                let bindings = self
                    .host
                    .bind(name, &module.layout, &stages, place.written())?;
                let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(name),
                    layout: Some(&pipeline_layout(&bindings, self.empty)),
                    module: &shader(device, name, &module.source),
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    cache: None,
                });
                let code = Code::Compute {
                    pipeline,
                    groups: module.groups,
                    local_size: module.local_size,
                };
                (&module.layout, bindings, Vec::new(), code)
            }
            Modules::Draw(modules) => {
                let stages = [
                    (wgpu::ShaderStages::VERTEX, modules.vertex.as_str()),
                    (wgpu::ShaderStages::FRAGMENT, modules.fragment.as_str()),
                ];
                let bindings = self
                    .host
                    .bind(name, &modules.layout, &stages, place.written())?;
                let outputs = self.outputs(role, settings, modules);
                let vertex = shader(device, name, &modules.vertex);
                let fragment = shader(device, name, &modules.fragment);
                let code = if let Place::Scene(_) = place {
                    let layout = pipeline_layout(&bindings, self.per_draw);
                    Code::Scene {
                        vertex,
                        fragment,
                        layout: Box::new(layout),
                    }
                } else {
                    let layout = pipeline_layout(&bindings, self.empty);
                    let targets = color_states(device, settings, &outputs, AlphaMode::Opaque);
                    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some(name),
                        layout: Some(&layout),
                        vertex: wgpu::VertexState {
                            module: &vertex,
                            entry_point: Some("main"),
                            compilation_options: Default::default(),
                            buffers: &[],
                        },
                        primitive: wgpu::PrimitiveState {
                            front_face: wgpu::FrontFace::Cw,
                            ..Default::default()
                        },
                        depth_stencil: None,
                        multisample: Default::default(),
                        fragment: Some(wgpu::FragmentState {
                            module: &fragment,
                            entry_point: Some("main"),
                            compilation_options: Default::default(),
                            targets: &targets,
                        }),
                        multiview_mask: None,
                        cache: None,
                    });
                    Code::Screen(pipeline)
                };
                (&modules.layout, bindings, outputs, code)
            }
        };
        let center_depth = layout.uniforms.iter().find(|field| {
            field.name == CENTER_DEPTH && field.ty == UniformType::Vector(Scalar::Float, 1)
        });
        Ok(Unit {
            place,
            role,
            feedback: feedback(role, settings, &bindings.sources),
            bindings,
            outputs,
            uniforms: 0,
            center_depth: center_depth.map(|field| field.offset as usize),
            code,
        })
    }

    fn outputs(
        &self,
        role: Role,
        settings: &ProgramSettings,
        modules: &DrawModules,
    ) -> Vec<Output> {
        let written = modules.written_outputs;
        let output = |(location, &index): (usize, &u8)| {
            let target = match role {
                Role::Final => None,
                Role::Shadow | Role::ShadowComposite => Some(Target::Shadow(index)),
                _ => Some(Target::Color(index)),
            };
            let (format, mask) = match target {
                None => (SCREEN_FORMAT, wgpu::ColorWrites::ALL),
                Some(target) => {
                    let chosen = self.host.targets.format(target);
                    let chosen = chosen.expect("every output is allocated");
                    (chosen.format, chosen.write_mask())
                }
            };
            Output {
                target,
                format,
                mask: if written >> location & 1 == 1 {
                    mask
                } else {
                    wgpu::ColorWrites::empty()
                },
            }
        };
        let outputs = settings.outputs.iter().take(MAX_OUTPUTS);
        outputs.enumerate().map(output).collect()
    }
}

/// Blending is left out for formats that cannot blend, as OpenGL does for integers.
fn color_states(
    device: &wgpu::Device,
    settings: &ProgramSettings,
    outputs: &[Output],
    alpha_mode: AlphaMode,
) -> Vec<Option<wgpu::ColorTargetState>> {
    let features = device.features();
    let state = |output: &Output| {
        let own = match output.target {
            Some(target) => own_blend(settings, target),
            None => settings.blend,
        };
        let blend = match own {
            None => alpha_mode.blend(),
            Some(Blend::Off) => None,
            Some(Blend::On {
                src,
                dst,
                src_alpha,
                dst_alpha,
            }) => Some(blend_state([src, dst, src_alpha, dst_alpha])),
        };
        let support = output.format.guaranteed_format_features(features).flags;
        Some(wgpu::ColorTargetState {
            format: output.format,
            blend: blend.filter(|_| support.contains(wgpu::TextureFormatFeatureFlags::BLENDABLE)),
            write_mask: output.mask,
        })
    };
    outputs.iter().map(state).collect()
}

/// A pass of `present.wgsl` over one texture.
struct Blit {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl Blit {
    fn new(
        device: &wgpu::Device,
        entry_point: &str,
        sample_type: wgpu::TextureSampleType,
        format: wgpu::TextureFormat,
    ) -> Self {
        let module = shader(device, "pack picture", include_str!("present.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(entry_point),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(entry_point),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(entry_point),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vertex_screen"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { layout, pipeline }
    }

    fn bind(&self, device: &wgpu::Device, source: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pack picture"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(source),
            }],
        })
    }

    fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        source: &wgpu::BindGroup,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pack picture"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, source, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// What a pack compiles to. Nothing in it changes with the view, the scene or time.
struct Kit {
    pack: Arc<Pack>,
    steps: Vec<Step>,
    /// The units of each step.
    runs: Vec<Range<usize>>,
    units: Vec<Unit>,
    /// The unit that draws each slot, in the order of [`SceneSlot::ALL`].
    slots: [Option<usize>; SceneSlot::ALL.len()],
    /// Before the first frame.
    flips: FlipState,
    demand: Demand,
    textures: Textures,
    per_draw: wgpu::BindGroupLayout,
    /// Group 1 of full-screen programs.
    empty: wgpu::BindGroup,
    picture: Blit,
    depth: Blit,
    /// Size of [`View::uniforms`].
    uniform_bytes: u64,
}

impl Kit {
    /// Also returns the targets the pipelines were made for, at the size of one pixel.
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: Arc<Pack>,
    ) -> Result<(Self, Targets), String> {
        let steps = plan(&pack);
        let (places, runs) = places(&pack, &steps);
        let (demand, water_shadow) = demand(&pack, &steps, &places);
        let targets = allocate(device, &pack, &demand);
        let textures = Textures::new(device, queue, &pack)?;
        let empty = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pack empty group"),
            entries: &[],
        });
        let per_draw = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pack draw"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(HOST_DRAW_BYTES as u64),
                },
                count: None,
            }],
        });

        let compiler = Compiler {
            host: Host {
                device,
                pack: &pack,
                targets: &targets,
                textures: &textures,
                water_shadow,
            },
            per_draw: &per_draw,
            empty: &empty,
        };
        let mut units = parallel(places.len(), |index| {
            guarded(device, || compiler.unit(places[index]))
        })?;
        let alignment = uniform_alignment(device);
        let mut uniform_bytes = HOST_FRAME_BYTES;
        for unit in &mut units {
            let (_, layout) = unit.place.layout(&pack);
            unit.uniforms = uniform_bytes.next_multiple_of(alignment);
            uniform_bytes = unit.uniforms + u64::from(layout.uniform_size);
        }
        let uniform_bytes = uniform_bytes.next_multiple_of(4);
        #[cfg(target_arch = "wasm32")]
        if uniform_bytes > device.limits().max_buffer_size.min(isize::MAX as u64) {
            return Err(format!(
                "WebGPU: pack uniform buffer too large ({uniform_bytes} bytes)"
            ));
        }

        let none = ProgramSettings::default();
        let flips = FlipState::new(
            steps.iter().map(|step| step.role(&pack, &none)),
            &pack.targets,
        );
        let kit = Self {
            slots: SceneSlot::ALL.map(|slot| scene_place(&pack, &places, slot)),
            empty: device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pack empty group"),
                layout: &empty,
                entries: &[],
            }),
            picture: Blit::new(
                device,
                "fragment_picture",
                wgpu::TextureSampleType::Float { filterable: false },
                TARGET_FORMAT,
            ),
            depth: Blit::new(
                device,
                "fragment_depth",
                wgpu::TextureSampleType::Depth,
                wgpu::TextureFormat::R32Float,
            ),
            pack,
            steps,
            runs,
            units,
            flips,
            demand,
            textures,
            per_draw,
            uniform_bytes,
        };
        Ok((kit, targets))
    }

    fn unit_of(&self, slot: SceneSlot) -> Option<usize> {
        self.slots[slot as usize]
    }

    /// `None` when the pack has no program for the slot.
    fn key(&self, slot: SceneSlot, alpha_mode: AlphaMode) -> Option<PipelineKey> {
        let unit = self.unit_of(slot)?;
        let outputs = &self.units[unit].outputs;
        let formats =
            std::array::from_fn(|location| outputs.get(location).map(|output| output.format));
        Some(PipelineKey::new(
            unit,
            formats,
            slot,
            alpha_mode,
            self.pack.flags.back_faces,
        ))
    }

    /// The pipelines nearly every scene needs. Others are made when they are first used.
    fn usual_keys(&self) -> Vec<PipelineKey> {
        let mut keys = Vec::new();
        for slot in SceneSlot::ALL {
            for &alpha_mode in alpha_modes(slot) {
                if let Some(key) = self.key(slot, alpha_mode)
                    && !keys.contains(&key)
                {
                    keys.push(key);
                }
            }
        }
        keys
    }

    fn scene_pipeline(&self, device: &wgpu::Device, key: &PipelineKey) -> wgpu::RenderPipeline {
        let unit = &self.units[key.unit];
        let Code::Scene {
            vertex,
            fragment,
            layout,
        } = &unit.code
        else {
            unreachable!("slots only name scene programs");
        };
        let (name, _) = unit.place.layout(&self.pack);
        let settings = unit.place.settings(&self.pack);
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(name),
            layout: Some(layout.as_ref()),
            vertex: wgpu::VertexState {
                module: vertex,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                buffers: &[Some(SCENE_VERTEX)],
            },
            primitive: wgpu::PrimitiveState {
                // The picture is upside down until it is presented.
                front_face: wgpu::FrontFace::Cw,
                cull_mode: key.culls.then_some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(key.writes_depth),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: fragment,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                targets: &color_states(device, settings, &unit.outputs, key.alpha_mode),
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

fn uniform_alignment(device: &wgpu::Device) -> u64 {
    device.limits().min_uniform_buffer_offset_alignment.into()
}

fn allocate(device: &wgpu::Device, pack: &Pack, demand: &Demand) -> Targets {
    let (settings, images) = (&pack.targets, &pack.images);
    Targets::new(device, [1, 1], demand, settings, pack.shadow, images)
}

fn buffer(device: &wgpu::Device, label: &str, size: u64, usage: wgpu::BufferUsages) -> OwnedBuffer {
    OwnedBuffer(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }))
}

/// Writes `bytes`, replacing the buffer first when it is too small. Returns whether it was.
fn fill(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    target: &mut OwnedBuffer,
    bytes: &[u8],
) -> bool {
    let length = bytes.len() as u64;
    let is_small = target.size() < length;
    if is_small {
        *target = buffer(
            device,
            "pack geometry",
            length.next_power_of_two(),
            target.usage(),
        );
    }
    queue.write_buffer(target, 0, bytes);
    is_small
}

/// The texture bound for a draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skin {
    /// An index for [`Scene::pack_texture`].
    Scene(u32),
    /// An index in [`GameTextures::bodies`].
    Body(usize),
    White,
}

/// One indexed draw.
struct Draw {
    key: PipelineKey,
    skin: Skin,
    /// Offset of its `HostDraw` block.
    block: u32,
    geometry: wgpu::Buffer,
    vertices: Range<u64>,
    index_buffer: wgpu::Buffer,
    indices: Range<u64>,
    index_count: u32,
    index_format: wgpu::IndexFormat,
}

/// The geometry of one frame. Its memory is reused by the next.
struct Draws {
    /// In the order of [`SceneSlot::ALL`].
    slots: [Vec<Draw>; SceneSlot::ALL.len()],
    sky: Vec<Draw>,
    /// `HostDraw` blocks, `stride` bytes apart.
    blocks: Vec<u8>,
    stride: usize,
}

impl Draws {
    fn new(device: &wgpu::Device) -> Self {
        Self {
            slots: Default::default(),
            sky: Vec::new(),
            blocks: Vec::new(),
            stride: HOST_DRAW_BYTES.next_multiple_of(uniform_alignment(device) as usize),
        }
    }

    /// Also lets go of the scene's buffers.
    fn clear(&mut self) {
        self.slots.iter_mut().for_each(Vec::clear);
        self.sky.clear();
        self.blocks.clear();
    }

    fn block(&mut self, block: &HostDraw) -> u32 {
        let offset = self.blocks.len();
        self.blocks.extend_from_slice(&block.bytes());
        self.blocks.resize(offset + self.stride, 0);
        offset as u32
    }

    /// What a geometry step draws, in order.
    fn lists(&self, step: Step) -> [&[Draw]; 5] {
        let of = |slot: SceneSlot| self.slots[slot as usize].as_slice();
        match step {
            Step::Shadow => [
                of(SceneSlot::ShadowSolid),
                of(SceneSlot::ShadowCutout),
                of(SceneSlot::ShadowEntities),
                of(SceneSlot::ShadowBlock),
                &[],
            ],
            Step::ShadowWater => [of(SceneSlot::ShadowWater), &[], &[], &[], &[]],
            Step::Opaque => [
                &self.sky,
                of(SceneSlot::TerrainSolid),
                of(SceneSlot::TerrainCutout),
                of(SceneSlot::Entities),
                of(SceneSlot::Block),
            ],
            Step::Translucent => [
                of(SceneSlot::BlockTranslucent),
                of(SceneSlot::EntitiesTranslucent),
                of(SceneSlot::Water),
                &[],
                &[],
            ],
            Step::Program(..) | Step::Clear | Step::ShadowMips | Step::Copy(_) => [&[]; 5],
        }
    }

    fn gather(&mut self, context: Context<'_>, view: &View) {
        let Context {
            kit,
            scene,
            camera,
            shown,
            ..
        } = context;
        let (section, hidden) = (camera.drawn_layers(), camera.hidden_liquids());
        if kit.steps.contains(&Step::Shadow) {
            let frustum = light_frustum(&view.standard, camera.render_eye(), shown.offset);
            for part in scene.pack_draws(&frustum, section, hidden) {
                if let Some(slot) = caster(kit, part.class, part.alpha_mode) {
                    self.part(context, slot, &part);
                }
            }
        }
        if kit.steps.contains(&Step::Opaque) {
            self.sky(context, view);
            for part in scene.pack_draws(&camera.frustum(), section, hidden) {
                self.part(context, receiver(part.class, part.alpha_mode), &part);
            }
        }
    }

    fn part(&mut self, context: Context<'_>, slot: SceneSlot, part: &PackDraw<'_>) {
        let Context {
            kit,
            scene,
            shown,
            frame,
            ..
        } = context;
        let (drop, opacity) = if frame.settled {
            (0.0, 1.0)
        } else {
            (part.drop, part.opacity)
        };
        if opacity <= 0.0 || (frame.settled && part.leaving) {
            return;
        }
        let alpha_mode = if part.alpha_mode == 2 {
            AlphaMode::Blended
        } else {
            AlphaMode::Opaque
        };
        let Some(key) = kit.key(slot, alpha_mode) else {
            return;
        };
        let atlas = scene.pack_texture(part.texture).map_or([1; 2], |view| {
            let size = view.texture().size();
            [size.width, size.height]
        });
        let block = self.block(&HostDraw {
            origin: add3(part.origin, shown.offset),
            drop,
            extent: part.extent,
            opacity,
            is_liquid: part.liquid.is_some(),
            stage: stage(slot),
            atlas,
            height: Some(part.origin[1]),
        });
        self.slots[slot as usize].push(Draw {
            key,
            skin: Skin::Scene(part.texture),
            block,
            geometry: part.geometry.clone(),
            vertices: part.vertices.clone(),
            index_buffer: part.index_buffer.clone(),
            indices: part.indices.clone(),
            index_count: part.index_count,
            index_format: part.index_format,
        });
    }

    fn sky(&mut self, context: Context<'_>, view: &View) {
        let Context {
            kit, camera, frame, ..
        } = context;
        let horizon = if camera.is_world() {
            WORLD_HORIZON
        } else {
            frame.bounds.0[1]
        };
        let is_below = camera.eye_position()[1] < horizon;
        for draw in &view.sky.draws {
            let (alpha_mode, skin) = match draw.part {
                SkyPart::Void if !is_below => continue,
                SkyPart::Disc | SkyPart::Void => (AlphaMode::Opaque, Skin::White),
                SkyPart::Sunset => (AlphaMode::Blended, Skin::White),
                SkyPart::Stars => (AlphaMode::Additive, Skin::White),
                SkyPart::Sun => (AlphaMode::Additive, Skin::Body(0)),
                SkyPart::Moon => (AlphaMode::Additive, Skin::Body(1)),
            };
            let slot = if draw.textured {
                SceneSlot::SkyTextured
            } else {
                SceneSlot::SkyBasic
            };
            let Some(key) = kit.key(slot, alpha_mode) else {
                continue;
            };
            let block = self.block(&HostDraw {
                origin: add3(camera.render_eye(), draw.origin),
                drop: 0.0,
                extent: draw.extent,
                opacity: 1.0,
                is_liquid: false,
                stage: draw.stage,
                atlas: [1; 2],
                height: None,
            });
            let indices = draw.indices();
            let index_format = wgpu::IndexFormat::Uint16;
            let bytes = u64::from(index_format.byte_size());
            self.sky.push(Draw {
                key,
                skin,
                block,
                geometry: view.sky.vertices.clone(),
                vertices: 0..view.sky.vertices.size(),
                index_buffer: view.sky.indices.clone(),
                indices: u64::from(indices.start) * bytes..u64::from(indices.end) * bytes,
                index_count: indices.end - indices.start,
                index_format,
            });
        }
    }
}

/// The slot that draws a part for the camera.
fn receiver(class: PartClass, alpha_mode: u32) -> SceneSlot {
    match (class, alpha_mode) {
        (PartClass::Terrain, 0) => SceneSlot::TerrainSolid,
        (PartClass::Terrain, 1) => SceneSlot::TerrainCutout,
        (PartClass::Terrain, _) => SceneSlot::Water,
        (PartClass::BlockEntity, 0 | 1) => SceneSlot::Block,
        (PartClass::BlockEntity, _) => SceneSlot::BlockTranslucent,
        (PartClass::Entity, 0 | 1) => SceneSlot::Entities,
        (PartClass::Entity, _) => SceneSlot::EntitiesTranslucent,
    }
}

/// The slot that draws a part for the light, unless the pack leaves it out of shadows.
fn caster(kit: &Kit, class: PartClass, alpha_mode: u32) -> Option<SceneSlot> {
    let flags = &kit.pack.flags;
    let (slot, is_wanted) = match (class, alpha_mode) {
        (PartClass::Terrain, 0) => (SceneSlot::ShadowSolid, flags.shadow_terrain),
        (PartClass::Terrain, 1) => (SceneSlot::ShadowCutout, flags.shadow_terrain),
        (PartClass::Terrain, _) => (SceneSlot::ShadowWater, flags.shadow_translucent),
        (PartClass::BlockEntity, _) => (SceneSlot::ShadowBlock, flags.shadow_block_entities),
        (PartClass::Entity, _) => (SceneSlot::ShadowEntities, flags.shadow_entities),
    };
    is_wanted.then_some(slot)
}

fn float(uniforms: &StandardUniforms, name: &str) -> f32 {
    match uniforms.get(name) {
        Some(Value::Scalar(expr::Value::Float(value))) => value,
        other => unreachable!("{name} is {other:?}"),
    }
}

fn vec3(uniforms: &StandardUniforms, name: &str) -> Vec3 {
    match uniforms.get(name) {
        Some(Value::Scalar(expr::Value::Vec3(value))) => value,
        other => unreachable!("{name} is {other:?}"),
    }
}

fn mat4(uniforms: &StandardUniforms, name: &str) -> Mat4 {
    match uniforms.get(name) {
        Some(Value::Mat4(value)) => value,
        other => unreachable!("{name} is {other:?}"),
    }
}

/// The volume that the shadow map covers. `eye` is relative to the render origin, which `offset`
/// moves core positions to.
fn light_frustum(uniforms: &StandardUniforms, eye: Vec3, offset: Vec3) -> Frustum {
    let mut matrix = multiply4(
        &mat4(uniforms, "shadowProjection"),
        &mat4(uniforms, "shadowModelView"),
    );
    // Pack matrices start from the eye, the frustum from the render origin.
    let [x, y, z] = eye;
    for row in 0..4 {
        matrix[12 + row] -= matrix[row] * x + matrix[4 + row] * y + matrix[8 + row] * z;
    }
    // From OpenGL's depth of -w..w to 0..w.
    for column in matrix.as_chunks_mut::<4>().0 {
        column[2] = (column[2] + column[3]) * 0.5;
    }
    Frustum::from_view_projection(&matrix, offset)
}

/// [`StandardUniforms`] with the measured [`CENTER_DEPTH`].
struct GameInputs<'a> {
    standard: &'a StandardUniforms,
    center_depth: f32,
    /// Set once an expression reads it.
    is_depth_read: Cell<bool>,
}

impl Inputs for GameInputs<'_> {
    fn get(&self, name: &str) -> Option<expr::Value> {
        if name == CENTER_DEPTH {
            self.is_depth_read.set(true);
            return Some(expr::Value::Float(self.center_depth));
        }
        Inputs::get(self.standard, name)
    }

    fn matrix(&self, name: &str) -> Option<[f32; 16]> {
        self.standard.matrix(name)
    }
}

/// Nothing was measured, or its value has been read.
const IDLE: u8 = 0;
/// A copy is on its way.
const PENDING: u8 = 1;
/// The copy can be read.
const READY: u8 = 2;

/// `centerDepthSmooth`. One pixel is read back at a time, whenever the last one has arrived, so
/// that no frame waits for the GPU.
struct CenterDepth {
    texel: OwnedView,
    readback: OwnedBuffer,
    state: Arc<AtomicU8>,
    source: Option<wgpu::BindGroup>,
    measured: f32,
    smooth: f32,
}

impl CenterDepth {
    fn new(device: &wgpu::Device) -> Self {
        let texel = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pack centre depth"),
            size: wgpu::Extent3d::default(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self {
            texel: OwnedView(texel.create_view(&wgpu::TextureViewDescriptor::default())),
            readback: buffer(
                device,
                "pack centre depth",
                wgpu::COPY_BYTES_PER_ROW_ALIGNMENT.into(),
                wgpu::BufferUsages::MAP_READ,
            ),
            state: Arc::new(AtomicU8::new(IDLE)),
            source: None,
            measured: 1.0,
            smooth: 1.0,
        }
    }

    /// Takes a value that has arrived and moves the smooth one along. `halflife` is in ticks.
    fn advance(&mut self, device: &wgpu::Device, seconds: f32, halflife: f32) {
        if cfg!(not(target_arch = "wasm32")) && self.state.load(Ordering::Acquire) == PENDING {
            // Runs the callbacks of finished work without waiting for more.
            let _ = device.poll(wgpu::PollType::Poll);
        }
        if self.state.load(Ordering::Acquire) == READY {
            if let Ok(bytes) = self.readback.slice(..4).get_mapped_range()
                && let Some(value) = bytes.first_chunk()
            {
                self.measured = f32::from_le_bytes(*value);
            }
            self.readback.unmap();
            self.state.store(IDLE, Ordering::Release);
        }
        let halflives = seconds * TICKS_PER_SECOND / halflife.max(1e-3);
        self.smooth += (self.measured - self.smooth) * (1.0 - (-halflives * LN_2).exp());
    }

    fn measure(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        blit: &Blit,
        depth: &wgpu::TextureView,
    ) {
        if self.state.load(Ordering::Acquire) != IDLE {
            return;
        }
        let source = self.source.get_or_insert_with(|| blit.bind(device, depth));
        blit.draw(encoder, &self.texel, source);
        encoder.copy_texture_to_buffer(
            self.texel.texture().as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d::default(),
        );
        self.state.store(PENDING, Ordering::Release);
        let state = Arc::clone(&self.state);
        encoder.map_buffer_on_submit(&self.readback, wgpu::MapMode::Read, .., move |result| {
            let next = if result.is_ok() { READY } else { IDLE };
            state.store(next, Ordering::Release);
        });
    }
}

/// The uploaded [`sky::mesh`].
struct Sky {
    frame: Option<SkyFrame>,
    vertices: OwnedBuffer,
    indices: OwnedBuffer,
    draws: Vec<SkyDraw>,
}

impl Sky {
    fn new(device: &wgpu::Device) -> Self {
        let create = |usage| buffer(device, "pack sky", 4, usage);
        Self {
            frame: None,
            vertices: create(wgpu::BufferUsages::VERTEX),
            indices: create(wgpu::BufferUsages::INDEX),
            draws: Vec::new(),
        }
    }

    fn update(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, frame: SkyFrame) {
        if self.frame.replace(frame) == Some(frame) {
            return;
        }
        let mesh = sky::mesh(&frame);
        self.draws = mesh.draws;
        if !self.draws.is_empty() {
            let indices: Vec<u8> = mesh
                .indices
                .iter()
                .flat_map(|index| index.to_le_bytes())
                .collect();
            fill(device, queue, &mut self.vertices, &mesh.bytes);
            fill(device, queue, &mut self.indices, &indices);
        }
    }
}

/// The scene's textures that bind groups hold on to.
#[derive(Default)]
struct SceneTextures {
    atlas: Option<wgpu::TextureView>,
    normals: Option<wgpu::TextureView>,
    specular: Option<wgpu::TextureView>,
}

impl SceneTextures {
    fn is_of(&self, scene: &Scene) -> bool {
        let [normals, specular] = scene.pack_materials();
        self.atlas.as_ref() == scene.pack_texture(0)
            && self.normals.as_ref() == normals
            && self.specular.as_ref() == specular
    }

    fn of(scene: &Scene) -> Self {
        let [normals, specular] = scene.pack_materials();
        Self {
            atlas: scene.pack_texture(0).cloned(),
            normals: normals.cloned(),
            specular: specular.cloned(),
        }
    }
}

/// Groups 2 and 3 of a unit for one state of the flips.
struct Bound {
    sides: Sides,
    /// `None` for units that sample no draw's texture.
    skin: Option<Skin>,
    groups: [wgpu::BindGroup; 2],
}

/// What stays the same while one frame is recorded.
#[derive(Clone, Copy)]
struct Context<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    kit: &'a Kit,
    scene: &'a Scene,
    camera: &'a Camera,
    /// Its frame relative to the render origin.
    shown: &'a FrameCamera,
    frame: &'a PackFrame,
}

/// The buffers and history of one picture.
struct View {
    /// Whose history it is.
    scene: Option<u64>,
    /// Zero before the first frame.
    size: [u32; 2],
    /// The buffers are new, so the setup programs have to run.
    is_fresh: bool,
    targets: Targets,
    /// What `final` draws to.
    screen: Option<OwnedView>,
    /// `bufferObject`s by index.
    storage: BTreeMap<u8, OwnedBuffer>,
    flips: FlipState,

    standard: StandardUniforms,
    custom: CustomUniforms,
    center_depth: CenterDepth,
    reads_center_depth: bool,
    seconds: f32,
    frame: u32,

    /// The `HostFrame` block, then the pack uniforms of every unit.
    uniforms: OwnedBuffer,
    uniform_bytes: Vec<u8>,
    scratch: Vec<u8>,
    /// The `HostDraw` blocks.
    blocks: OwnedBuffer,

    sky: Sky,
    lightmap: OwnedView,
    /// Sine of the sun's altitude that the light map was made for.
    sun_height: Option<f32>,
    /// `None` before the first frame.
    game: Option<GameTextures>,
    textures: SceneTextures,

    /// Group 0 of every unit.
    frame_groups: Vec<wgpu::BindGroup>,
    /// Group 1 of scene units.
    draw_group: wgpu::BindGroup,
    /// By unit. Holds an entry per side that uncleared buffers start on and per texture.
    bound: Vec<Vec<Bound>>,
    /// Copies for [`feedback`].
    copies: Vec<(Resource, OwnedView)>,
    presented: Vec<(Side, wgpu::BindGroup)>,
}

/// The side a sampler reads. Only colour buffers have two.
fn read_side(resource: Resource, sides: Sides) -> Side {
    match resource {
        Resource::Target(target) => sides.read(target),
        _ => Side::A,
    }
}

fn bind_blocks(device: &wgpu::Device, kit: &Kit, blocks: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("pack draw"),
        layout: &kit.per_draw,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: blocks,
                offset: 0,
                size: wgpu::BufferSize::new(HOST_DRAW_BYTES as u64),
            }),
        }],
    })
}

impl View {
    /// `targets` come from [`allocate`].
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, kit: &Kit, targets: Targets) -> Self {
        let uniforms = buffer(
            device,
            "pack uniforms",
            kit.uniform_bytes,
            wgpu::BufferUsages::UNIFORM,
        );
        let frame_groups = kit
            .units
            .iter()
            .map(|unit| {
                let (name, layout) = unit.place.layout(&kit.pack);
                let entry = |binding, offset, size| wgpu::BindGroupEntry {
                    binding,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &uniforms,
                        offset,
                        size: wgpu::BufferSize::new(size),
                    }),
                };
                let entries = [
                    entry(1, 0, HOST_FRAME_BYTES),
                    entry(0, unit.uniforms, layout.uniform_size.into()),
                ];
                let count = 1 + usize::from(layout.uniform_size > 0);
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(name),
                    layout: &unit.bindings.frame,
                    entries: &entries[..count],
                })
            })
            .collect();
        let blocks = buffer(device, "pack draws", 1 << 14, wgpu::BufferUsages::UNIFORM);
        let dark = lightmap(0.0);
        Self {
            scene: None,
            size: [0; 2],
            is_fresh: true,
            targets,
            screen: None,
            storage: BTreeMap::new(),
            flips: kit.flips.clone(),
            standard: StandardUniforms::default(),
            custom: kit.pack.custom_uniforms(),
            center_depth: CenterDepth::new(device),
            reads_center_depth: kit.units.iter().any(|unit| unit.center_depth.is_some()),
            seconds: 0.0,
            frame: 0,
            uniforms,
            uniform_bytes: vec![0; kit.uniform_bytes as usize],
            scratch: Vec::new(),
            draw_group: bind_blocks(device, kit, &blocks),
            blocks,
            sky: Sky::new(device),
            lightmap: OwnedView(image(
                device,
                queue,
                "pack light map",
                [LIGHTMAP_SIDE; 2],
                &dark,
            )),
            sun_height: Some(0.0),
            game: None,
            textures: SceneTextures::default(),
            frame_groups,
            bound: kit.units.iter().map(|_| Vec::new()).collect(),
            copies: Vec::new(),
            presented: Vec::new(),
        }
    }

    fn forget_bindings(&mut self) {
        self.bound.iter_mut().for_each(Vec::clear);
        self.copies.clear();
        self.presented.clear();
        self.center_depth.source = None;
    }

    /// A new scene needs fresh history, including fixed-size targets such as shadow maps.
    fn follow<'a>(
        slot: &'a mut Option<Self>,
        context: Context<'_>,
        size: [u32; 2],
    ) -> &'a mut Self {
        let Context {
            device,
            queue,
            kit,
            frame,
            ..
        } = context;
        if let Some(last) = slot.as_ref().and_then(|view| view.scene)
            && last != frame.scene
        {
            *slot = None;
        }
        let view = slot.get_or_insert_with(|| {
            let targets = allocate(device, &kit.pack, &kit.demand);
            Self::new(device, queue, kit, targets)
        });
        view.scene = Some(frame.scene);
        view.update(context, size);
        view
    }

    fn update(&mut self, context: Context<'_>, size: [u32; 2]) {
        let Context {
            device,
            queue,
            kit,
            scene,
            ..
        } = context;
        let resized = self.size != size;
        let pack = scene.resource_pack();
        let reload = !self.game.as_ref().is_some_and(|game| game.is_from(pack));
        let rebind = !self.textures.is_of(scene);
        if resized || reload || rebind {
            self.forget_bindings();
        }
        if resized {
            self.screen = None;
            self.size = size;
            self.targets.resize(device, size);
            self.screen = draws_screen(&kit.pack).then(|| OwnedView(screen(device, size)));
            self.allocate_storage(context);
            self.is_fresh = true;
        }
        if reload {
            self.game = None;
            self.game = Some(GameTextures::new(
                device,
                queue,
                &kit.pack,
                pack,
                #[cfg(not(target_arch = "wasm32"))]
                context.frame.resource_pack_fallback,
            ));
        }
        if rebind {
            self.textures = SceneTextures::of(scene);
        }
    }

    /// Keeps the buffers whose size does not follow the view.
    fn allocate_storage(&mut self, context: Context<'_>) {
        let Context {
            device, queue, kit, ..
        } = context;
        let mut indices = BTreeSet::new();
        for unit in &kit.units {
            let (_, layout) = unit.place.layout(&kit.pack);
            indices.extend(layout.buffers.iter().map(|slot| slot.index));
            if let Code::Compute {
                groups: WorkGroups::Indirect { buffer, .. },
                ..
            } = unit.code
            {
                indices.insert(buffer);
            }
        }
        for index in indices {
            let defined = kit.pack.buffers.get(&index);
            let bytes = targets::storage_bytes(&kit.pack, index, self.size);
            let known = self.storage.get(&index);
            if known.is_some_and(|known| known.size() == bytes) {
                continue;
            }
            self.storage.remove(&index);
            let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT;
            let storage = buffer(device, "pack storage", bytes, usage);
            if let Some(defined) = defined
                && !defined.contents.is_empty()
            {
                let (words, tail) = defined.contents.as_chunks::<4>();
                let aligned = words.as_flattened();
                if !aligned.is_empty() {
                    queue.write_buffer(&storage, 0, aligned);
                }
                if !tail.is_empty() {
                    let mut last = [0; 4];
                    last[..tail.len()].copy_from_slice(tail);
                    queue.write_buffer(&storage, aligned.len() as u64, &last);
                }
            }
            self.storage.insert(index, storage);
        }
    }

    /// Moves time, the camera and the sun on, and uploads what depends on them.
    fn advance(&mut self, context: Context<'_>) {
        let Context {
            device,
            queue,
            kit,
            camera,
            frame,
            ..
        } = context;
        let (low, high) = frame.bounds;
        let lowest = (low[1] + 0.5).floor() as i32;
        self.seconds = (self.seconds + frame.seconds) % 3600.0;
        let frame_seconds = if self.is_fresh {
            WARM_UP_SECONDS
        } else {
            frame.frame_seconds
        };
        self.standard.advance(&FrameInput {
            camera,
            size: (self.size[0], self.size[1]),
            minute: frame.minute,
            seconds: self.seconds,
            frame_seconds,
            frame_index: self.frame,
            shadow: &kit.pack.shadow,
            shadow_centre: if camera.is_world() {
                camera.focus()
            } else {
                std::array::from_fn(|axis| (f64::from(low[axis]) + f64::from(high[axis])) * 0.5)
            },
            layers: (lowest, (high[1] - 0.5).ceil() as i32),
            // Negative layers only exist in regions, whose heights are those of their world.
            lift: if camera.is_world() || lowest < 0 {
                0
            } else {
                (GROUND - lowest).max(0)
            },
            world: kit.pack.world,
        });
        self.frame = self.frame.wrapping_add(1);

        let halflife = kit.pack.constants.center_depth_halflife;
        self.center_depth.advance(device, frame_seconds, halflife);
        let inputs = GameInputs {
            standard: &self.standard,
            center_depth: self.center_depth.smooth,
            is_depth_read: Cell::new(false),
        };
        self.custom.update(&inputs, frame_seconds);
        self.reads_center_depth |= inputs.is_depth_read.get();
        self.write_uniforms(context);

        let sun_angle = float(&self.standard, "sunAngle");
        let sun_height = (sun_angle * TAU).sin();
        if self.sun_height.replace(sun_height) != Some(sun_height) {
            write(queue, self.lightmap.texture(), &lightmap(sun_height));
        }
        let flags = &kit.pack.flags;
        let sky_slots = [SceneSlot::SkyBasic, SceneSlot::SkyTextured];
        if sky_slots.iter().any(|&slot| kit.unit_of(slot).is_some()) {
            let sky = SkyFrame {
                sun_angle: (sun_angle - 0.25).rem_euclid(1.0),
                sun_path_rotation: kit.pack.shadow.sun_path_rotation,
                sky_color: vec3(&self.standard, "skyColor"),
                fog_color: vec3(&self.standard, "fogColor"),
                show: SkyFlags {
                    sky: flags.sky,
                    stars: flags.stars,
                    sun: flags.sun,
                    moon: flags.moon,
                },
            };
            self.sky.update(device, queue, sky);
        }
    }

    fn write_uniforms(&mut self, context: Context<'_>) {
        let Context {
            queue,
            kit,
            camera,
            shown,
            ..
        } = context;
        let [x, y, z] = camera.render_eye();
        let host_frame = shown.section.into_iter().chain([x, y, z, 0.0]);
        let words = self.uniform_bytes.as_chunks_mut::<4>().0;
        for (word, value) in words.iter_mut().zip(host_frame) {
            *word = value.to_le_bytes();
        }
        let has_own_depth = self.custom.get(CENTER_DEPTH).is_some();
        for unit in &kit.units {
            let (_, layout) = unit.place.layout(&kit.pack);
            if layout.uniform_size == 0 {
                continue;
            }
            // Without a test nothing may be discarded.
            let test = unit.place.settings(&kit.pack).alpha_test;
            let alpha_reference = test.map(|test| test.map_or(0.0, |test| test.reference));
            uniforms::encode(
                &layout.uniforms,
                layout.uniform_size,
                &self.standard,
                &self.custom,
                alpha_reference,
                &mut self.scratch,
            );
            if let Some(offset) = unit.center_depth
                && !has_own_depth
            {
                let depth = self.center_depth.smooth.to_le_bytes();
                self.scratch[offset..offset + 4].copy_from_slice(&depth);
            }
            let start = unit.uniforms as usize;
            self.uniform_bytes[start..start + self.scratch.len()].copy_from_slice(&self.scratch);
        }
        queue.write_buffer(&self.uniforms, 0, &self.uniform_bytes);
    }

    fn write_blocks(&mut self, context: Context<'_>, blocks: &[u8]) {
        let Context {
            device, queue, kit, ..
        } = context;
        if !blocks.is_empty() && fill(device, queue, &mut self.blocks, blocks) {
            self.draw_group = bind_blocks(device, kit, &self.blocks);
        }
    }

    /// The position in [`Self::bound`] of the bind groups for one draw or dispatch.
    fn bind(&mut self, context: Context<'_>, index: usize, sides: Sides, skin: Skin) -> usize {
        let Context { device, kit, .. } = context;
        let unit = &kit.units[index];
        let is_skinned = unit.bindings.sources.contains(&Source::Draw);
        let skin = is_skinned.then_some(skin);
        let mut known = self.bound[index].iter();
        if let Some(known) = known.position(|bound| bound.sides == sides && bound.skin == skin) {
            return known;
        }

        let (name, layout) = unit.place.layout(&kit.pack);
        let slots = || layout.textures.iter().zip(&unit.bindings.sources);
        let sampled: Vec<_> = slots()
            .map(|(slot, &source)| self.sampled(context, unit, slot, source, sides, skin))
            .collect();
        let entries: Vec<_> = slots()
            .zip(&sampled)
            .flat_map(|((slot, _), (view, sampler))| {
                [
                    wgpu::BindGroupEntry {
                        binding: slot.binding,
                        resource: wgpu::BindingResource::TextureView(view),
                    },
                    wgpu::BindGroupEntry {
                        binding: slot.binding + 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ]
            })
            .collect();
        let textures = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(name),
            layout: &unit.bindings.textures,
            entries: &entries,
        });

        let images = layout.images.iter().map(|slot| {
            let target = image_target(&slot.name);
            let side = target.map_or(Side::A, |target| sides.read(target));
            let view = self.targets.image(&slot.name, side);
            wgpu::BindGroupEntry {
                binding: slot.binding,
                resource: wgpu::BindingResource::TextureView(
                    view.expect("Host::bind checks every image"),
                ),
            }
        });
        let buffers = layout.buffers.iter().map(|slot| wgpu::BindGroupEntry {
            binding: slot.binding,
            resource: self.storage[&slot.index].as_entire_binding(),
        });
        let entries: Vec<_> = images.chain(buffers).collect();
        let storage = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(name),
            layout: &unit.bindings.storage,
            entries: &entries,
        });

        let bound = &mut self.bound[index];
        bound.push(Bound {
            sides,
            skin,
            groups: [textures, storage],
        });
        bound.len() - 1
    }

    fn sampled(
        &self,
        context: Context<'_>,
        unit: &Unit,
        slot: &TextureSlot,
        source: Source,
        sides: Sides,
        skin: Option<Skin>,
    ) -> (wgpu::TextureView, wgpu::Sampler) {
        let Context {
            device, kit, scene, ..
        } = context;
        let textures = &kit.textures;
        let files = self.game.as_ref().expect("Self::follow loads them");
        let own = |side: Side| {
            let mipmaps = &unit.place.settings(&kit.pack).mipmaps;
            let view = self.targets.view(&slot.name, side);
            let sampler = self.targets.sampler(&slot.name, slot.sampling, mipmaps);
            view.cloned()
                .zip(sampler.cloned())
                .expect("Host::bind checks every buffer")
        };
        let nearest = |view: Option<&wgpu::TextureView>, flat: &wgpu::TextureView| {
            (view.unwrap_or(flat).clone(), textures.nearest.clone())
        };
        match source {
            Source::Buffer(resource) => {
                let (view, sampler) = own(read_side(resource, sides));
                let copy = self
                    .copies
                    .iter()
                    .find(|(copied, _)| *copied == resource && unit.feedback.contains(&resource));
                (copy.map_or(view, |(_, copy)| copy.0.clone()), sampler)
            }
            Source::Image => own(Side::A),
            Source::Custom(index) => match (&textures.custom[index], &files.files[index]) {
                (Some(custom), _) => custom.clone(),
                (None, Some(file)) => (file.clone(), textures.repeating.clone()),
                (None, None) => textures.blank(device, slot),
            },
            Source::Draw => {
                let view = match skin {
                    Some(Skin::Scene(index)) => scene.pack_texture(index),
                    Some(Skin::Body(index)) => files.bodies.get(index),
                    Some(Skin::White) | None => None,
                };
                nearest(view, &textures.white)
            }
            Source::Atlas => nearest(self.textures.atlas.as_ref(), &textures.white),
            Source::Lightmap => (self.lightmap.clone(), textures.linear.clone()),
            Source::Normals => nearest(self.textures.normals.as_ref(), &textures.normals),
            Source::Specular => nearest(self.textures.specular.as_ref(), &textures.specular),
            Source::Blank => textures.blank(device, slot),
        }
    }

    fn attachment(&self, output: &Output, sides: Sides) -> &wgpu::TextureView {
        let view = match output.target {
            None => self.screen.as_deref(),
            Some(target) => self
                .targets
                .attachment(Resource::Target(target), sides.write(target)),
        };
        view.expect("every output is allocated")
    }

    /// Opens a pass over what `unit` draws to. Nothing is cleared.
    fn begin<'e>(
        &self,
        kit: &Kit,
        encoder: &'e mut wgpu::CommandEncoder,
        unit: &Unit,
        sides: Sides,
    ) -> Result<wgpu::RenderPass<'e>, String> {
        let (name, _) = unit.place.layout(&kit.pack);
        let depth = match unit.role {
            Role::Shadow => Some(Resource::ShadowDepth(0)),
            Role::Scene => Some(Resource::Depth(0)),
            _ => None,
        };
        let depth = depth.map(|map| {
            let view = self.targets.attachment(map, Side::A);
            view.expect("geometry always has a depth buffer")
        });
        let outputs = unit.outputs.iter();
        let mut sizes = outputs
            .map(|output| self.attachment(output, sides))
            .chain(depth)
            .map(|view| view.texture().size());
        let first = sizes.next();
        if sizes.any(|size| Some(size) != first) {
            return Err(t!("graphics.pack.buffer_sizes", name = name));
        }

        let colors: [Option<wgpu::RenderPassColorAttachment<'_>>; MAX_OUTPUTS] =
            std::array::from_fn(|location| {
                Some(wgpu::RenderPassColorAttachment {
                    view: self.attachment(unit.outputs.get(location)?, sides),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })
            });
        Ok(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(name),
            color_attachments: &colors[..unit.outputs.len()],
            depth_stencil_attachment: depth.map(|view| wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        }))
    }

    fn generate_mips(
        &self,
        kit: &Kit,
        encoder: &mut wgpu::CommandEncoder,
        unit: &Unit,
        sides: Sides,
    ) {
        for &target in &unit.place.settings(&kit.pack).mipmaps {
            let side = sides.read(target);
            self.targets
                .generate_mips(encoder, Resource::Target(target), side);
        }
    }

    /// Runs the compute modules of a full-screen program, then draws it.
    fn run(
        &mut self,
        context: Context<'_>,
        encoder: &mut wgpu::CommandEncoder,
        units: Range<usize>,
        sides: Sides,
    ) -> Result<(), String> {
        let kit = context.kit;
        if let Some(first) = kit.units[units.clone()].first() {
            self.generate_mips(kit, encoder, first, sides);
        }
        for index in units {
            let bound = self.bind(context, index, sides, Skin::Scene(0));
            let unit = &kit.units[index];
            let (name, _) = unit.place.layout(&kit.pack);
            let [textures, storage] = &self.bound[index][bound].groups;
            let groups = [&self.frame_groups[index], &kit.empty, textures, storage];
            match &unit.code {
                Code::Compute {
                    pipeline,
                    groups: work_groups,
                    local_size,
                } => {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some(name),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(pipeline);
                    for (slot, group) in (0..).zip(groups) {
                        pass.set_bind_group(slot, group, &[]);
                    }
                    match dispatch(*work_groups, *local_size, self.size) {
                        Dispatch::Direct([x, y, z]) => pass.dispatch_workgroups(x, y, z),
                        Dispatch::Indirect { buffer, offset } => {
                            pass.dispatch_workgroups_indirect(&self.storage[&buffer], offset);
                        }
                    }
                }
                Code::Screen(pipeline) => {
                    let mut pass = self.begin(kit, encoder, unit, sides)?;
                    pass.set_pipeline(pipeline);
                    for (slot, group) in (0..).zip(groups) {
                        pass.set_bind_group(slot, group, &[]);
                    }
                    if let Some(viewport) = unit.place.settings(&kit.pack).viewport {
                        let size = self.attachment(&unit.outputs[0], sides).texture().size();
                        let [x, y, width, height] = viewport_rect(size, viewport);
                        pass.set_viewport(x, y, width, height, 0.0, 1.0);
                    }
                    pass.draw(0..3, 0..1);
                    drop(pass);
                    if unit.role == Role::ShadowComposite {
                        for target in unit.outputs.iter().filter_map(|output| output.target) {
                            self.targets.generate_mips(
                                encoder,
                                Resource::Target(target),
                                sides.write(target),
                            );
                        }
                    }
                }
                Code::Scene { .. } => unreachable!("steps only run full-screen programs"),
            }
        }
        Ok(())
    }

    /// Draws `lists` in order. Programs with the same outputs share a pass, unless one of them
    /// needs copies first.
    fn geometry(
        &mut self,
        context: Context<'_>,
        pipelines: &mut HashMap<PipelineKey, wgpu::RenderPipeline>,
        encoder: &mut wgpu::CommandEncoder,
        lists: [&[Draw]; 5],
        sides: Sides,
    ) -> Result<(), String> {
        let Context { device, kit, .. } = context;
        let mut draws = lists.into_iter().flatten().peekable();
        while let Some(leader) = draws.peek().map(|draw| draw.key.unit) {
            let unit = &kit.units[leader];
            self.generate_mips(kit, encoder, unit, sides);
            self.copy_feedback(device, encoder, unit, sides);
            let mut pass = self.begin(kit, encoder, unit, sides)?;
            let mut pipeline = None;
            let mut bound = None;
            while let Some(draw) = draws.next_if(|draw| {
                draw.key.unit == leader || kit.units[draw.key.unit].joins(unit, &kit.pack)
            }) {
                if pipeline != Some(draw.key) {
                    let compiled = pipelines
                        .entry(draw.key)
                        .or_insert_with(|| kit.scene_pipeline(device, &draw.key));
                    pass.set_pipeline(compiled);
                    pipeline = Some(draw.key);
                }
                let index = draw.key.unit;
                if bound != Some((index, draw.skin)) {
                    let at = self.bind(context, index, sides, draw.skin);
                    let [textures, storage] = &self.bound[index][at].groups;
                    pass.set_bind_group(0, &self.frame_groups[index], &[]);
                    pass.set_bind_group(2, textures, &[]);
                    pass.set_bind_group(3, storage, &[]);
                    bound = Some((index, draw.skin));
                }
                pass.set_bind_group(1, &self.draw_group, &[draw.block]);
                pass.set_vertex_buffer(0, draw.geometry.slice(draw.vertices.clone()));
                let indices = draw.index_buffer.slice(draw.indices.clone());
                pass.set_index_buffer(indices, draw.index_format);
                pass.draw_indexed(0..draw.index_count, 0, 0..1);
            }
        }
        Ok(())
    }

    fn copy_feedback(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        unit: &Unit,
        sides: Sides,
    ) {
        for &resource in &unit.feedback {
            let source = self
                .targets
                .attachment(resource, read_side(resource, sides))
                .expect("the program draws to it")
                .texture();
            let known = self.copies.iter().position(|(known, _)| *known == resource);
            let index = known.unwrap_or_else(|| {
                let copy = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("pack buffer copy"),
                    size: source.size(),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: source.format(),
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = copy.create_view(&wgpu::TextureViewDescriptor::default());
                self.copies.push((resource, OwnedView(view)));
                self.copies.len() - 1
            });
            encoder.copy_texture_to_texture(
                source.as_image_copy(),
                self.copies[index].1.texture().as_image_copy(),
                source.size(),
            );
        }
    }

    fn shadow_mips(&self, encoder: &mut wgpu::CommandEncoder, sides: Sides) {
        for index in [0, 1] {
            let color = Target::Shadow(index);
            for (map, side) in [
                (Resource::ShadowDepth(index), Side::A),
                (Resource::Target(color), sides.read(color)),
            ] {
                self.targets.generate_mips(encoder, map, side);
            }
        }
    }

    /// Shows the picture in `target`, the right way up.
    fn present(
        &mut self,
        context: Context<'_>,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
    ) {
        let Context { device, kit, .. } = context;
        let color = Target::Color(0);
        let side = match self.screen {
            Some(_) => Side::A,
            None => self.flips.finished(color),
        };
        let known = self.presented.iter().position(|(known, _)| *known == side);
        let index = known.unwrap_or_else(|| {
            let picture = self
                .screen
                .as_deref()
                .or_else(|| self.targets.attachment(Resource::Target(color), side));
            let picture = picture.expect("the picture is allocated");
            let source = kit.picture.bind(device, picture);
            self.presented.push((side, source));
            self.presented.len() - 1
        });
        kit.picture.draw(encoder, target, &self.presented[index].1);
    }
}

fn screen(device: &wgpu::Device, [width, height]: [u32; 2]) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("pack screen"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

/// What a frame needs to know besides the camera and the geometry.
#[derive(Clone, Copy)]
pub(crate) struct PackFrame {
    /// Identifies the scene. Temporal effects start over when it changes.
    pub scene: u64,
    #[cfg(not(target_arch = "wasm32"))]
    resource_pack_fallback: Option<ResourcePackFallback>,
    /// Minute of the day; 720 is noon.
    pub minute: f32,
    /// Since the last frame drawn, which moves animations on.
    pub seconds: f32,
    /// What packs are told instead, which paces the effects that adapt over time.
    pub frame_seconds: f32,
    /// Lowest and highest corner of the build in core positions.
    pub bounds: ([f32; 3], [f32; 3]),
    /// Draws entering columns in place and leaves out leaving ones.
    pub settled: bool,
}

/// A compiled pack and the live view it draws.
pub(crate) struct PackRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    kit: Shared<Kit>,
    pipelines: HashMap<PipelineKey, wgpu::RenderPipeline>,
    draws: Draws,
    view: Option<View>,
}

impl PackRenderer {
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn validate_web(
        pack: &Pack,
        device: &wgpu::Device,
        size: (u32, u32),
        scene: &Scene,
    ) -> Result<(u32, u32), targets::WebError> {
        let textures = scene.texture_owners.borrow();
        let texture_bytes: u64 = textures
            .iter()
            .map(|view| &view.0)
            .chain(scene.pack_materials().into_iter().flatten())
            .map(|view| {
                let size = view.texture().size();
                u64::from(size.width) * u64::from(size.height) * 4
            })
            .sum();
        let game_bytes = super::bindings::game_texture_bytes(pack, scene.resource_pack());
        let scene_bytes = scene.geometry_bytes() + texture_bytes + game_bytes;
        targets::validate_web(pack, device, size.into(), scene_bytes).map(Into::into)
    }

    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: Arc<Pack>,
    ) -> Result<Self, String> {
        guarded(device, || {
            let (kit, targets) = Kit::new(device, queue, pack)?;
            let keys = kit.usual_keys();
            let pipelines = parallel(keys.len(), |index| {
                guarded(device, || Ok(kit.scene_pipeline(device, &keys[index])))
            })?;
            Ok(Self {
                device: device.clone(),
                queue: queue.clone(),
                pipelines: keys.into_iter().zip(pipelines).collect(),
                draws: Draws::new(device),
                view: Some(View::new(device, queue, &kit, targets)),
                kit: Shared::new(kit),
            })
        })
    }

    pub(crate) fn is_for(&self, pack: &Arc<Pack>) -> bool {
        Arc::ptr_eq(&self.kit.pack, pack)
    }

    /// Discard scene bindings and frame targets, keeping the compiled pack for reuse.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn release_view(&mut self) {
        if self.view.take().is_some() {
            self.draws.clear();
        }
    }

    /// The renderer of `pack`, compiled now if `slot` holds none or another pack's.
    pub(crate) fn shared<'a>(
        slot: &'a mut Option<Self>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &Arc<Pack>,
    ) -> Result<&'a mut Self, String> {
        if !slot.as_ref().is_some_and(|renderer| renderer.is_for(pack)) {
            // The old buffers go before new ones are allocated.
            *slot = None;
            *slot = Some(Self::new(device, queue, Arc::clone(pack))?);
        }
        Ok(slot.as_mut().expect("the slot was just filled"))
    }

    /// Draws one frame in a submission of its own. `target` has [`TARGET_FORMAT`] and `size`, and
    /// `camera` is in perspective. Discard the view after a failed draw.
    pub(crate) fn draw(
        &mut self,
        target: &wgpu::TextureView,
        size: (u32, u32),
        camera: &Camera,
        scene: &Scene,
        frame: &PackFrame,
    ) -> Result<(), String> {
        let (device, queue) = (self.device.clone(), self.queue.clone());
        guarded(&device, || {
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pack frame"),
            });
            self.record(&mut encoder, target, size, camera, scene, frame)?;
            queue.submit(Some(encoder.finish()));
            Ok(())
        })
    }

    fn record(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        (width, height): (u32, u32),
        camera: &Camera,
        scene: &Scene,
        frame: &PackFrame,
    ) -> Result<(), String> {
        let Self {
            device,
            queue,
            kit,
            pipelines,
            draws,
            view,
            ..
        } = self;
        let kit: &Kit = kit;
        let shown = camera.frame_camera(false);
        let context = Context {
            device,
            queue,
            kit,
            scene,
            camera,
            shown: &shown,
            frame,
        };
        let view = View::follow(view, context, [width, height]);
        view.advance(context);
        draws.clear();
        draws.gather(context, view);
        view.write_blocks(context, &draws.blocks);

        let fog = vec3(&view.standard, "fogColor");
        let mut first = kit.pack.setup.len();
        if std::mem::take(&mut view.is_fresh) {
            // New buffers are cleared once whatever the pack says, which must not undo the setup.
            view.targets.clear(encoder, fog);
            first = 0;
        }
        for (index, &step) in kit.steps.iter().enumerate().skip(first) {
            let sides = view.flips.sides(index);
            match step {
                Step::Program(..) => {
                    view.run(context, encoder, kit.runs[index].clone(), sides)?;
                }
                Step::Clear => view.targets.clear(encoder, fog),
                Step::Copy(point) => view.targets.copy_depth(encoder, point),
                Step::ShadowMips => view.shadow_mips(encoder, sides),
                Step::Shadow | Step::ShadowWater | Step::Opaque | Step::Translucent => {
                    view.geometry(context, pipelines, encoder, draws.lists(step), sides)?;
                }
            }
        }
        view.present(context, encoder, target);
        if view.reads_center_depth {
            let depth = view.targets.attachment(Resource::Depth(0), Side::A);
            let depth = depth.expect("depthtex0 is always allocated");
            view.center_depth
                .measure(device, encoder, &kit.depth, depth);
        }
        view.flips.advance();
        draws.clear();
        Ok(())
    }

    /// Draws one picture with settled temporal effects into `target`, without touching the live
    /// view. See [`Self::draw`] for the arguments.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn capture(
        &self,
        target: &wgpu::TextureView,
        size: (u32, u32),
        camera: &Camera,
        scene: &Scene,
        frame: &PackFrame,
    ) -> Result<(), String> {
        let (device, queue) = (&self.device, &self.queue);
        // Animations stand still, or their motion would smear.
        let frame = PackFrame {
            seconds: 0.0,
            frame_seconds: WARM_UP_SECONDS,
            settled: true,
            ..*frame
        };
        guarded(device, || {
            let targets = allocate(device, &self.kit.pack, &self.kit.demand);
            let mut view = View::new(device, queue, &self.kit, targets);
            let live = self.view.as_ref().expect("live view");
            view.seconds = live.seconds;
            view.center_depth.measured = live.center_depth.measured;
            view.center_depth.smooth = live.center_depth.smooth;
            let mut renderer = Self {
                device: device.clone(),
                queue: queue.clone(),
                kit: Shared::clone(&self.kit),
                pipelines: self.pipelines.clone(),
                draws: Draws::new(device),
                view: Some(view),
            };
            for _ in 0..=WARM_UP_FRAMES {
                renderer.draw(target, size, camera, scene, &frame)?;
            }
            Ok(())
        })
    }
}

/// Decides which frames of a still picture are worth drawing.
#[derive(Default)]
struct Settling {
    /// Frames still wanted without another change.
    remaining: u32,
}

impl Settling {
    /// Whether to draw the frame at hand.
    fn wants_frame(&mut self, is_changed: bool) -> bool {
        if is_changed {
            self.remaining = SETTLE_FRAMES;
            return true;
        }
        let wants = self.remaining > 0;
        self.remaining = self.remaining.saturating_sub(1);
        wants
    }
}

/// The pack one scene is drawn with, and how that is going.
#[derive(Default)]
pub(crate) struct ScenePack {
    pack: Option<Arc<Pack>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) resource_pack_fallback: Option<ResourcePackFallback>,
    pub(crate) paused: bool,
    minute: f32,
    /// Why the pack cannot draw. It is not tried again.
    error: Option<String>,
    settling: Settling,
    /// Length of the coming frame, which only counts if it is drawn.
    seconds: f32,
}

impl ScenePack {
    /// Keep the factory's resource source, not the previous scene's shader or history.
    pub(crate) fn fork(&self) -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            resource_pack_fallback: self.resource_pack_fallback,
            ..Self::default()
        }
    }

    pub(crate) fn matches(&self, pack: Option<&Arc<Pack>>) -> bool {
        match (&self.pack, pack) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (old, new) => old.is_none() && new.is_none(),
        }
    }

    /// Returns whether the picture changes. Another pack gets a new chance after an error.
    pub(crate) fn set(&mut self, pack: Option<Arc<Pack>>, minute: f32) -> bool {
        let is_same = self.matches(pack.as_ref());
        if is_same && (pack.is_none() || self.minute == minute) {
            return false;
        }
        if !is_same {
            self.error = None;
        }
        self.pack = pack;
        self.minute = minute;
        true
    }

    pub(crate) fn is_set(&self) -> bool {
        self.pack.is_some()
    }

    pub(crate) fn pass_time(&mut self, seconds: f32) {
        self.seconds = seconds;
    }

    /// The pack that draws `scene`, unless the built-in lighting has to. While the pack loads for
    /// another dimension, the old one stays set but only draws its own.
    pub(crate) fn drawing(
        &self,
        world: World,
        camera: &Camera,
        scene: Option<&Scene>,
    ) -> Option<Arc<Pack>> {
        let pack = self.pack.as_ref()?;
        let is_ready = pack.world == world
            && !self.paused
            && self.error.is_none()
            && !camera.is_orthographic()
            && scene.is_some_and(|scene| scene.has_visible_batch() && scene.pack_ready());
        is_ready.then(|| Arc::clone(pack))
    }

    /// Whether to draw a frame, given whether [`Self::drawing`] found a pack and whether anything
    /// changed since the last one.
    pub(crate) fn wants_frame(&mut self, has_pack: bool, is_changed: bool) -> bool {
        if !has_pack {
            self.settling = Settling::default();
            return is_changed;
        }
        self.settling.wants_frame(is_changed)
    }

    pub(crate) fn is_settling(&self) -> bool {
        self.settling.remaining > 0
    }

    pub(crate) fn frame(&self, scene: u64, bounds: ([f32; 3], [f32; 3])) -> PackFrame {
        let [shortest, longest] = FRAME_SECONDS;
        let seconds = self.seconds.clamp(shortest, longest);
        let is_unchanged = self.settling.remaining < SETTLE_FRAMES;
        PackFrame {
            scene,
            #[cfg(not(target_arch = "wasm32"))]
            resource_pack_fallback: self.resource_pack_fallback,
            minute: self.minute,
            seconds,
            frame_seconds: if is_unchanged {
                seconds.max(SETTLE_SECONDS)
            } else {
                seconds
            },
            bounds,
            settled: false,
        }
    }

    pub(crate) fn fail(&mut self, error: String) {
        self.error = Some(error);
        self.settling = Settling::default();
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::path::Path;

    use litematica_preview_core::{CutGroup, CutSide, MeshBatch, MeshPart, PreviewInfo, Texture};
    use litematica_shaderpack::options::Values;
    use litematica_shaderpack::pack::{Request, load_source};
    use litematica_shaderpack::source::{PackSource, World};
    use litematica_shaderpack::translate::Backend;
    use litematica_viewer::LayerRange;

    use super::*;
    use crate::context::LiveScene;
    use crate::pack::shader_host;
    use crate::test_support::{Unmapped, mesh};

    const VERTEX: &str = "\
#version 120
varying vec2 uv;
void main() {
    gl_Position = ftransform();
    uv = gl_MultiTexCoord0.xy;
}
";

    /// Programs of [`VERTEX`] and a fragment stage without its first lines. `files` replace files
    /// of the same name.
    fn load(programs: &[(&str, &str)], files: &[(&str, &str)]) -> Pack {
        let programs = programs.iter().flat_map(|(name, fragment)| {
            [
                (format!("{name}.vsh"), VERTEX.to_owned()),
                (
                    format!("{name}.fsh"),
                    format!("#version 120\nvarying vec2 uv;\n{fragment}"),
                ),
            ]
        });
        let files = files
            .iter()
            .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()));
        let files = programs
            .chain(files)
            .map(|(path, text)| (path, text.into_bytes()));
        let source = PackSource::from_files("test", files);
        let (values, host) = (Values::new(), shader_host());
        let request = Request {
            path: Path::new(""),
            values: &values,
            host: &host,
            world: World::Overworld,
            backend: Backend::native(),
        };
        let pack = load_source(&source, &request, &|| false).unwrap();
        assert!(pack.errors.is_empty(), "{:?}", pack.errors);
        pack
    }

    /// Copies one sampler to the first output.
    fn copy(sampler: &str) -> String {
        format!(
            "uniform sampler2D {sampler};\n\
             void main() {{ gl_FragData[0] = texture2D({sampler}, uv); }}\n"
        )
    }

    #[test]
    fn a_frame_runs_its_programs_between_the_passes_that_feed_them() {
        let sources = ["texture", "colortex0", "shadowtex1"].map(copy);
        let [atlas, color, shadow] = sources.each_ref().map(String::as_str);
        let pack = load(
            &[
                ("final", color),
                ("composite1", color),
                ("composite", color),
                ("deferred", shadow),
                ("prepare", color),
                ("shadow", atlas),
                ("gbuffers_terrain", atlas),
            ],
            &[],
        );
        assert_eq!(
            plan(&pack),
            [
                Step::Clear,
                Step::Shadow,
                Step::Copy(DepthCopy::ShadowOpaque),
                Step::ShadowWater,
                Step::ShadowMips,
                Step::Program(Family::Prepare, 0),
                Step::Opaque,
                Step::Copy(DepthCopy::BeforeHand),
                Step::Copy(DepthCopy::BeforeTranslucent),
                Step::Program(Family::Deferred, 0),
                Step::Translucent,
                Step::Program(Family::Composite, 0),
                Step::Program(Family::Composite, 1),
                Step::Program(Family::Final, 0),
            ]
        );
        let names: Vec<&str> = pack.composite.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["composite", "composite1"]);
    }

    #[test]
    fn packs_without_shadow_readers_have_no_shadow_pass() {
        let atlas = copy("texture");
        let atlas = atlas.as_str();
        let pack = load(&[("shadow", atlas), ("gbuffers_terrain", atlas)], &[]);
        let steps = plan(&pack);
        assert!(!steps.contains(&Step::Shadow) && steps.contains(&Step::Opaque));
    }

    #[test]
    fn relative_group_counts_round_up_after_the_local_size() {
        let full = WorkGroups::Relative([1.0; 2]);
        let direct = Dispatch::Direct;
        assert_eq!(
            dispatch(full, [16, 16, 1], [1920, 1080]),
            direct([120, 68, 1])
        );
        let half = WorkGroups::Relative([0.5; 2]);
        assert_eq!(dispatch(half, [8, 8, 1], [801, 601]), direct([51, 38, 1]));
        let fixed = WorkGroups::Fixed([4, 5, 6]);
        assert_eq!(dispatch(fixed, [8, 8, 8], [801, 601]), direct([4, 5, 6]));
        let indirect = WorkGroups::Indirect {
            buffer: 3,
            offset: 32,
        };
        assert_eq!(
            dispatch(indirect, [8, 8, 1], [801, 601]),
            Dispatch::Indirect {
                buffer: 3,
                offset: 32
            }
        );
    }

    #[test]
    fn only_buffers_a_scene_program_draws_to_are_copied_for_it() {
        let water = "/* DRAWBUFFERS:04 */\n\
                     uniform sampler2D gaux1;\nuniform sampler2D gaux2;\n\
                     uniform sampler2D depthtex0;\nuniform sampler2D depthtex1;\n\
                     void main() {\n\
                     gl_FragData[0] = texture2D(gaux2, uv) + texture2D(depthtex1, uv);\n\
                     gl_FragData[1] = texture2D(gaux1, uv) + texture2D(depthtex0, uv);\n}\n";
        let programs = [
            ("gbuffers_terrain", copy("gaux1")),
            ("gbuffers_water", water.to_owned()),
        ];
        let programs = programs
            .each_ref()
            .map(|(name, code)| (*name, code.as_str()));
        let copied = |properties: &str, slot: SceneSlot| {
            let pack = load(&programs, &[("shaders.properties", properties)]);
            let program = &pack.scene[&slot];
            let slots = program.modules.layout.textures.iter();
            let sources: Vec<Source> = slots
                .map(|slot| Source::of(&pack, &program.name, slot, false, Buffers::default()))
                .collect();
            feedback(Role::Scene, &program.settings, &sources)
        };
        let (aux, depth) = (Resource::Target(Target::Color(4)), Resource::Depth(0));

        assert!(copied("", SceneSlot::TerrainSolid).is_empty());
        let water = copied("", SceneSlot::Water);
        assert_eq!(water.len(), 2, "{water:?}");
        assert!(water.contains(&aux) && water.contains(&depth), "{water:?}");
        // The pack's own texture takes the place of the buffer.
        let replaced = "texture.gbuffers.gaux1=minecraft:textures/atlas/blocks.png\n";
        assert_eq!(copied(replaced, SceneSlot::Water), [depth]);
    }

    #[test]
    fn gcolor_follows_texture_unit_zero_of_each_stage() {
        let color = copy("gcolor");
        let programs = [
            ("gbuffers_terrain", color.as_str()),
            ("shadow", &color),
            ("deferred", &color),
            ("composite", &copy("shadowtex0")),
            ("final", &color),
        ];
        for (properties, geometry) in [
            ("", Source::Draw),
            (
                "texture.gbuffers.texture=minecraft:textures/atlas/blocks.png\n",
                Source::Atlas,
            ),
        ] {
            let pack = load(&programs, &[("shaders.properties", properties)]);
            let sample = |name: &str, layout: &Layout| {
                Source::of(&pack, name, &layout.textures[0], false, Buffers::default())
            };
            for slot in [SceneSlot::TerrainSolid, SceneSlot::ShadowSolid] {
                let program = &pack.scene[&slot];
                assert_eq!(sample(&program.name, &program.modules.layout), geometry);
            }
            for program in [&pack.deferred[0], pack.last.as_ref().unwrap()] {
                assert_eq!(
                    sample(&program.name, &program.draw.as_ref().unwrap().layout),
                    Source::Buffer(Resource::Target(Target::Color(0)))
                );
            }
        }
    }

    #[test]
    fn a_stage_texture_feeds_the_writer_then_yields_to_its_output() {
        let writer = format!("/* DRAWBUFFERS:7 */\n{}", copy("gaux4"));
        let pack = load(
            &[
                ("gbuffers_terrain", &copy("texture")),
                ("deferred", &writer),
                ("composite", &writer),
                ("composite1", &copy("colortex7")),
                ("final", &copy("gaux4")),
            ],
            &[(
                "shaders.properties",
                "texture.composite.colortex7=minecraft:textures/atlas/blocks.png\n",
            )],
        );
        let (places, _) = places(&pack, &plan(&pack));
        let sources: Vec<_> = places
            .iter()
            .filter(|place| !matches!(place, Place::Scene(_)))
            .map(|place| {
                let (name, layout) = place.layout(&pack);
                Source::of(&pack, name, &layout.textures[0], false, place.written())
            })
            .collect();
        let buffer = Source::Buffer(Resource::Target(Target::Color(7)));
        assert_eq!(sources, [buffer, Source::Atlas, buffer, buffer]);
    }

    #[test]
    fn a_compute_image_write_replaces_only_its_own_stage_texture() {
        let pack = load(
            &[
                ("gbuffers_terrain", &copy("texture")),
                ("composite", &copy("colortex7")),
                ("final", &copy("colortex6")),
            ],
            &[
                (
                    "shaders.properties",
                    "texture.composite.gaux4=minecraft:textures/atlas/blocks.png\n\
                    texture.composite.gaux3=minecraft:textures/atlas/blocks.png\n",
                ),
                (
                    "composite.csh",
                    "#version 430\n\
                    layout(local_size_x = 1) in;\n\
                    writeonly uniform image2D colorimg7;\n\
                    void main() { imageStore(colorimg7, ivec2(0), vec4(1.0)); }\n",
                ),
            ],
        );
        let (places, _) = places(&pack, &plan(&pack));
        let sources: Vec<_> = places
            .iter()
            .filter(|place| matches!(place, Place::Screen(..)))
            .map(|place| {
                let (name, layout) = place.layout(&pack);
                Source::of(&pack, name, &layout.textures[0], false, place.written())
            })
            .collect();
        assert_eq!(
            sources,
            [
                Source::Buffer(Resource::Target(Target::Color(7))),
                Source::Atlas
            ]
        );
    }

    #[test]
    fn pipelines_are_shared_exactly_when_their_state_is_equal() {
        let mut formats = [None; MAX_OUTPUTS];
        formats[0] = Some(wgpu::TextureFormat::Rgba8Unorm);
        let culled = BackFaces::default();
        let key =
            |unit, slot, alpha_mode| PipelineKey::new(unit, formats, slot, alpha_mode, culled);
        let solid = key(0, SceneSlot::TerrainSolid, AlphaMode::Opaque);

        let cutout = key(0, SceneSlot::TerrainCutout, AlphaMode::Opaque);
        assert_eq!(solid, cutout);
        for other in [
            key(1, SceneSlot::TerrainSolid, AlphaMode::Opaque),
            key(0, SceneSlot::Water, AlphaMode::Blended),
            key(0, SceneSlot::Block, AlphaMode::Opaque),
            key(0, SceneSlot::SkyBasic, AlphaMode::Opaque),
        ] {
            assert_ne!(solid, other);
        }
        let both_sides = BackFaces {
            solid: true,
            ..culled
        };
        let slot = SceneSlot::TerrainSolid;
        let open = PipelineKey::new(0, formats, slot, AlphaMode::Opaque, both_sides);
        assert_ne!(solid, open);
        formats[0] = Some(wgpu::TextureFormat::Rgba16Float);
        let precise = PipelineKey::new(0, formats, slot, AlphaMode::Opaque, culled);
        assert_ne!(solid, precise);
    }

    #[test]
    fn a_still_picture_settles_and_a_camera_move_wakes_it() {
        let mut pack = ScenePack::default();
        let mut camera = Camera::new();
        camera.set_model_bounds([0.0; 3], [4.0; 3]);
        let mut last = None;
        let mut wants_frame = |pack: &mut ScenePack, camera: &Camera| {
            let shown = camera.frame_camera(false);
            let is_changed = last.replace(shown) != Some(shown);
            pack.wants_frame(true, is_changed)
        };
        assert!(wants_frame(&mut pack, &camera));
        for frame in 0..60 {
            assert!(pack.is_settling(), "settled after {frame} frames");
            assert!(wants_frame(&mut pack, &camera));
        }
        assert!(!pack.is_settling());
        assert!(!wants_frame(&mut pack, &camera));

        camera.orbit(10.0, 0.0);
        assert!(wants_frame(&mut pack, &camera));
        assert!(pack.is_settling());
        assert!(
            !pack.wants_frame(false, false),
            "the built-in lighting holds"
        );
        assert!(!pack.is_settling());
    }

    #[test]
    fn viewports_scale_from_the_bottom_left() {
        let size = wgpu::Extent3d {
            width: 200,
            height: 100,
            depth_or_array_layers: 1,
        };
        let viewport = Viewport {
            scale: 0.25,
            offset: [0.5, 0.1],
        };
        assert_eq!(viewport_rect(size, viewport), [100.0, 10.0, 50.0, 25.0]);
    }

    const SIDE: u32 = 64;

    /// A cube at (1, 1, 0) in the upper right of an area of 2x2 blocks that faces south.
    fn block(id: i32) -> MeshBatch {
        const SIDES: [[[i8; 3]; 3]; 6] = [
            [[0, 0, 1], [1, 0, 0], [0, 1, 0]],
            [[0, 0, -1], [-1, 0, 0], [0, 1, 0]],
            [[1, 0, 0], [0, 0, -1], [0, 1, 0]],
            [[-1, 0, 0], [0, 0, 1], [0, 1, 0]],
            [[0, 1, 0], [1, 0, 0], [0, 0, -1]],
            [[0, -1, 0], [1, 0, 0], [0, 0, 1]],
        ];
        let mut geometry = Vec::new();
        let mut indices = Vec::new();
        for (side, [normal, right, up]) in (0u16..).zip(SIDES) {
            for (across, along) in [(-1, -1), (1, -1), (1, 1), (-1, 1)] {
                for axis in 0..3 {
                    let edge = normal[axis] + across * right[axis] + along * up[axis];
                    let position = if edge > 0 { u16::MAX } else { 0 };
                    geometry.extend_from_slice(&position.to_le_bytes());
                }
                geometry.extend_from_slice(&[0; 2]);
                geometry.extend_from_slice(&[0; 8]);
                let snorm = |[x, y, z]: [i8; 3], w: i8| {
                    [x * 127, y * 127, z * 127, w].map(i8::cast_unsigned)
                };
                geometry.extend_from_slice(&snorm(normal, 0));
                geometry.extend_from_slice(&[255; 4]);
                geometry.extend_from_slice(&[0, 255, 255, 0]);
                geometry.extend_from_slice(&snorm(right, 127));
                geometry.extend_from_slice(&[0; 8]);
                geometry.extend_from_slice(&id.to_le_bytes());
            }
            indices.extend([0, 1, 2, 0, 2, 3].map(|corner| side * 4 + corner));
        }
        let index_offset = geometry.len();
        geometry.extend(indices.iter().flat_map(|index: &u16| index.to_le_bytes()));
        let (min, max) = ([0.5, 0.5, -0.5], [1.5, 1.5, 0.5]);
        MeshBatch {
            geometry,
            vertex_stride: SHADER_VERTEX_STRIDE as u32,
            vertex_count: 24,
            index_count: 36,
            parts: vec![MeshPart {
                vertex_offset: 0,
                index_offset,
                vertex_count: 24,
                index_count: 36,
                index_size: 2,
                alpha_mode: 0,
                texture_index: 0,
                cut_side: CutSide::None,
                cut_group: CutGroup::None,
                min,
                max,
                liquid: None,
                cap: false,
                class: PartClass::Terrain,
            }],
            textures: vec![Texture {
                index: 0,
                width: 1,
                height: 1,
                pixels: vec![255; 4],
                repeat: false,
            }],
            origin: min,
            extent: [1.0; 3],
            source_min: min,
            source_max: max,
            chunk_coord: None,
            caps: Vec::new(),
            shaded_caps: None,
            info: PreviewInfo {
                min,
                max,
                ..PreviewInfo::default()
            },
        }
    }

    /// A scene of one [`block`] and a camera in front of it.
    fn stage_block(gpu: &rune::Gpu, batch: &MeshBatch) -> (LiveScene, Camera) {
        let (min, max) = ([-0.5; 3], [1.5, 1.5, 0.5]);
        let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
        scene.prepare(min, max);
        let window = scene.upload_window(1);
        let permit = window
            .acquire(batch.geometry.len() + 4, &|| Ok(()))
            .unwrap();
        scene.attach(batch, permit).unwrap();
        let mut camera = Camera::new();
        camera.resize(SIDE as f32, SIDE as f32);
        camera.set_model_bounds(min, max);
        camera.set_orientation(0.0, 0.0);
        (scene, camera)
    }

    /// Draws a frame of the live view. Returns whether it changed.
    fn draw_live(gpu: &rune::Gpu, scene: &mut LiveScene, camera: &Camera) -> bool {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let (_, is_drawn) = scene.encode(&mut encoder, (SIDE, SIDE), camera).unwrap();
        gpu.queue.submit(Some(encoder.finish()));
        assert_eq!(scene.pack_error(), None);
        is_drawn
    }

    fn export(scene: &mut LiveScene, camera: &Camera) -> Vec<u8> {
        let job = scene.capture((SIDE, SIDE), camera).unwrap();
        job.finish().unwrap().into_rgba()
    }

    #[test]
    fn a_capture_does_not_overshoot_linear_exposure() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let pack = load(
            &[
                ("gbuffers_terrain", &copy("texture")),
                (
                    "final",
                    "uniform float frameTime;\n\
                    void main() {\n\
                        float exposure = mix(0.0, 1.0, 2.0 * frameTime);\n\
                        gl_FragColor = vec4(exposure, 0.0, 0.0, 1.0);\n\
                    }\n",
                ),
            ],
            &[],
        );
        let (mut scene, camera) = stage_block(&gpu, &block(0));
        scene.set_shader_pack(Some(Arc::new(pack)), World::Overworld, 720.0);
        let image = export(&mut scene, &camera);
        assert!(
            image
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[0] > 0 && pixel[0] < 255)
        );
    }

    #[test]
    fn a_pack_draws_a_block_where_it_stands_and_then_holds_the_picture() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        // Red is the block's ID and green says that the face in view is the front one. Blue would
        // be an entity's ID. What the stages share is read in another order than it is written,
        // and a texture in a loop whose length varies: Direct3D checks both.
        let pack = load(
            &[
                (
                    "gbuffers_terrain",
                    "varying vec3 color;\nvoid main() {\n\
                     bool is_seen = gl_FrontFacing && gl_FragCoord.x > 0.0 && uv.x == 0.0;\n\
                     gl_FragData[0] = is_seen ? vec4(color, 1.0) : vec4(1.0);\n}\n",
                ),
                (
                    "final",
                    "uniform sampler2D colortex0;\nvoid main() {\n\
                     vec3 color = vec3(0.0);\n\
                     for (float at = 0.0; at < gl_FragCoord.x; at += 1.0) {\n\
                     color = max(color, texture2D(colortex0, uv).rgb);\n}\n\
                     gl_FragColor = vec4(color * vec3(0.5, 1.0, 1.0), 1.0);\n}\n",
                ),
            ],
            &[
                (
                    "gbuffers_terrain.vsh",
                    "#version 120\nattribute vec4 mc_Entity;\nuniform int entityId;\nvarying vec2 uv;\n\
                     varying vec3 color;\nvoid main() {\n    gl_Position = ftransform();\n    \
                     uv = vec2(0.0);\n    \
                     color = vec3(mc_Entity.x / 255.0, gl_Normal.z, float(entityId));\n}\n",
                ),
                ("block.properties", "block.200=stone\n"),
            ],
        );
        let id = pack.blocks.block("minecraft:stone", &[]).unwrap();
        let batch = block(id);

        let (mut scene, mut camera) = stage_block(&gpu, &batch);
        let pack = Arc::new(pack);
        scene.set_shader_pack(Some(Arc::clone(&pack)), World::Overworld, 720.0);

        let image = export(&mut scene, &camera);
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let at = ((y * SIDE + x) * 4) as usize;
            image[at..at + 4].try_into().unwrap()
        };
        let [x, y] = camera.project([1.0, 1.0, 0.5]);
        let column = ((x + 1.0) * 0.5 * SIDE as f32) as u32;
        let row = ((1.0 - y) * 0.5 * SIDE as f32) as u32;
        assert!(column > SIDE / 2 && row < SIDE / 2, "{column} {row}");
        let [red, green, blue, alpha] = pixel(column, row);
        assert!(red.abs_diff(100) <= 2, "{red} is not the tinted block ID");
        assert!(
            green > 250 && blue < 5 && alpha == 255,
            "{green} {blue} {alpha}"
        );
        // Elsewhere is the blue fog that colortex0 is cleared to.
        let (left, below) = (SIDE - 1 - column, SIDE - 1 - row);
        for (x, y) in [(left, row), (column, below), (left, below)] {
            assert!(pixel(x, y)[2] > 128, "{x} {y}: {:?}", pixel(x, y));
        }

        let mut draw = |camera: &Camera| {
            let is_drawn = draw_live(&gpu, &mut scene, camera);
            (is_drawn, scene.pack_settling())
        };
        for _ in 0..60 {
            assert_eq!(draw(&camera), (true, true));
        }
        assert_eq!(draw(&camera), (true, false));
        assert_eq!(draw(&camera), (false, false));
        camera.orbit(10.0, 0.0);
        assert_eq!(draw(&camera), (true, true));

        // Neither a pause nor a tab in another dimension should discard the compiled pack.
        let holders = Arc::strong_count(&pack);
        let lit = export(&mut scene, &camera);
        scene.set_shader_paused(true);
        assert!(draw_live(&gpu, &mut scene, &camera));
        assert!(!scene.pack_settling());
        let paused = export(&mut scene, &camera);
        assert_eq!(Arc::strong_count(&pack), holders);
        scene.set_shader_paused(false);
        assert!(draw_live(&gpu, &mut scene, &camera));
        assert!(scene.pack_settling());
        assert_eq!(export(&mut scene, &camera), lit);

        scene.set_shader_pack(Some(Arc::clone(&pack)), World::Nether, 720.0);
        draw_live(&gpu, &mut scene, &camera);
        assert!(!scene.pack_settling());
        let elsewhere = export(&mut scene, &camera);
        assert_ne!(paused, elsewhere);
        assert_eq!(Arc::strong_count(&pack), holders);
        scene.set_shader_pack(Some(Arc::clone(&pack)), World::Overworld, 720.0);
        assert_eq!(export(&mut scene, &camera), lit);
        scene.set_shader_pack(None, World::Nether, 720.0);
        assert_eq!(export(&mut scene, &camera), elsewhere);
        assert_ne!(lit, elsewhere);
    }

    #[test]
    fn an_export_blends_in_the_order_its_camera_sees() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        // The far side of the glass shows through the near one, each in the colour of its normal.
        let pack = load(
            &[
                (
                    "gbuffers_terrain",
                    "varying vec3 color;\nvoid main() { gl_FragData[0] = vec4(color, 0.5); }\n",
                ),
                ("final", &copy("colortex0")),
            ],
            &[
                (
                    "gbuffers_terrain.vsh",
                    "#version 120\nvarying vec2 uv;\nvarying vec3 color;\nvoid main() {\n    \
                     gl_Position = ftransform();\n    uv = vec2(0.0);\n    \
                     color = gl_Normal * 0.5 + 0.5;\n}\n",
                ),
                ("shaders.properties", "backFace.translucent=true\n"),
            ],
        );
        let mut batch = block(0);
        batch.parts[0].alpha_mode = 2;
        let (mut scene, mut camera) = stage_block(&gpu, &batch);
        scene.set_shader_pack(Some(Arc::new(pack)), World::Overworld, 720.0);
        draw_live(&gpu, &mut scene, &camera);

        camera.set_orientation(std::f32::consts::PI, 0.0);
        let first = export(&mut scene, &camera);
        draw_live(&gpu, &mut scene, &camera);
        assert_eq!(first, export(&mut scene, &camera));
    }

    /// These are the translator's own versions, and only a run shows that they are right.
    #[cfg(target_os = "macos")]
    #[test]
    fn bit_and_packing_functions_return_what_glsl_defines() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let checks = [
            "bitfieldExtract(0x12345678u + o, 8, 12) == 0x456u",
            "bitfieldExtract(0xffffffffu - o, 5, 0) == 0u",
            "bitfieldExtract(0xffffffffu - o, 32, 0) == 0u",
            "bitfieldExtract(0x92345678u + o, 0, 32) == 0x92345678u",
            "bitfieldExtract(0x92345678u + o, 31, 1) == 1u",
            "bitfieldExtract(int(0x00000f00u + o), 8, 4) == -1",
            "bitfieldExtract(int(0x80000000u + o), 0, 32) == int(0x80000000u)",
            "bitfieldExtract(int(0x00000700u + o), 8, 4) == 7",
            "bitfieldExtract(uvec3(0xabcu, 0x1230u, 0u) + o, 4, 8) == uvec3(0xabu, 0x23u, 0u)",
            "bitfieldInsert(0xffffffffu - o, 0u, 8, 8) == 0xffff00ffu",
            "bitfieldInsert(0x12345678u + o, 0xffffffffu, 7, 0) == 0x12345678u",
            "bitfieldInsert(0x12345678u + o, 0xffffffffu, 32, 0) == 0x12345678u",
            "bitfieldInsert(0x12345678u + o, 0x9abcdef0u, 0, 32) == 0x9abcdef0u",
            "bitfieldInsert(ivec2(o), ivec2(-1, 5), 30, 2) == ivec2(0xc0000000u, 0x40000000u)",
            "bitCount(uvec4(0u, 1u, 0xffffffffu, 0xf0f01234u) + o) == ivec4(0, 1, 32, 13)",
            "bitCount(int(o) - 1) == 32",
            "bitfieldReverse(0x12345678u + o) == 0x1e6a2c48u",
            "bitfieldReverse(int(1u + o)) == int(0x80000000u)",
            "findLSB(uvec4(0u, 1u, 0x80000000u, 0x50u) + o) == ivec4(-1, 0, 31, 4)",
            "findMSB(uvec4(0u, 1u, 0x80000000u, 0x50u) + o) == ivec4(-1, 0, 31, 6)",
            "findMSB(ivec4(0, -1, -2, 0x50) + int(o)) == ivec4(-1, -1, 0, 6)",
            "findMSB(int(0x80000000u + o)) == 30",
            // Just below and above the middle between two steps, then beyond the range.
            "packUnorm4x8(vec4(100.49, 100.51, 0.0, 255.0) / 255.0 + z) == 0xff006564u",
            "packUnorm4x8(vec4(-1.0, 2.0, 0.49 / 255.0, 0.51 / 255.0) + z) == 0x0100ff00u",
            "packSnorm4x8(vec4(-100.49, -100.51, 1.0, -127.0) / 127.0 + z) == 0x81019b9cu",
            "packSnorm4x8(vec4(-2.0, 2.0, 0.0, 1.0) + z) == 0x7f007f81u",
            "packUnorm2x16(vec2(1000.45, 1000.55) / 65535.0 + z) == 0x03e903e8u",
            "packUnorm2x16(vec2(-1.0, 2.0) + z) == 0xffff0000u",
            "packSnorm2x16(vec2(-1000.45, -1000.55) / 32767.0 + z) == 0xfc17fc18u",
            "packSnorm2x16(vec2(-2.0, 2.0) + z) == 0x7fff8001u",
            "near(unpackUnorm4x8(0xff008001u + o), vec4(1.0, 128.0, 0.0, 255.0) / 255.0)",
            "near(unpackSnorm4x8(0x7f8081ffu + o), vec4(-1.0 / 127.0, -1.0, -1.0, 1.0))",
            "near(unpackUnorm2x16(0xffff8000u + o).xyxy, vec2(32768.0 / 65535.0, 1.0).xyxy)",
            "near(unpackSnorm2x16(0x80007fffu + o).xyxy, vec2(1.0, -1.0).xyxy)",
            "packHalf2x16(vec2(1.0, -2.0) + z) == 0xc0003c00u",
            "packHalf2x16(vec2(65504.0, 1.0 / 3.0) + z) == 0x35557bffu",
            // Halfway goes to the even neighbour.
            "packHalf2x16(vec2(2049.0, 2051.0) + z) == 0x68026800u",
            "packHalf2x16(vec2(1.0, 3.0) * exp2(-25.0) + z) == 0x00020000u",
            "packHalf2x16(vec2(exp2(-24.0), exp2(-14.0)) + z) == 0x04000001u",
            "packHalf2x16(vec2(65519.0, 65521.0) + z) == 0x7c007bffu",
            "unpackHalf2x16(0xc0003c00u + o) == vec2(1.0, -2.0)",
            "unpackHalf2x16(0x04000001u + o) == vec2(exp2(-24.0), exp2(-14.0))",
            "faceforward(vec3(1.0, 2.0, 3.0), vec3(0.0, 0.0, 1.0), vec3(z, z, -1.0)).y == 2.0",
            "faceforward(vec3(1.0, 2.0, 3.0), vec3(0.0, 0.0, 1.0), vec3(z, z, 1.0)).y == -2.0",
            "faceforward(2.0, 1.0, z + 1.0) == -2.0",
            "length(z - 2.0) == 2.0 && length(vec2(3.0, 4.0) + z) == 5.0",
            "distance(z + 1.0, 3.5) == 2.5 && distance(vec3(z), vec3(0.0, 3.0, 4.0)) == 5.0",
        ];
        let mut code = String::from(
            "#version 450\nin vec2 uv;\nuniform int entityId;\n\
             bool near(vec4 a, vec4 b) { return all(lessThan(abs(a - b), vec4(1e-6))); }\n\
             void main() {\n\
             // Zeros that no compiler knows.\n\
             uint o = uint(entityId);\nfloat z = float(entityId);\n\
             int pixel = int(gl_FragCoord.y) * 64 + int(gl_FragCoord.x);\nbool passes = true;\n",
        );
        for (index, check) in checks.iter().enumerate() {
            use std::fmt::Write;
            let _ = writeln!(code, "if (pixel == {index}) passes = {check};");
        }
        // The other pixels take every 16-bit float that is a number there and back.
        let first = checks.len();
        code.push_str(&format!(
            "if (pixel >= {first}) for (int i = 0; i < 17; i++) {{\n\
             uint bits = uint((pixel - {first}) * 17 + i) & 0xffffu;\n\
             if ((bits & 0x7fffu) < 0x7c00u)\n\
             passes = passes && packHalf2x16(unpackHalf2x16(bits | (bits << 16)))\n\
             == (bits | (bits << 16));\n}}\n\
             gl_FragData[0] = vec4(passes ? 0.0 : 1.0, passes ? 1.0 : 0.0, 0.0, 1.0);\n}}\n"
        ));
        assert!((SIDE * SIDE) as usize - first >= 0x10000_usize.div_ceil(17));

        let pack = load(
            &[(
                "gbuffers_terrain",
                "void main() { gl_FragData[0] = vec4(1.0); }\n",
            )],
            &[("final.vsh", VERTEX), ("final.fsh", &code)],
        );
        let (mut scene, camera) = stage_block(&gpu, &block(0));
        scene.set_shader_pack(Some(Arc::new(pack)), World::Overworld, 720.0);
        let image = export(&mut scene, &camera);
        assert_eq!(scene.pack_error(), None);
        let failed: Vec<_> = image
            .chunks(4)
            .enumerate()
            .filter(|(_, color)| color[1] < 250)
            .map(|(pixel, _)| {
                // GLSL counts rows from the bottom.
                let (row, column) = (
                    SIDE as usize - 1 - pixel / SIDE as usize,
                    pixel % SIDE as usize,
                );
                let index = row * SIDE as usize + column;
                checks
                    .get(index)
                    .map_or_else(|| format!("floats at {index}"), |it| (*it).into())
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// Layers of 3x3 bricks around a glass core, in the layout of shader packs.
    fn layers(range: std::ops::RangeInclusive<i32>) -> MeshBatch {
        let cells = range.flat_map(|y| (0..9).map(move |cell| [cell % 3, y, cell / 3]));
        let (core, walls) = cells.partition(|&[x, _, z]| x == 1 && z == 1);
        mesh(
            &[("bricks", walls), ("red_stained_glass", core)],
            Some(&Unmapped),
        )
    }

    #[test]
    fn a_cut_looks_like_a_build_without_the_hidden_layers() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let textured = "uniform sampler2D texture;\nvarying vec3 color;\nvoid main() {\n\
                        gl_FragData[0] = texture2D(texture, uv) * vec4(color, 1.0);\n}\n";
        let pack = Arc::new(load(
            &[
                ("gbuffers_terrain", textured),
                ("final", &copy("colortex0")),
            ],
            &[(
                "gbuffers_terrain.vsh",
                "#version 120\nvarying vec2 uv;\nvarying vec3 color;\nvoid main() {\n    \
                 gl_Position = ftransform();\n    uv = gl_MultiTexCoord0.xy;\n    \
                 color = gl_Normal * 0.25 + 0.5;\n}\n",
            )],
        ));
        let image = |batch: &MeshBatch, section, pitch, with_pack: bool| {
            let (min, max) = ([-0.5; 3], [2.5, 3.5, 2.5]);
            let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
            scene.prepare(min, max);
            let pixels: usize = batch.textures.iter().map(|t| t.pixels.len()).sum();
            let window = scene.upload_window(1);
            let permit = window.acquire(batch.geometry.len() + pixels, &|| Ok(()));
            scene.attach(batch, permit.unwrap()).unwrap();
            let pack = with_pack.then(|| Arc::clone(&pack));
            scene.set_shader_pack(pack, World::Overworld, 720.0);
            let mut camera = Camera::new();
            camera.resize(SIDE as f32, SIDE as f32);
            camera.set_model_bounds(min, max);
            camera.set_orientation(0.6, pitch);
            camera.set_section(section);
            export(&mut scene, &camera)
        };
        let whole = layers(0..=3);
        for (low, high, pitch) in [(0, 1, 0.9), (2, 3, -0.9)] {
            let kept = layers(low..=high);
            for with_pack in [true, false] {
                let cut = image(&whole, Some(LayerRange::new(low, high)), pitch, with_pack);
                let expected = image(&kept, None, pitch, with_pack);
                let differing = cut
                    .iter()
                    .zip(&expected)
                    .filter(|(a, b)| a.abs_diff(**b) > 2)
                    .count();
                // Tile edges bleed a little differently in batches of another size.
                assert!(
                    differing < cut.len() / 40,
                    "{differing} values differ in layers {low} to {high}, pack: {with_pack}"
                );
            }
        }
    }
}
