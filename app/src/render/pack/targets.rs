//! The textures a running pack draws to and samples.
//!
//! A colour buffer has two textures that take turns as the "main" and "alt" of OptiFine's
//! shaders.txt. [`FlipState`] plans those turns, [`Demand`] collects what the programs touch, and
//! [`Targets`] owns the textures. All three must see the same programs.

use std::collections::{BTreeMap, BTreeSet};

use litematica_shaderpack::pack::Pack;
use litematica_shaderpack::properties::{BufferObject, CustomImage};
#[cfg(target_arch = "wasm32")]
use litematica_shaderpack::textures::TextureOrigin;
use litematica_shaderpack::types::{
    Blend, Dimension, Extent, Format, ProgramSettings, Sampling, ShadowSettings, Target,
    TargetSettings,
};
#[cfg(target_arch = "wasm32")]
use litematica_shaderpack::types::{ComputeModule, DrawModules, Layout, WorkGroups};
use rune::wgpu;

#[cfg(target_arch = "wasm32")]
use super::{bindings, renderer};
use crate::render::shader;
use crate::render::upload::OwnedView;

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

pub(super) fn storage_bytes(pack: &Pack, index: u8, view: [u32; 2]) -> u64 {
    const UNDEFINED_BUFFER_BYTES: u64 = 1 << 16;
    let bytes = match pack.buffers.get(&index).map(|buffer| &buffer.object) {
        None => UNDEFINED_BUFFER_BYTES,
        Some(BufferObject::Fixed { bytes } | BufferObject::File { bytes, .. }) => *bytes,
        Some(BufferObject::Relative { stride, scale }) => {
            let [width, height] = [0, 1].map(|axis| (view[axis] as f32 * scale[axis]) as u64);
            stride.saturating_mul(width).saturating_mul(height)
        }
    };
    bytes
        .max(16)
        .checked_next_multiple_of(4)
        .unwrap_or(u64::MAX)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Usage {
    Render,
    /// Rendered to with blending.
    Blend,
    /// Bound as a storage image, and possibly rendered to as well.
    Storage,
    Sample,
}

/// The GPU format standing in for a pack's format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Chosen {
    pub format: wgpu::TextureFormat,
    /// The pack's format has no alpha but this one does. OpenGL reads the missing alpha as 1, so
    /// clears store 1 and draws must use [`Self::write_mask`] to keep it.
    pub forces_opaque_alpha: bool,
}

impl Chosen {
    pub(crate) fn write_mask(self) -> wgpu::ColorWrites {
        if self.forces_opaque_alpha {
            wgpu::ColorWrites::COLOR
        } else {
            wgpu::ColorWrites::ALL
        }
    }
}

/// The closest format that is valid for `usage` on a device with `features`.
///
/// Storage formats can be read, written and rendered to. The choice is the same for every access,
/// because programs with different accesses bind one texture. Only the one-channel choices allow
/// reading and writing in one program: WebGPU has no wider read-write storage format.
pub(crate) fn gpu_format(format: Format, features: wgpu::Features, usage: Usage) -> Chosen {
    use Format as F;
    use wgpu::TextureFormat as T;

    let norm16 = features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
    let small_float = features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE);
    let stored = if usage == Usage::Storage {
        format.storage()
    } else {
        format
    };
    let sample = usage == Usage::Sample;
    // Packs split these into bit fields, which only 32-bit floats hold. Those cannot blend.
    let exact = usage == Usage::Render;
    // WebGPU tier 1 cannot filter normalized 16-bit textures. Keep them only for packed
    // render targets when switching to 32-bit floats would not enable filtering either.
    #[cfg(target_arch = "wasm32")]
    let norm16 = norm16 && exact && !features.contains(wgpu::Features::FLOAT32_FILTERABLE);
    let chosen = match stored {
        F::R8 => T::R8Unorm,
        F::Rg8 => T::Rg8Unorm,
        F::Rgb8 | F::Rgba8 | F::R3G3B2 | F::Rgb5A1 => T::Rgba8Unorm,
        F::R8i => T::R8Sint,
        F::Rg8i => T::Rg8Sint,
        F::Rgb8i | F::Rgba8i => T::Rgba8Sint,
        F::R8ui => T::R8Uint,
        F::Rg8ui => T::Rg8Uint,
        F::Rgb8ui | F::Rgba8ui => T::Rgba8Uint,

        F::R16i => T::R16Sint,
        F::Rg16i => T::Rg16Sint,
        F::Rgb16i | F::Rgba16i => T::Rgba16Sint,
        F::R16ui => T::R16Uint,
        F::Rg16ui => T::Rg16Uint,
        F::Rgb16ui | F::Rgba16ui => T::Rgba16Uint,

        F::R32f => T::R32Float,
        F::Rg32f => T::Rg32Float,
        F::Rgb32f | F::Rgba32f => T::Rgba32Float,
        F::R32i => T::R32Sint,
        F::Rg32i => T::Rg32Sint,
        F::Rgb32i | F::Rgba32i => T::Rgba32Sint,
        F::R32ui => T::R32Uint,
        F::Rg32ui => T::Rg32Uint,
        F::Rgb32ui | F::Rgba32ui => T::Rgba32Uint,

        F::R8Snorm if sample => T::R8Snorm,
        F::Rg8Snorm if sample => T::Rg8Snorm,
        F::Rgb8Snorm | F::Rgba8Snorm if sample => T::Rgba8Snorm,
        F::R16 if norm16 => T::R16Unorm,
        F::Rg16 if norm16 => T::Rg16Unorm,
        F::Rgb16 | F::Rgba16 if norm16 => T::Rgba16Unorm,
        F::R16Snorm if norm16 => T::R16Snorm,
        F::Rg16Snorm if norm16 => T::Rg16Snorm,
        F::Rgb16Snorm | F::Rgba16Snorm if norm16 => T::Rgba16Snorm,
        F::Rgb10A2 => T::Rgb10a2Unorm,
        F::R11fG11fB10f if sample || small_float => T::Rg11b10Ufloat,
        F::Rgb9E5 if sample => T::Rgb9e5Ufloat,

        F::R16 | F::R16Snorm if exact => T::R32Float,
        F::Rg16 | F::Rg16Snorm if exact => T::Rg32Float,
        F::Rgb16 | F::Rgba16 | F::Rgb16Snorm | F::Rgba16Snorm if exact => T::Rgba32Float,

        F::R8Snorm | F::R16 | F::R16Snorm | F::R16f => T::R16Float,
        F::Rg8Snorm | F::Rg16 | F::Rg16Snorm | F::Rg16f => T::Rg16Float,
        F::Rgb8Snorm
        | F::Rgba8Snorm
        | F::Rgb16
        | F::Rgba16
        | F::Rgb16Snorm
        | F::Rgba16Snorm
        | F::Rgb16f
        | F::Rgba16f
        | F::R11fG11fB10f
        | F::Rgb9E5 => T::Rgba16Float,
    };
    let has_alpha = matches!(
        format,
        F::Rgba8
            | F::Rgba8Snorm
            | F::Rgba8i
            | F::Rgba8ui
            | F::Rgba16
            | F::Rgba16Snorm
            | F::Rgba16f
            | F::Rgba16i
            | F::Rgba16ui
            | F::Rgba32f
            | F::Rgba32i
            | F::Rgba32ui
            | F::Rgb5A1
            | F::Rgb10A2
    );
    Chosen {
        format: chosen,
        forces_opaque_alpha: !has_alpha && chosen.components() == 4,
    }
}

/// What a sampler name in the texture tables of shaders.txt stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resource {
    Target(Target),
    /// `depthtexN`.
    Depth(u8),
    /// `shadowtexN`.
    ShadowDepth(u8),
    /// The texture of the geometry being drawn. This and the variants below belong to the scene,
    /// so [`Targets`] holds none of them.
    Atlas,
    Lightmap,
    Normals,
    Specular,
    Noise,
}

/// Resolves a sampler name, legacy aliases and Iris's `HW` shadow samplers included.
///
/// `water_shadow` says whether any program of the pack samples `watershadow`, which moves `shadow`
/// from `shadowtex0` to `shadowtex1`.
pub(crate) fn resolve(name: &str, water_shadow: bool) -> Option<Resource> {
    Some(match name {
        "gtexture" | "texture" | "tex" => Resource::Atlas,
        "lightmap" => Resource::Lightmap,
        "normals" => Resource::Normals,
        "specular" => Resource::Specular,
        "noisetex" => Resource::Noise,
        "depthtex0" | "gdepthtex" => Resource::Depth(0),
        "depthtex1" => Resource::Depth(1),
        "depthtex2" => Resource::Depth(2),
        "shadowtex0" | "shadowtex0HW" | "watershadow" => Resource::ShadowDepth(0),
        "shadowtex1" | "shadowtex1HW" => Resource::ShadowDepth(1),
        "shadow" => Resource::ShadowDepth(u8::from(water_shadow)),
        _ => Resource::Target(Target::from_name(name)?),
    })
}

/// The buffer behind a `colorimgN` or `shadowcolorimgN` storage image.
pub(crate) fn image_target(name: &str) -> Option<Target> {
    let target = match name.strip_prefix("colorimg") {
        Some(index) => Target::Color(index.parse().ok()?),
        None => Target::Shadow(name.strip_prefix("shadowcolorimg")?.parse().ok()?),
    };
    (Buffers::bit(target) != 0).then_some(target)
}

/// A set of colour buffers. Indices that no buffer name can spell are never members.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Buffers(u64);

impl Buffers {
    fn bit(target: Target) -> u64 {
        match target {
            Target::Color(index @ 0..32) => 1 << index,
            Target::Shadow(index @ 0..8) => 1 << (32 + index),
            Target::Color(_) | Target::Shadow(_) => 0,
        }
    }

    pub(super) fn contains(self, target: Target) -> bool {
        self.0 & Self::bit(target) != 0
    }

    pub(super) fn set(&mut self, target: Target, member: bool) {
        if member {
            self.0 |= Self::bit(target);
        } else {
            self.0 &= !Self::bit(target);
        }
    }

    /// Only outputs swapped to the read side can replace a stage's initial textures.
    pub(super) fn record_draw(&mut self, role: Role, settings: &ProgramSettings) {
        self.0 |= role.written(settings).0 & role.flipped(settings).0;
    }

    fn iter(self) -> impl Iterator<Item = Target> {
        (0..32)
            .map(Target::Color)
            .chain((0..8).map(Target::Shadow))
            .filter(move |&target| self.contains(target))
    }
}

impl FromIterator<Target> for Buffers {
    fn from_iter<I: IntoIterator<Item = Target>>(targets: I) -> Self {
        Self(
            targets
                .into_iter()
                .fold(0, |bits, target| bits | Self::bit(target)),
        )
    }
}

/// How a program takes part in a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// `shadow*`: geometry drawn to the main shadow colours.
    Shadow,
    /// `shadowcomp*` with a fragment stage.
    ShadowComposite,
    /// `gbuffers_*`: geometry drawn to the main colour buffers.
    Scene,
    /// `begin*`, `prepare*`, `deferred*` and `composite*` with a fragment stage.
    Composite,
    /// `final`, whose output is the screen.
    Final,
    /// A program without a fragment stage. It never flips, whatever its settings say.
    Compute,
    /// `deferred_pre` and `composite_pre`, which only apply their flip overrides.
    Virtual,
}

impl Role {
    fn is_full_screen(self) -> bool {
        matches!(self, Self::ShadowComposite | Self::Composite)
    }

    fn written(self, settings: &ProgramSettings) -> Buffers {
        let target: fn(u8) -> Target = match self {
            Self::Shadow | Self::ShadowComposite => Target::Shadow,
            Self::Scene | Self::Composite => Target::Color,
            Self::Final | Self::Compute | Self::Virtual => return Buffers::default(),
        };
        settings.outputs.iter().copied().map(target).collect()
    }

    /// The buffers that swap main and alt once the program has run.
    fn flipped(self, settings: &ProgramSettings) -> Buffers {
        let mut flipped = match self {
            Self::ShadowComposite | Self::Composite => self.written(settings),
            Self::Virtual => Buffers::default(),
            Self::Shadow | Self::Scene | Self::Final | Self::Compute => return Buffers::default(),
        };
        for (&target, &flip) in &settings.flips {
            flipped.set(target, flip);
        }
        flipped
    }
}

/// One of a colour buffer's two textures. Buffers that no full-screen program writes and nothing
/// flips only have `A`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    A,
    B,
}

/// The textures one program uses. Storage images are on the side that is read.
///
/// Geometry programs read and write the same side, so one that samples a buffer it also draws to
/// needs a copy: WebGPU rejects both uses in one pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sides {
    read: Buffers,
    write: Buffers,
}

impl Sides {
    pub(crate) fn read(self, target: Target) -> Side {
        side(self.read, target)
    }

    pub(crate) fn write(self, target: Target) -> Side {
        side(self.write, target)
    }
}

fn side(on_b: Buffers, target: Target) -> Side {
    if on_b.contains(target) {
        Side::B
    } else {
        Side::A
    }
}

/// Every flip of a frame, planned once per pack.
///
/// Buffers that are not cleared start a frame on the side the previous one left them. The others
/// always start on [`Side::A`], so their bind groups never change between frames.
#[derive(Clone, Debug)]
pub(crate) struct FlipState {
    /// For a frame that starts with every main texture on [`Side::A`].
    programs: Vec<Sides>,
    end: Buffers,
    persistent: Buffers,
    /// Buffers whose main texture was [`Side::B`] when this frame started.
    start: Buffers,
}

impl FlipState {
    /// `programs` lists a frame's programs in execution order.
    pub(crate) fn new<'a>(
        programs: impl IntoIterator<Item = (Role, &'a ProgramSettings)>,
        settings: &BTreeMap<Target, TargetSettings>,
    ) -> Self {
        let mut main = Buffers::default();
        let programs = programs
            .into_iter()
            .map(|(role, settings)| {
                let sides = Sides {
                    read: main,
                    write: if role.is_full_screen() {
                        Buffers(!main.0)
                    } else {
                        main
                    },
                };
                main.0 ^= role.flipped(settings).0;
                sides
            })
            .collect();
        Self {
            programs,
            end: main,
            persistent: settings
                .iter()
                .filter(|(_, settings)| !settings.clear)
                .map(|(&target, _)| target)
                .collect(),
            start: Buffers::default(),
        }
    }

    /// The sides of the program at `index` of the planned list, in the current frame.
    pub(crate) fn sides(&self, index: usize) -> Sides {
        let Sides { read, write } = self.programs[index];
        Sides {
            read: Buffers(read.0 ^ self.start.0),
            write: Buffers(write.0 ^ self.start.0),
        }
    }

    /// The main texture after the last program. It holds the picture, in `colortex0`, of a pack
    /// without a `final` program.
    pub(crate) fn finished(&self, target: Target) -> Side {
        side(Buffers(self.end.0 ^ self.start.0), target)
    }

    /// Moves on to the next frame.
    pub(crate) fn advance(&mut self) {
        self.start.0 ^= self.end.0 & self.persistent.0;
    }
}

/// How a program blends into `target`. `None` leaves it to what is drawn.
pub(crate) fn own_blend(settings: &ProgramSettings, target: Target) -> Option<Blend> {
    let buffer = settings.buffer_blend.get(&target).copied();
    buffer.or(settings.blend)
}

/// What a pack's programs touch, collected before anything is allocated.
#[derive(Clone, Debug, Default)]
pub(crate) struct Demand {
    used: Buffers,
    /// Buffers that need both textures.
    paired: Buffers,
    stored: Buffers,
    blended: Buffers,
    mipmapped: Buffers,
    depth: [bool; 3],
    shadow_depth: [bool; 2],
    /// Whether a program samples `shadow`, whose map depends on `water_shadow`.
    shadow: bool,
    water_shadow: bool,
    /// Names outside the texture tables, which custom images may own.
    names: BTreeSet<String>,
}

impl Demand {
    /// Adds the buffers a program draws to and flips, and the mipmaps it needs. `blends` says
    /// whether it draws anything that blends unless its settings say otherwise.
    pub(crate) fn program(&mut self, role: Role, settings: &ProgramSettings, blends: bool) {
        let written = role.written(settings);
        for target in written.iter() {
            if own_blend(settings, target).map_or(blends, |own| own != Blend::Off) {
                self.blended.set(target, true);
            }
        }
        let flipped = role.flipped(settings);
        self.used.0 |= written.0 | flipped.0;
        self.paired.0 |= flipped.0;
        if role.is_full_screen() {
            self.paired.0 |= written.0;
        }
        for &target in &settings.mipmaps {
            self.mipmapped.set(target, true);
        }
        self.shadow_depth[0] |= role == Role::Shadow;
    }

    /// Adds a sampled texture. Leave out samplers that a custom texture of the pack replaces.
    pub(crate) fn sampler(&mut self, name: &str) {
        match resolve(name, false) {
            Some(Resource::Target(target)) => self.used.set(target, true),
            Some(Resource::Depth(index)) => self.depth[usize::from(index)] = true,
            Some(Resource::ShadowDepth(index)) => {
                self.shadow_depth[usize::from(index)] = true;
                self.shadow |= name == "shadow";
                self.water_shadow |= name == "watershadow";
            }
            Some(
                Resource::Atlas
                | Resource::Lightmap
                | Resource::Normals
                | Resource::Specular
                | Resource::Noise,
            ) => {}
            None => {
                self.names.insert(name.to_owned());
            }
        }
    }

    /// Adds a storage image.
    pub(crate) fn image(&mut self, name: &str) {
        if let Some(target) = image_target(name) {
            self.used.set(target, true);
            self.stored.set(target, true);
        } else {
            self.names.insert(name.to_owned());
        }
    }

    /// Which shadow maps to allocate. `shadowtex1` is copied from `shadowtex0`, so it needs both.
    fn shadow_maps(&self) -> [bool; 2] {
        let opaque = self.shadow_depth[1] || (self.shadow && self.water_shadow);
        [self.shadow_depth[0] || opaque, opaque]
    }

    fn uses_image(&self, image: &CustomImage) -> bool {
        self.names.contains(&image.name) || self.names.contains(&image.sampler)
    }

    fn color(&self, target: Target, settings: TargetSettings, features: wgpu::Features) -> Chosen {
        let usage = if self.stored.contains(target) {
            Usage::Storage
        } else if self.blended.contains(target) {
            Usage::Blend
        } else {
            Usage::Render
        };
        gpu_format(settings.format, features, usage)
    }

    fn color_mips(&self, target: Target, shadow: &ShadowSettings) -> bool {
        match target {
            Target::Color(_) => self.mipmapped.contains(target),
            Target::Shadow(index) => shadow.color_mipmaps.get(usize::from(index)) == Some(&true),
        }
    }
}

/// What texture sizes derive from.
#[derive(Clone, Copy, Debug)]
struct Sizes {
    view: [u32; 2],
    shadow: u32,
    max_2d: u32,
    max_3d: u32,
}

impl Sizes {
    fn flat(&self, size: [u32; 2]) -> wgpu::Extent3d {
        let [width, height] = size.map(|side| side.clamp(1, self.max_2d));
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        }
    }

    fn relative(&self, scale: [f32; 2]) -> [u32; 2] {
        [0, 1].map(|axis| (self.view[axis] as f32 * scale[axis]) as u32)
    }

    fn target(&self, target: Target, size: Option<Extent>) -> wgpu::Extent3d {
        self.flat(match (size, target) {
            (Some(Extent::Fixed([width, height, _])), _) => [width, height],
            (Some(Extent::Relative(scale)), _) => self.relative(scale),
            (None, Target::Color(_)) => self.view,
            (None, Target::Shadow(_)) => [self.shadow; 2],
        })
    }

    fn image(&self, image: &CustomImage) -> wgpu::Extent3d {
        match image.size {
            Extent::Fixed(size) if image.dimension == Dimension::D3 => {
                let [width, height, depth_or_array_layers] =
                    size.map(|side| side.clamp(1, self.max_3d));
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers,
                }
            }
            Extent::Fixed([width, height, _]) => self.flat([width, height]),
            Extent::Relative(scale) => self.flat(self.relative(scale)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn check_limit<T: Ord + std::fmt::Display>(
    name: impl std::fmt::Display,
    limit: &str,
    required: T,
    supported: T,
) -> Result<(), String> {
    if required > supported {
        return Err(t!(
            "graphics.pack.limit",
            name = name,
            limit = limit,
            required = required,
            supported = supported
        ));
    }
    Ok(())
}

// WebGPU reports resource limits but no available VRAM. Leave room for the old scene during swaps.
#[cfg(target_arch = "wasm32")]
fn web_budget_mib() -> u64 {
    let navigator = js_sys::Reflect::get(&js_sys::global(), &"navigator".into()).ok();
    let property = |name: &str| {
        js_sys::Reflect::get(navigator.as_ref()?, &name.into())
            .ok()?
            .as_f64()
    };
    match property("deviceMemory") {
        Some(gb) if gb <= 2.0 => 128,
        Some(gb) if gb > 4.0 => 512,
        None if property("maxTouchPoints") == Some(0.0) => 512,
        _ => 256,
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
pub(crate) enum WebError {
    Pack(String),
    /// A different view size or layer cut can change the outcome without recompiling the pack.
    Size(String),
}

#[cfg(target_arch = "wasm32")]
impl WebError {
    fn limit(relative: bool) -> fn(String) -> Self {
        if relative { Self::Size } else { Self::Pack }
    }
}

#[cfg(target_arch = "wasm32")]
impl From<String> for WebError {
    fn from(error: String) -> Self {
        Self::Pack(error)
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
enum WebExtent {
    Fixed(wgpu::Extent3d),
    View(wgpu::Extent3d),
}

#[cfg(target_arch = "wasm32")]
struct WebPlan<'a> {
    pack: &'a Pack,
    demand: Demand,
    sizes: Sizes,
    limits: wgpu::Limits,
    features: wgpu::Features,
    storage: BTreeMap<u8, Option<&'a str>>,
    dispatches: Vec<&'a ComputeModule>,
    feedback: Buffers,
    depth_feedback: bool,
    shadow_feedback: bool,
    bytes: u64,
    fixed_bytes: u64,
}

#[cfg(target_arch = "wasm32")]
impl<'a> WebPlan<'a> {
    fn texture(
        &mut self,
        name: impl std::fmt::Display,
        extent: WebExtent,
        dimension: Dimension,
        format: wgpu::TextureFormat,
        mipmapped: bool,
        copies: u64,
    ) -> Result<(), WebError> {
        let (size, relative) = match extent {
            WebExtent::Fixed(size) => (size, false),
            WebExtent::View(size) => (size, true),
        };
        let mut side = size.width.max(size.height);
        let layers = size.depth_or_array_layers;
        if dimension == Dimension::D3 {
            check_limit(
                name,
                "maxTextureDimension3D",
                side.max(layers),
                self.limits.max_texture_dimension_3d,
            )
            .map_err(WebError::limit(relative))?;
        } else {
            check_limit(
                &name,
                "maxTextureDimension2D",
                side,
                self.limits.max_texture_dimension_2d,
            )
            .map_err(WebError::limit(relative))?;
            check_limit(
                name,
                "maxTextureArrayLayers",
                layers,
                self.limits.max_texture_array_layers,
            )?;
        }
        let mut texels = 0u64;
        let (mut width, mut height) = (size.width, size.height);
        loop {
            texels += u64::from(width) * u64::from(height);
            if !mipmapped || side <= 1 {
                break;
            }
            width = (width / 2).max(1);
            height = (height / 2).max(1);
            side /= 2;
        }
        let bytes = format
            .block_copy_size(None)
            .expect("uncompressed pack texture");
        let bytes = texels * u64::from(layers) * u64::from(bytes) * copies;
        self.bytes += bytes;
        if !relative {
            self.fixed_bytes += bytes;
        }
        Ok(())
    }

    fn relative_storage(&self, index: u8) -> bool {
        matches!(
            self.pack.buffers.get(&index).map(|buffer| &buffer.object),
            Some(BufferObject::Relative { .. })
        )
    }

    fn layout(
        &mut self,
        name: &'a str,
        layout: &Layout,
        stages: bindings::Stages<'_>,
    ) -> Result<(), WebError> {
        bindings::validate_layout(name, layout, stages, &self.limits)?;
        for slot in &layout.buffers {
            self.storage.insert(slot.index, Some(name));
        }
        Ok(())
    }

    fn draw(
        &mut self,
        name: &'a str,
        role: Role,
        settings: &ProgramSettings,
        modules: &DrawModules,
    ) -> Result<(), WebError> {
        let stages = [
            (wgpu::ShaderStages::VERTEX, modules.vertex.as_str()),
            (wgpu::ShaderStages::FRAGMENT, modules.fragment.as_str()),
        ];
        self.layout(name, &modules.layout, &stages)?;
        let outputs = settings.outputs.iter().take(renderer::MAX_OUTPUTS);
        check_limit(
            name,
            "maxColorAttachments",
            outputs.len() as u32,
            self.limits.max_color_attachments,
        )?;
        let mut cost = 0u32;
        for &index in outputs {
            let format = if role == Role::Final {
                renderer::SCREEN_FORMAT
            } else {
                let target = if matches!(role, Role::Shadow | Role::ShadowComposite) {
                    Target::Shadow(index)
                } else {
                    Target::Color(index)
                };
                let settings = self.pack.targets.get(&target).copied().unwrap_or_default();
                self.demand.color(target, settings, self.features).format
            };
            // WebGPU attachment cost differs from texel size, notably for rgba8unorm.
            cost = cost
                .next_multiple_of(format.target_component_alignment().expect("color format"))
                + format.target_pixel_byte_cost().expect("color format");
        }
        check_limit(
            name,
            "maxColorAttachmentBytesPerSample",
            cost,
            self.limits.max_color_attachment_bytes_per_sample,
        )?;
        if matches!(role, Role::Scene | Role::Shadow) {
            let written = role.written(settings);
            for slot in &modules.layout.textures {
                let source = bindings::Source::of(
                    self.pack,
                    name,
                    slot,
                    self.demand.water_shadow,
                    Buffers::default(),
                );
                match source {
                    bindings::Source::Buffer(Resource::Target(target))
                        if written.contains(target) =>
                    {
                        self.feedback.set(target, true);
                    }
                    bindings::Source::Buffer(Resource::Depth(0)) if role == Role::Scene => {
                        self.depth_feedback = true
                    }
                    bindings::Source::Buffer(Resource::ShadowDepth(0)) if role == Role::Shadow => {
                        self.shadow_feedback = true
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn compute(&mut self, module: &'a ComputeModule) -> Result<(), WebError> {
        let name = &module.name;
        let stages = [(wgpu::ShaderStages::COMPUTE, module.source.as_str())];
        self.layout(name, &module.layout, &stages)?;
        let [x, y, z] = module.local_size;
        if module.local_size.contains(&0) {
            return Err(WebError::Pack(t!(
                "graphics.device.preview_failed",
                error = format_args!("{name}: @workgroup_size({x}, {y}, {z})")
            )));
        }
        let limits = &self.limits;
        check_limit(
            name,
            "maxComputeWorkgroupSizeX",
            x,
            limits.max_compute_workgroup_size_x,
        )?;
        check_limit(
            name,
            "maxComputeWorkgroupSizeY",
            y,
            limits.max_compute_workgroup_size_y,
        )?;
        check_limit(
            name,
            "maxComputeWorkgroupSizeZ",
            z,
            limits.max_compute_workgroup_size_z,
        )?;
        check_limit(
            name,
            "maxComputeInvocationsPerWorkgroup",
            x.saturating_mul(y).saturating_mul(z),
            limits.max_compute_invocations_per_workgroup,
        )?;
        if let WorkGroups::Indirect { buffer, .. } = module.groups {
            self.storage.entry(buffer).or_default();
        }
        self.dispatches.push(module);
        Ok(())
    }

    fn check_dispatch(&self, module: &ComputeModule) -> Result<(), WebError> {
        let name = &module.name;
        match renderer::dispatch(module.groups, module.local_size, self.sizes.view) {
            renderer::Dispatch::Direct([x, y, z]) => check_limit(
                name,
                "maxComputeWorkgroupsPerDimension",
                x.max(y).max(z),
                self.limits.max_compute_workgroups_per_dimension,
            )
            .map_err(WebError::limit(matches!(
                module.groups,
                WorkGroups::Relative(_)
            ))),
            renderer::Dispatch::Indirect { buffer, offset } => check_limit(
                name,
                &format!("bufferObject.{buffer}"),
                offset.saturating_add(12),
                storage_bytes(self.pack, buffer, self.sizes.view),
            )
            .map_err(WebError::limit(self.relative_storage(buffer))),
        }
    }

    fn targets(&mut self) -> Result<(), WebError> {
        for module in &self.dispatches {
            self.check_dispatch(module)?;
        }
        let pack = self.pack;
        let shadow = &pack.shadow;
        let view = WebExtent::View(self.sizes.flat(self.sizes.view));
        self.texture(
            "presentation",
            view,
            Dimension::D2,
            crate::render::context::TARGET_FORMAT,
            false,
            1,
        )?;
        let depth_count = 1 + self.demand.depth[1..].iter().filter(|&&used| used).count() as u64;
        self.texture(
            "depthtex",
            view,
            Dimension::D2,
            DEPTH_FORMAT,
            false,
            depth_count + u64::from(self.depth_feedback),
        )?;
        if pack.last.as_ref().is_some_and(|last| last.draw.is_some()) {
            self.texture(
                "final",
                view,
                Dimension::D2,
                renderer::SCREEN_FORMAT,
                false,
                1,
            )?;
        }
        let map = WebExtent::Fixed(self.sizes.flat([shadow.resolution; 2]));
        for (index, used) in self.demand.shadow_maps().into_iter().enumerate() {
            if used {
                self.texture(
                    "shadowtex",
                    map,
                    Dimension::D2,
                    DEPTH_FORMAT,
                    shadow.depth_mipmaps[index],
                    1,
                )?;
            }
        }
        if self.shadow_feedback {
            self.texture("shadowtex0", map, Dimension::D2, DEPTH_FORMAT, false, 1)?;
        }
        for target in self.demand.used.iter() {
            let settings = pack.targets.get(&target).copied().unwrap_or_default();
            let size = self.sizes.target(target, settings.size);
            let size = match (settings.size, target) {
                (Some(Extent::Relative(_)), _) | (None, Target::Color(_)) => WebExtent::View(size),
                _ => WebExtent::Fixed(size),
            };
            let format = self.demand.color(target, settings, self.features).format;
            let mips = self.demand.color_mips(target, shadow);
            let copies = 1 + u64::from(self.demand.paired.contains(target));
            self.texture(
                format_args!("{target:?}"),
                size,
                Dimension::D2,
                format,
                mips,
                copies,
            )?;
            if self.feedback.contains(target) {
                self.texture(
                    format_args!("{target:?}"),
                    size,
                    Dimension::D2,
                    format,
                    false,
                    1,
                )?;
            }
        }
        for image in &pack.images {
            if self.demand.uses_image(image) {
                self.texture(
                    &image.name,
                    match image.size {
                        Extent::Relative(_) => WebExtent::View(self.sizes.image(image)),
                        Extent::Fixed(_) => WebExtent::Fixed(self.sizes.image(image)),
                    },
                    image.dimension,
                    gpu_format(image.format, self.features, Usage::Storage).format,
                    false,
                    1,
                )?;
            }
        }
        for (index, bound) in pack.textures.iter().enumerate() {
            if let TextureOrigin::Pixels(texture) = &*bound.texture
                && bindings::first_use(pack, index)
            {
                let [width, height, depth_or_array_layers] = texture.size;
                self.texture(
                    &bound.sampler,
                    WebExtent::Fixed(wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers,
                    }),
                    bound.dimension,
                    gpu_format(texture.format, self.features, Usage::Sample).format,
                    false,
                    1,
                )?;
            }
        }
        for (&index, &bound_by) in &self.storage {
            let bytes = storage_bytes(pack, index, self.sizes.view);
            let relative = self.relative_storage(index);
            if let Some(name) = bound_by {
                check_limit(
                    name,
                    "maxStorageBufferBindingSize",
                    bytes,
                    self.limits.max_storage_buffer_binding_size,
                )
                .map_err(WebError::limit(relative))?;
            }
            check_limit(
                format_args!("bufferObject.{index}"),
                "maxBufferSize",
                bytes,
                self.limits.max_buffer_size,
            )
            .map_err(WebError::limit(relative))?;
            self.bytes += bytes;
            if !relative {
                self.fixed_bytes += bytes;
            }
        }
        Ok(())
    }
}

/// Selects a render size before creating any resources. Keep fixed allocations and
/// program limits intact, even when only a smaller view will fit.
#[cfg(target_arch = "wasm32")]
pub(super) fn validate_web(
    pack: &Pack,
    device: &wgpu::Device,
    view: [u32; 2],
    scene_bytes: u64,
) -> Result<[u32; 2], WebError> {
    let mut plan = WebPlan {
        pack,
        demand: renderer::web_demand(pack),
        sizes: Sizes {
            view,
            shadow: pack.shadow.resolution,
            max_2d: u32::MAX,
            max_3d: u32::MAX,
        },
        limits: device.limits(),
        features: device.features(),
        storage: BTreeMap::new(),
        dispatches: Vec::new(),
        feedback: Buffers::default(),
        depth_feedback: false,
        shadow_feedback: false,
        bytes: 0,
        // A layer cut can change scene geometry. Only fixed pack resources rule out a retry.
        fixed_bytes: 0,
    };
    for (slot, program) in &pack.scene {
        let role = if slot.is_shadow() {
            Role::Shadow
        } else {
            Role::Scene
        };
        plan.draw(&program.name, role, &program.settings, &program.modules)?;
    }
    for (role, programs) in [
        (Role::Compute, pack.setup.as_slice()),
        (Role::Composite, &pack.begin),
        (Role::ShadowComposite, &pack.shadowcomp),
        (Role::Composite, &pack.prepare),
        (Role::Composite, &pack.deferred),
        (Role::Composite, &pack.composite),
        (Role::Final, pack.last.as_slice()),
    ] {
        for program in programs {
            for module in &program.compute {
                plan.compute(module)?;
            }
            if let Some(draw) = &program.draw
                && !program.settings.outputs.is_empty()
            {
                plan.draw(&program.name, role, &program.settings, draw)?;
            }
        }
    }
    // Below quarter size the fallback is preferable to a heavily pixelated view.
    const MIN_PERCENT: u32 = 25;
    let budget = web_budget_mib();
    let mut percent = 100;
    loop {
        plan.sizes.view = view.map(|side| ((side * percent + 50) / 100).max(1));
        plan.bytes = scene_bytes;
        plan.fixed_bytes = 0;
        match plan.targets() {
            Ok(()) if plan.bytes <= budget << 20 => return Ok(plan.sizes.view),
            Ok(()) => {
                if percent == MIN_PERCENT || scene_bytes + plan.fixed_bytes >= budget << 20 {
                    let error = WebError::limit(plan.fixed_bytes < budget << 20);
                    return Err(error(t!(
                        "graphics.pack.memory",
                        required = plan.bytes.div_ceil(1 << 20),
                        budget = budget
                    )));
                }
            }
            Err(WebError::Size(_)) if percent > MIN_PERCENT => {}
            Err(error) => return Err(error),
        }
        percent -= 5;
    }
}

/// Bind group layout types for a texture and the sampler that reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pub texture: wgpu::TextureSampleType,
    pub sampler: wgpu::SamplerBindingType,
}

/// Depth formats bind as a depth texture for comparisons only; read as plain values they are
/// unfilterable floats. Integer formats keep their own type whatever `sampling` asks for.
pub(crate) fn binding(
    format: wgpu::TextureFormat,
    sampling: Sampling,
    features: wgpu::Features,
) -> Binding {
    use wgpu::{SamplerBindingType as Sampler, TextureSampleType as Sample};

    // WebGPU's texture-formats-tier1 permits normalized 16-bit textures but not linear filtering.
    #[cfg(target_arch = "wasm32")]
    {
        use wgpu::TextureFormat as T;
        if matches!(
            format,
            T::R16Unorm
                | T::Rg16Unorm
                | T::Rgba16Unorm
                | T::R16Snorm
                | T::Rg16Snorm
                | T::Rgba16Snorm
        ) {
            return Binding {
                texture: Sample::Float { filterable: false },
                sampler: Sampler::NonFiltering,
            };
        }
    }
    let (texture, sampler) = match format.sample_type(None, Some(features)) {
        Some(Sample::Depth) if sampling == Sampling::Compare => {
            (Sample::Depth, Sampler::Comparison)
        }
        Some(float @ Sample::Float { filterable: true }) => (float, Sampler::Filtering),
        Some(integer @ (Sample::Sint | Sample::Uint)) => (integer, Sampler::NonFiltering),
        _ => (Sample::Float { filterable: false }, Sampler::NonFiltering),
    };
    Binding { texture, sampler }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Filter {
    linear: bool,
    /// Without it only level 0 is read, whatever level the shader asks for.
    mipmapped: bool,
    compare: bool,
}

impl Filter {
    const COUNT: usize = 8;

    fn index(self) -> usize {
        usize::from(self.linear) + 2 * usize::from(self.mipmapped) + 4 * usize::from(self.compare)
    }

    fn from_index(index: usize) -> Self {
        Self {
            linear: index & 1 != 0,
            mipmapped: index & 2 != 0,
            compare: index & 4 != 0,
        }
    }

    /// `resource` is `None` for custom images. `mipmaps` are those the program asks for; shadow
    /// maps and colours follow the pack-wide settings instead.
    fn new(
        resource: Option<Resource>,
        binding: wgpu::SamplerBindingType,
        mipmaps: &[Target],
        shadow: &ShadowSettings,
    ) -> Self {
        let flag = |flags: [bool; 2], index: u8| flags.get(usize::from(index)) == Some(&true);
        let (nearest, mipmapped) = match resource {
            Some(Resource::ShadowDepth(index)) => (
                flag(shadow.depth_nearest, index),
                flag(shadow.depth_mipmaps, index),
            ),
            Some(Resource::Target(Target::Shadow(index))) => (
                flag(shadow.color_nearest, index),
                flag(shadow.color_mipmaps, index),
            ),
            Some(Resource::Target(target)) => (false, mipmaps.contains(&target)),
            _ => (false, false),
        };
        Self {
            linear: !nearest && binding != wgpu::SamplerBindingType::NonFiltering,
            mipmapped,
            compare: binding == wgpu::SamplerBindingType::Comparison,
        }
    }

    fn create(self, device: &wgpu::Device) -> wgpu::Sampler {
        let (filter, mipmap_filter) = if self.linear {
            (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear)
        } else {
            (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest)
        };
        device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pack buffer sampler"),
            mag_filter: filter,
            min_filter: filter,
            mipmap_filter,
            lod_max_clamp: if self.mipmapped { 32.0 } else { 0.0 },
            compare: self.compare.then_some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        })
    }
}

fn clear_color(target: Target, settings: &TargetSettings, fog: [f32; 3]) -> [f32; 4] {
    settings.clear_color.unwrap_or(match target {
        Target::Color(0) => [fog[0], fog[1], fog[2], 1.0],
        Target::Color(1) | Target::Shadow(_) => [1.0; 4],
        Target::Color(_) => [0.0; 4],
    })
}

/// Integer buffers take the bits of each float as an integer, clamped to the channel's range, as
/// Iris documents for `<buffer>ClearColor`.
fn clear_value(color: [f32; 4], chosen: Chosen) -> wgpu::Color {
    let format = chosen.format;
    let bits = format
        .block_copy_size(None)
        .map_or(32, |bytes| bytes * 8 / u32::from(format.components()));
    let [r, g, b, a] = color.map(|value| match format.sample_type(None, None) {
        Some(wgpu::TextureSampleType::Uint) => {
            f64::from(value.to_bits().min(u32::MAX >> (32 - bits)))
        }
        Some(wgpu::TextureSampleType::Sint) => {
            let highest = i32::MAX >> (32 - bits);
            f64::from(value.to_bits().cast_signed().clamp(!highest, highest))
        }
        _ => f64::from(value),
    });
    let a = if chosen.forces_opaque_alpha { 1.0 } else { a };
    wgpu::Color { r, g, b, a }
}

/// Opens a pass over one level that starts as `value`, or as 1 for a depth texture.
fn begin<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    value: wgpu::Color,
    depth_slice: Option<u32>,
) -> wgpu::RenderPass<'a> {
    let is_depth = view.texture().format() == DEPTH_FORMAT;
    let color = [Some(wgpu::RenderPassColorAttachment {
        view,
        depth_slice,
        resolve_target: None,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(value),
            store: wgpu::StoreOp::Store,
        },
    })];
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("pack buffer level"),
        color_attachments: if is_depth { &[] } else { &color },
        depth_stencil_attachment: is_depth.then_some(wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(1.0),
                store: wgpu::StoreOp::Store,
            }),
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

struct MipPipeline {
    format: wgpu::TextureFormat,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl MipPipeline {
    fn new(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
    ) -> Self {
        use wgpu::TextureSampleType as Sample;

        let (sample_type, entry_point) = match format.sample_type(None, None) {
            Some(Sample::Depth) => (Sample::Depth, "mip_depth"),
            Some(Sample::Sint) => (Sample::Sint, "mip_sint"),
            Some(Sample::Uint) => (Sample::Uint, "mip_uint"),
            _ => (Sample::Float { filterable: false }, "mip_float"),
        };
        let is_depth = sample_type == Sample::Depth;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pack mip source"),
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
            label: Some("pack mip level"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let color = [Some(wgpu::ColorTargetState::from(format))];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(entry_point),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vertex_screen"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: is_depth.then(|| wgpu::DepthStencilState {
                format,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                targets: if is_depth { &[] } else { &color },
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            format,
            layout,
            pipeline,
        }
    }
}

/// Compiled when the first texture with mipmaps is allocated.
#[derive(Default)]
struct MipPipelines {
    shader: Option<wgpu::ShaderModule>,
    formats: Vec<MipPipeline>,
}

impl MipPipelines {
    fn get(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> &MipPipeline {
        let index = self
            .formats
            .iter()
            .position(|pipeline| pipeline.format == format)
            .unwrap_or_else(|| {
                let module = self
                    .shader
                    .get_or_insert_with(|| shader(device, "pack mips", include_str!("mips.wgsl")));
                self.formats.push(MipPipeline::new(device, module, format));
                self.formats.len() - 1
            });
        &self.formats[index]
    }
}

/// The passes that fill a texture's levels from level 0.
struct Mips {
    pipeline: wgpu::RenderPipeline,
    /// For every level but the first, the level above it and its own view.
    levels: Vec<(wgpu::BindGroup, wgpu::TextureView)>,
}

impl Mips {
    fn generate(&self, encoder: &mut wgpu::CommandEncoder) {
        for (source, level) in &self.levels {
            let mut pass = begin(encoder, level, wgpu::Color::TRANSPARENT, None);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, source, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

/// What a texture keeps when it is resized.
#[derive(Clone, Copy)]
struct Kind {
    label: &'static str,
    format: wgpu::TextureFormat,
    dimension: wgpu::TextureDimension,
    usage: wgpu::TextureUsages,
    mipmapped: bool,
}

struct Allocation {
    kind: Kind,
    texture: wgpu::Texture,
    /// Every level, for sampling.
    view: OwnedView,
    /// Level 0 alone, for attachments and storage images.
    base: wgpu::TextureView,
    mips: Option<Mips>,
    /// Holds nothing yet, so it needs a clear even if the pack turns clearing off.
    fresh: bool,
}

impl Allocation {
    fn new(
        device: &wgpu::Device,
        pipelines: &mut MipPipelines,
        kind: Kind,
        size: wgpu::Extent3d,
    ) -> Self {
        let levels = if kind.mipmapped {
            size.max_mips(kind.dimension)
        } else {
            1
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(kind.label),
            size,
            mip_level_count: levels,
            sample_count: 1,
            dimension: kind.dimension,
            format: kind.format,
            usage: kind.usage,
            view_formats: &[],
        });
        let level_view = |level| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let base = level_view(0);
        let mips = (levels > 1).then(|| {
            let MipPipeline {
                layout, pipeline, ..
            } = pipelines.get(device, kind.format);
            let mut above = base.clone();
            let levels = (1..levels)
                .map(|level| {
                    let source = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("pack mip source"),
                        layout,
                        entries: &[wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&above),
                        }],
                    });
                    above = level_view(level);
                    (source, above.clone())
                })
                .collect();
            Mips {
                pipeline: pipeline.clone(),
                levels,
            }
        });
        Self {
            kind,
            view: OwnedView(texture.create_view(&wgpu::TextureViewDescriptor::default())),
            base,
            mips,
            texture,
            fresh: true,
        }
    }

    /// Reallocates for another size and returns whether that was needed.
    fn resize(
        &mut self,
        device: &wgpu::Device,
        pipelines: &mut MipPipelines,
        size: wgpu::Extent3d,
    ) -> bool {
        let changed = self.texture.size() != size;
        if changed {
            *self = Self::new(device, pipelines, self.kind, size);
        }
        changed
    }

    /// Clears level 0 if `always` or if nothing has been stored yet. Textures that cannot be
    /// rendered to are zeroed instead of taking `value`.
    fn clear(&mut self, encoder: &mut wgpu::CommandEncoder, always: bool, value: wgpu::Color) {
        let fresh = std::mem::take(&mut self.fresh);
        if !(fresh || always) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !self
            .kind
            .usage
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            encoder.clear_texture(&self.texture, &wgpu::ImageSubresourceRange::default());
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if self.kind.dimension == wgpu::TextureDimension::D3 {
            for slice in 0..self.texture.size().depth_or_array_layers {
                drop(begin(encoder, &self.base, value, Some(slice)));
            }
            return;
        }
        drop(begin(encoder, &self.base, value, None));
    }
}

struct Buffer {
    settings: TargetSettings,
    chosen: Chosen,
    a: Allocation,
    b: Option<Allocation>,
}

impl Buffer {
    fn sides_mut(&mut self) -> impl Iterator<Item = &mut Allocation> {
        std::iter::once(&mut self.a).chain(&mut self.b)
    }
}

struct Image {
    settings: CustomImage,
    allocation: Allocation,
}

/// Points of a frame at which the depth so far is kept, before more geometry covers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DepthCopy {
    /// After the opaque shadow casters: fills `shadowtex1`.
    ShadowOpaque,
    /// After the opaque geometry, before handheld objects: fills `depthtex2`.
    BeforeHand,
    /// After handheld objects, before the deferred programs and the translucent geometry: fills
    /// `depthtex1`.
    BeforeTranslucent,
}

/// The textures of one view of a running pack.
pub(crate) struct Targets {
    features: wgpu::Features,
    sizes: Sizes,
    shadow: ShadowSettings,
    water_shadow: bool,
    buffers: BTreeMap<Target, Buffer>,
    depth: [Option<Allocation>; 3],
    shadow_depth: [Option<Allocation>; 2],
    images: Vec<Image>,
    samplers: [wgpu::Sampler; Filter::COUNT],
    pipelines: MipPipelines,
}

impl Targets {
    /// Allocates what `demand` lists, plus `depthtex0`. Buffers missing from `settings` use the
    /// defaults. `view` is in pixels.
    pub(crate) fn new(
        device: &wgpu::Device,
        view: [u32; 2],
        demand: &Demand,
        settings: &BTreeMap<Target, TargetSettings>,
        shadow: ShadowSettings,
        images: &[CustomImage],
    ) -> Self {
        use wgpu::TextureUsages as Usages;

        let features = device.features();
        let limits = device.limits();
        let sizes = Sizes {
            view,
            shadow: shadow.resolution,
            max_2d: limits.max_texture_dimension_2d,
            max_3d: limits.max_texture_dimension_3d,
        };
        let mut pipelines = MipPipelines::default();
        let buffers = demand
            .used
            .iter()
            .map(|target| {
                let settings = settings.get(&target).copied().unwrap_or_default();
                let chosen = demand.color(target, settings, features);
                let mut usage =
                    Usages::RENDER_ATTACHMENT | Usages::TEXTURE_BINDING | Usages::COPY_SRC;
                usage.set(Usages::STORAGE_BINDING, demand.stored.contains(target));
                let kind = Kind {
                    label: "pack color buffer",
                    format: chosen.format,
                    dimension: wgpu::TextureDimension::D2,
                    usage,
                    mipmapped: demand.color_mips(target, &shadow),
                };
                let size = sizes.target(target, settings.size);
                let mut allocate = || Allocation::new(device, &mut pipelines, kind, size);
                let buffer = Buffer {
                    settings,
                    chosen,
                    a: allocate(),
                    b: demand.paired.contains(target).then(allocate),
                };
                (target, buffer)
            })
            .collect();
        let mut depth_map = |label, size, mipmapped| {
            let kind = Kind {
                label,
                format: DEPTH_FORMAT,
                dimension: wgpu::TextureDimension::D2,
                usage: Usages::RENDER_ATTACHMENT
                    | Usages::TEXTURE_BINDING
                    | Usages::COPY_SRC
                    | Usages::COPY_DST,
                mipmapped,
            };
            Allocation::new(device, &mut pipelines, kind, size)
        };
        let depth = std::array::from_fn(|index| {
            (index == 0 || demand.depth[index])
                .then(|| depth_map("pack depth buffer", sizes.flat(sizes.view), false))
        });
        let shadow_maps = demand.shadow_maps();
        let shadow_depth = std::array::from_fn(|index| {
            shadow_maps[index].then(|| {
                depth_map(
                    "pack shadow map",
                    sizes.flat([sizes.shadow; 2]),
                    shadow.depth_mipmaps[index],
                )
            })
        });
        let images = images
            .iter()
            .filter(|image| demand.uses_image(image))
            .map(|image| {
                let kind = Kind {
                    label: "pack image",
                    format: gpu_format(image.format, features, Usage::Storage).format,
                    // Rune's WGSL has no one-dimensional textures; those are one texel high.
                    dimension: if image.dimension == Dimension::D3 {
                        wgpu::TextureDimension::D3
                    } else {
                        wgpu::TextureDimension::D2
                    },
                    // Browser WebGPU clears storage images with a render pass per slice.
                    usage: Usages::TEXTURE_BINDING
                        | Usages::STORAGE_BINDING
                        | if cfg!(target_arch = "wasm32") {
                            Usages::RENDER_ATTACHMENT
                        } else {
                            Usages::COPY_DST
                        },
                    mipmapped: false,
                };
                Image {
                    settings: image.clone(),
                    allocation: Allocation::new(device, &mut pipelines, kind, sizes.image(image)),
                }
            })
            .collect();
        Self {
            features,
            sizes,
            shadow,
            water_shadow: demand.water_shadow,
            buffers,
            depth,
            shadow_depth,
            images,
            samplers: std::array::from_fn(|index| Filter::from_index(index).create(device)),
            pipelines,
        }
    }

    /// Reallocates the textures whose size follows the view, losing their contents. Returns
    /// whether there were any, in which case bind groups made from the old views are stale.
    pub(crate) fn resize(&mut self, device: &wgpu::Device, view: [u32; 2]) -> bool {
        self.sizes.view = view;
        let mut changed = false;
        for (&target, buffer) in &mut self.buffers {
            let size = self.sizes.target(target, buffer.settings.size);
            for allocation in buffer.sides_mut() {
                changed |= allocation.resize(device, &mut self.pipelines, size);
            }
        }
        let size = self.sizes.flat(view);
        for allocation in self.depth.iter_mut().flatten() {
            changed |= allocation.resize(device, &mut self.pipelines, size);
        }
        for image in &mut self.images {
            let size = self.sizes.image(&image.settings);
            changed |= image.allocation.resize(device, &mut self.pipelines, size);
        }
        changed
    }

    /// Starts a frame, before its first program. Clears both textures of the colour buffers and
    /// the custom images the pack wants cleared, `depthtex0` and `shadowtex0`; passes that draw to
    /// them must load. New textures are cleared once whatever the pack says.
    pub(crate) fn clear(&mut self, encoder: &mut wgpu::CommandEncoder, fog: [f32; 3]) {
        for (&target, buffer) in &mut self.buffers {
            let value = clear_value(clear_color(target, &buffer.settings, fog), buffer.chosen);
            let always = buffer.settings.clear;
            for allocation in buffer.sides_mut() {
                allocation.clear(encoder, always, value);
            }
        }
        let maps = self.depth.iter_mut().enumerate();
        for (index, allocation) in maps.chain(self.shadow_depth.iter_mut().enumerate()) {
            if let Some(allocation) = allocation {
                allocation.clear(encoder, index == 0, wgpu::Color::WHITE);
            }
        }
        for image in &mut self.images {
            image
                .allocation
                .clear(encoder, image.settings.clear, wgpu::Color::TRANSPARENT);
        }
    }

    /// Does nothing when no program samples the copy.
    pub(crate) fn copy_depth(&self, encoder: &mut wgpu::CommandEncoder, point: DepthCopy) {
        let (source, copy) = match point {
            DepthCopy::ShadowOpaque => (&self.shadow_depth[0], &self.shadow_depth[1]),
            DepthCopy::BeforeHand => (&self.depth[0], &self.depth[2]),
            DepthCopy::BeforeTranslucent => (&self.depth[0], &self.depth[1]),
        };
        if let (Some(source), Some(copy)) = (source, copy) {
            encoder.copy_texture_to_texture(
                source.texture.as_image_copy(),
                copy.texture.as_image_copy(),
                source.texture.size(),
            );
        }
    }

    /// Rebuilds the mipmaps of a buffer or shadow map from its level 0. Does nothing for textures
    /// that no program samples with mipmaps.
    pub(crate) fn generate_mips(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        resource: Resource,
        side: Side,
    ) {
        if let Some(mips) = self
            .allocation(resource, side)
            .and_then(|allocation| allocation.mips.as_ref())
        {
            mips.generate(encoder);
        }
    }

    /// The texture a sampler reads. `side` only matters to colour buffers. `None` for textures the
    /// scene provides, see [`resolve`], and for names the pack never declared.
    pub(crate) fn view(&self, name: &str, side: Side) -> Option<&wgpu::TextureView> {
        Some(&self.sampled(name, side)?.view)
    }

    /// The single level behind a storage image: `colorimgN`, `shadowcolorimgN` or a custom image.
    pub(crate) fn image(&self, name: &str, side: Side) -> Option<&wgpu::TextureView> {
        let allocation = match self.images.iter().find(|image| image.settings.name == name) {
            Some(image) => &image.allocation,
            None => self.allocation(Resource::Target(image_target(name)?), side)?,
        };
        Some(&allocation.base)
    }

    /// The single level a pass draws to.
    pub(crate) fn attachment(&self, resource: Resource, side: Side) -> Option<&wgpu::TextureView> {
        Some(&self.allocation(resource, side)?.base)
    }

    pub(crate) fn format(&self, target: Target) -> Option<Chosen> {
        Some(self.buffers.get(&target)?.chosen)
    }

    /// The sampler for a texture that [`Self::view`] resolves. `mipmaps` are the reading program's
    /// [`ProgramSettings::mipmaps`]; without them OpenGL reads level 0 only.
    pub(crate) fn sampler(
        &self,
        name: &str,
        sampling: Sampling,
        mipmaps: &[Target],
    ) -> Option<&wgpu::Sampler> {
        let resource = match self.custom(name) {
            Some(_) => None,
            None => resolve(name, self.water_shadow),
        };
        let binding = self.binding(name, sampling)?;
        let filter = Filter::new(resource, binding.sampler, mipmaps, &self.shadow);
        Some(&self.samplers[filter.index()])
    }

    /// The bind group layout types for a texture that [`Self::view`] resolves.
    pub(crate) fn binding(&self, name: &str, sampling: Sampling) -> Option<Binding> {
        let allocation = self.sampled(name, Side::A)?;
        Some(binding(allocation.kind.format, sampling, self.features))
    }

    fn custom(&self, sampler: &str) -> Option<&Image> {
        self.images
            .iter()
            .find(|image| image.settings.sampler == sampler)
    }

    fn sampled(&self, name: &str, side: Side) -> Option<&Allocation> {
        match self.custom(name) {
            Some(image) => Some(&image.allocation),
            None => self.allocation(resolve(name, self.water_shadow)?, side),
        }
    }

    fn allocation(&self, resource: Resource, side: Side) -> Option<&Allocation> {
        match resource {
            Resource::Target(target) => {
                let buffer = self.buffers.get(&target)?;
                match side {
                    Side::A => Some(&buffer.a),
                    Side::B => buffer.b.as_ref(),
                }
            }
            Resource::Depth(index) => self.depth.get(usize::from(index))?.as_ref(),
            Resource::ShadowDepth(index) => self.shadow_depth.get(usize::from(index))?.as_ref(),
            Resource::Atlas
            | Resource::Lightmap
            | Resource::Normals
            | Resource::Specular
            | Resource::Noise => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use litematica_shaderpack::types::Factor;

    use super::*;
    use wgpu::TextureFormat as T;

    const NORM16: wgpu::Features = wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
    const SMALL_FLOAT: wgpu::Features = wgpu::Features::RG11B10UFLOAT_RENDERABLE;

    fn writes(outputs: &[u8]) -> ProgramSettings {
        ProgramSettings {
            outputs: outputs.to_vec(),
            ..Default::default()
        }
    }

    fn flips(outputs: &[u8], flips: &[(Target, bool)]) -> ProgramSettings {
        ProgramSettings {
            flips: flips.iter().copied().collect(),
            ..writes(outputs)
        }
    }

    fn plan(programs: &[(Role, ProgramSettings)], persistent: &[Target]) -> FlipState {
        let settings: BTreeMap<_, _> = persistent
            .iter()
            .map(|&target| {
                let settings = TargetSettings {
                    clear: false,
                    ..Default::default()
                };
                (target, settings)
            })
            .collect();
        FlipState::new(
            programs.iter().map(|(role, settings)| (*role, settings)),
            &settings,
        )
    }

    fn read_write(state: &FlipState, index: usize, target: Target) -> (Side, Side) {
        let sides = state.sides(index);
        (sides.read(target), sides.write(target))
    }

    #[test]
    fn full_screen_programs_alternate_and_geometry_follows() {
        let state = plan(
            &[
                (Role::Composite, writes(&[5])),
                (Role::Scene, writes(&[0])),
                (Role::Composite, writes(&[0])),
                (Role::Scene, writes(&[0])),
                (Role::Composite, writes(&[0])),
                (Role::Composite, writes(&[0])),
                (Role::Final, writes(&[0])),
            ],
            &[],
        );
        let color = Target::Color(0);
        assert_eq!(read_write(&state, 1, color), (Side::A, Side::A));
        assert_eq!(read_write(&state, 2, color), (Side::A, Side::B));
        assert_eq!(read_write(&state, 3, color), (Side::B, Side::B));
        assert_eq!(read_write(&state, 4, color), (Side::B, Side::A));
        assert_eq!(read_write(&state, 5, color), (Side::A, Side::B));
        assert_eq!(state.sides(6).read(color), Side::B);
        assert_eq!(state.finished(color), Side::B);

        let prepared = Target::Color(5);
        assert_eq!(read_write(&state, 0, prepared), (Side::A, Side::B));
        assert_eq!(state.sides(1).read(prepared), Side::B);
        assert_eq!(state.sides(6).read(prepared), Side::B);
    }

    #[test]
    fn overrides_replace_the_flip_of_a_write() {
        let (kept, forced) = (Target::Color(0), Target::Color(3));
        let state = plan(
            &[
                (
                    Role::Composite,
                    flips(&[0, 1], &[(kept, false), (forced, true)]),
                ),
                (Role::Composite, writes(&[0])),
                (Role::Final, writes(&[])),
            ],
            &[],
        );
        assert_eq!(read_write(&state, 1, kept), (Side::A, Side::B));
        assert_eq!(state.sides(1).read(forced), Side::B);
        assert_eq!(state.sides(1).read(Target::Color(1)), Side::B);
        assert_eq!(state.sides(2).read(kept), Side::B);
    }

    #[test]
    fn only_fragment_and_virtual_programs_flip() {
        let (color, other) = (Target::Color(0), Target::Color(1));
        let state = plan(
            &[
                (Role::Compute, flips(&[0], &[(other, true)])),
                (Role::Scene, flips(&[0], &[(other, true)])),
                (Role::Virtual, flips(&[0], &[(other, true)])),
                (Role::Final, writes(&[])),
            ],
            &[],
        );
        assert_eq!(state.sides(2).read(other), Side::A);
        assert_eq!(state.sides(3).read(other), Side::B);
        assert_eq!(state.sides(3).read(color), Side::A);
    }

    #[test]
    fn shadow_composites_flip_shadow_colours() {
        let state = plan(
            &[
                (Role::Shadow, writes(&[0])),
                (Role::ShadowComposite, writes(&[0])),
                (Role::Scene, writes(&[0])),
            ],
            &[],
        );
        assert_eq!(state.sides(2).read(Target::Shadow(0)), Side::B);
        assert_eq!(state.sides(2).read(Target::Color(0)), Side::A);
    }

    #[test]
    fn uncleared_buffers_keep_their_side_between_frames() {
        let (history, color) = (Target::Color(7), Target::Color(0));
        let mut state = plan(&[(Role::Composite, writes(&[0, 7]))], &[history]);
        for start in [Side::A, Side::B, Side::A] {
            let next = if start == Side::A { Side::B } else { Side::A };
            assert_eq!(read_write(&state, 0, history), (start, next));
            assert_eq!(state.finished(history), next);
            assert_eq!(read_write(&state, 0, color), (Side::A, Side::B));
            state.advance();
        }
    }

    #[test]
    fn formats_fall_back_without_their_feature() {
        let cases = [
            (Format::R16, NORM16, T::R16Unorm, T::R32Float),
            (Format::Rgb16, NORM16, T::Rgba16Unorm, T::Rgba32Float),
            (Format::Rg16Snorm, NORM16, T::Rg16Snorm, T::Rg32Float),
            (
                Format::R11fG11fB10f,
                SMALL_FLOAT,
                T::Rg11b10Ufloat,
                T::Rgba16Float,
            ),
        ];
        for (format, feature, native, fallback) in cases {
            let choose = |features| gpu_format(format, features, Usage::Render).format;
            assert_eq!(choose(feature), native, "{format:?}");
            assert_eq!(choose(wgpu::Features::empty()), fallback, "{format:?}");
        }
        for (format, expected) in [
            (Format::R3G3B2, T::Rgba8Unorm),
            (Format::Rgb5A1, T::Rgba8Unorm),
            (Format::Rgb9E5, T::Rgba16Float),
        ] {
            let chosen = gpu_format(format, NORM16 | SMALL_FLOAT, Usage::Render);
            assert_eq!(chosen.format, expected, "{format:?}");
        }
    }

    #[test]
    fn buffers_that_something_blends_into_get_a_format_that_blends() {
        let none = wgpu::Features::empty();
        let format = |settings: &ProgramSettings, blends| {
            let mut demand = Demand::default();
            demand.program(Role::Scene, settings, blends);
            let usage = if demand.blended.contains(Target::Color(1)) {
                Usage::Blend
            } else {
                Usage::Render
            };
            gpu_format(Format::Rgba16, none, usage).format
        };
        let mut settings = writes(&[1]);
        assert_eq!(format(&settings, true), T::Rgba16Float);
        assert_eq!(format(&settings, false), T::Rgba32Float);
        settings.blend = Some(Blend::Off);
        assert_eq!(format(&settings, true), T::Rgba32Float);
        let add = Blend::On {
            src: Factor::One,
            dst: Factor::One,
            src_alpha: Factor::One,
            dst_alpha: Factor::One,
        };
        settings.buffer_blend.insert(Target::Color(1), add);
        assert_eq!(format(&settings, false), T::Rgba16Float);
    }

    #[test]
    fn alpha_is_opaque_only_where_the_gpu_adds_it() {
        let opaque =
            |format, features| gpu_format(format, features, Usage::Render).forces_opaque_alpha;
        let none = wgpu::Features::empty();
        assert!(opaque(Format::Rgb8, none));
        assert!(opaque(Format::R11fG11fB10f, none));
        assert!(!opaque(Format::R11fG11fB10f, SMALL_FLOAT));
        assert!(!opaque(Format::Rgb5A1, none));
        assert!(!opaque(Format::R16f, none));
    }

    #[test]
    fn every_choice_is_valid_for_its_usage() {
        use wgpu::{TextureFormatFeatureFlags as Flags, TextureUsages as Usages};

        for features in [wgpu::Features::empty(), NORM16 | SMALL_FLOAT] {
            for &format in Format::ALL {
                let choose = |usage| {
                    let chosen = gpu_format(format, features, usage).format;
                    let support = chosen.guaranteed_format_features(features);
                    // Rune lists these as storage formats only, but WebGPU's tier renders to them.
                    let renders = support.allowed_usages.contains(Usages::RENDER_ATTACHMENT)
                        || chosen.required_features() == NORM16;
                    (chosen, support, renders)
                };
                let (chosen, _, renders) = choose(Usage::Render);
                assert!(renders, "{format:?} renders to {chosen:?}");

                let (chosen, support, renders) = choose(Usage::Storage);
                let mut access = Flags::STORAGE_READ_ONLY | Flags::STORAGE_WRITE_ONLY;
                access.set(Flags::STORAGE_READ_WRITE, chosen.components() == 1);
                assert!(
                    renders && support.flags.contains(access),
                    "{format:?} stores to {chosen:?}"
                );

                let (chosen, support, _) = choose(Usage::Sample);
                assert!(
                    support.allowed_usages.contains(Usages::TEXTURE_BINDING),
                    "{format:?} samples {chosen:?}"
                );
            }
        }
    }

    #[test]
    fn sampler_names_and_aliases_resolve() {
        let color = |index| Resource::Target(Target::Color(index));
        let shadow_color = |index| Resource::Target(Target::Shadow(index));
        for (names, expected) in [
            (&["gtexture", "texture", "tex"][..], Resource::Atlas),
            (&["lightmap"], Resource::Lightmap),
            (&["normals"], Resource::Normals),
            (&["specular"], Resource::Specular),
            (&["noisetex"], Resource::Noise),
            (&["colortex0", "gcolor"], color(0)),
            (&["colortex1", "gdepth"], color(1)),
            (&["colortex2", "gnormal"], color(2)),
            (&["colortex3", "composite"], color(3)),
            (&["colortex4", "gaux1"], color(4)),
            (&["colortex5", "gaux2"], color(5)),
            (&["colortex6", "gaux3"], color(6)),
            (&["colortex7", "gaux4"], color(7)),
            (&["colortex15"], color(15)),
            (&["depthtex0", "gdepthtex"], Resource::Depth(0)),
            (&["depthtex1"], Resource::Depth(1)),
            (&["depthtex2"], Resource::Depth(2)),
            (
                &["shadowtex0", "shadow", "watershadow"],
                Resource::ShadowDepth(0),
            ),
            (&["shadowtex1"], Resource::ShadowDepth(1)),
            (&["shadowcolor0", "shadowcolor"], shadow_color(0)),
            (&["shadowcolor1"], shadow_color(1)),
        ] {
            for name in names {
                assert_eq!(resolve(name, false), Some(expected), "{name}");
            }
        }
        assert_eq!(resolve("shadow", true), Some(Resource::ShadowDepth(1)));
        assert_eq!(resolve("watershadow", true), Some(Resource::ShadowDepth(0)));
        assert_eq!(resolve("depthtex3", false), None);
        assert_eq!(resolve("voxels", false), None);
    }

    #[test]
    fn storage_image_names_resolve_within_the_buffers() {
        assert_eq!(image_target("colorimg5"), Some(Target::Color(5)));
        assert_eq!(image_target("shadowcolorimg1"), Some(Target::Shadow(1)));
        assert_eq!(image_target("colorimg32"), None);
        assert_eq!(image_target("shadowcolorimg8"), None);
        assert_eq!(image_target("colortex5"), None);
    }

    #[test]
    fn demand_pairs_only_buffers_that_alternate() {
        let mut demand = Demand::default();
        demand.program(Role::Shadow, &writes(&[1]), false);
        demand.program(Role::Scene, &writes(&[0, 2]), true);
        demand.program(
            Role::Composite,
            &flips(&[0], &[(Target::Color(0), false), (Target::Color(9), true)]),
            false,
        );
        demand.program(Role::Final, &writes(&[4]), false);
        demand.program(Role::Scene, &writes(&[200]), false);
        demand.sampler("gaux4");
        demand.image("colorimg3");

        let set = |targets: &[Target]| targets.iter().copied().collect::<Buffers>();
        assert_eq!(demand.paired, set(&[Target::Color(0), Target::Color(9)]));
        assert_eq!(demand.stored, set(&[Target::Color(3)]));
        assert_eq!(
            demand.used,
            set(&[
                Target::Color(0),
                Target::Color(2),
                Target::Color(3),
                Target::Color(7),
                Target::Color(9),
                Target::Shadow(1),
            ])
        );
    }

    #[test]
    fn the_shadow_alias_moves_once_water_shadows_are_sampled() {
        let mut demand = Demand::default();
        assert_eq!(demand.shadow_maps(), [false, false]);
        demand.sampler("shadow");
        assert_eq!(demand.shadow_maps(), [true, false]);
        demand.sampler("watershadow");
        assert_eq!(demand.shadow_maps(), [true, true]);

        let mut opaque_only = Demand::default();
        opaque_only.sampler("shadowtex1");
        assert_eq!(opaque_only.shadow_maps(), [true, true]);
    }

    fn sizes(view: [u32; 2]) -> Sizes {
        Sizes {
            view,
            shadow: 1024,
            max_2d: 4096,
            max_3d: 256,
        }
    }

    fn side_lengths(size: wgpu::Extent3d) -> [u32; 3] {
        [size.width, size.height, size.depth_or_array_layers]
    }

    #[test]
    fn buffer_sizes_follow_the_view_only_when_relative() {
        let size = |view, target, size| side_lengths(sizes(view).target(target, size));
        let color = Target::Color(2);
        let relative = Some(Extent::Relative([0.5, 0.25]));
        let fixed = Some(Extent::Fixed([192, 108, 1]));
        assert_eq!(size([801, 600], color, None), [801, 600, 1]);
        assert_eq!(size([801, 600], color, relative), [400, 150, 1]);
        assert_eq!(size([801, 600], color, fixed), [192, 108, 1]);
        assert_eq!(size([1600, 900], color, relative), [800, 225, 1]);
        assert_eq!(size([1600, 900], color, fixed), [192, 108, 1]);
        assert_eq!(size([1600, 900], Target::Shadow(0), None), [1024, 1024, 1]);
        assert_eq!(size([1, 1], color, relative), [1, 1, 1]);
        let huge = Some(Extent::Fixed([100_000, 0, 1]));
        assert_eq!(size([1, 1], color, huge), [4096, 1, 1]);
    }

    #[test]
    fn image_sizes_have_depth_only_in_three_dimensions() {
        let image = |dimension, size| CustomImage {
            name: "voxels".to_owned(),
            sampler: "voxel_sampler".to_owned(),
            format: Format::R32ui,
            dimension,
            clear: true,
            size,
        };
        let size = |image: CustomImage| side_lengths(sizes([800, 600]).image(&image));
        let volume = image(Dimension::D3, Extent::Fixed([64, 32, 512]));
        let line = image(Dimension::D1, Extent::Fixed([512, 1, 1]));
        let relative = image(Dimension::D2, Extent::Relative([0.5, 1.0]));
        assert_eq!(size(volume), [64, 32, 256]);
        assert_eq!(size(line), [512, 1, 1]);
        assert_eq!(size(relative), [400, 600, 1]);
    }

    #[test]
    fn depth_filters_only_through_comparison() {
        let shadow = ShadowSettings {
            depth_nearest: [false, true],
            depth_mipmaps: [true, false],
            ..Default::default()
        };
        let filter = |index, sampling| {
            let binding = binding(DEPTH_FORMAT, sampling, wgpu::Features::all());
            Filter::new(
                Some(Resource::ShadowDepth(index)),
                binding.sampler,
                &[],
                &shadow,
            )
        };
        let raw = filter(0, Sampling::Float);
        assert!(!raw.linear && !raw.compare && raw.mipmapped);
        let compared = filter(0, Sampling::Compare);
        assert!(compared.linear && compared.compare);
        let nearest = filter(1, Sampling::Compare);
        assert!(!nearest.linear && nearest.compare && !nearest.mipmapped);

        assert_eq!(
            binding(DEPTH_FORMAT, Sampling::Float, wgpu::Features::all()).texture,
            wgpu::TextureSampleType::Float { filterable: false }
        );
    }

    #[test]
    fn colour_filters_follow_the_format_and_the_program() {
        let target = Target::Color(4);
        let filter = |format, features, mipmaps: &[Target]| {
            Filter::new(
                Some(Resource::Target(target)),
                binding(format, Sampling::Float, features).sampler,
                mipmaps,
                &ShadowSettings::default(),
            )
        };
        let none = wgpu::Features::empty();
        let smooth = filter(T::Rgba16Float, none, &[Target::Color(3)]);
        assert!(smooth.linear && !smooth.mipmapped);
        assert!(filter(T::Rgba16Float, none, &[target]).mipmapped);
        assert!(!filter(T::Rgba32Float, none, &[]).linear);
        assert!(filter(T::Rgba32Float, wgpu::Features::FLOAT32_FILTERABLE, &[]).linear);
        assert!(!filter(T::Rgba8Uint, wgpu::Features::all(), &[]).linear);

        for (usage, features) in [
            (Usage::Sample, NORM16),
            (Usage::Blend, NORM16),
            (Usage::Render, NORM16 | wgpu::Features::FLOAT32_FILTERABLE),
        ] {
            let chosen = gpu_format(Format::Rgba16, features, usage);
            assert!(filter(chosen.format, features, &[]).linear, "{usage:?}");
        }
    }

    #[test]
    fn samplers_are_indexed_by_their_filter() {
        for index in 0..Filter::COUNT {
            assert_eq!(Filter::from_index(index).index(), index);
        }
    }

    #[test]
    fn default_clears_depend_on_the_buffer() {
        let fog = [0.2, 0.4, 0.6];
        let defaults = TargetSettings::default();
        let clear = |target| clear_color(target, &defaults, fog);
        assert_eq!(clear(Target::Color(0)), [0.2, 0.4, 0.6, 1.0]);
        assert_eq!(clear(Target::Color(1)), [1.0; 4]);
        assert_eq!(clear(Target::Color(2)), [0.0; 4]);
        assert_eq!(clear(Target::Shadow(1)), [1.0; 4]);
        let chosen = TargetSettings {
            clear_color: Some([0.5; 4]),
            ..defaults
        };
        assert_eq!(clear_color(Target::Color(0), &chosen, fog), [0.5; 4]);
    }

    #[test]
    fn clear_values_suit_the_format() {
        let clear = |color, format| {
            let chosen = gpu_format(format, wgpu::Features::empty(), Usage::Render);
            let wgpu::Color { r, g, b, a } = clear_value(color, chosen);
            [r, g, b, a]
        };
        assert_eq!(clear([0.0; 4], Format::Rgb8), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(clear([0.0; 4], Format::Rgba8), [0.0; 4]);
        let mixed = [1.0, -1.0, 0.0, 0.0];
        assert_eq!(clear(mixed, Format::Rgba8ui), [255.0, 255.0, 0.0, 0.0]);
        assert_eq!(clear(mixed, Format::Rgba8i), [127.0, -128.0, 0.0, 0.0]);
        assert_eq!(
            clear(mixed, Format::Rgba32ui),
            [
                f64::from(0x3f80_0000_u32),
                f64::from(0xbf80_0000_u32),
                0.0,
                0.0
            ]
        );
    }
}
