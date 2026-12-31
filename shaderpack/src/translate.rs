//! Translates pack programs to WGSL.
//!
//! The GLSL is rewritten to version 450 around the host's resources, then goes
//! through glslang, a pass that splits combined samplers, and naga. Rune checks
//! the WGSL on every platform and compiles it to native code on desktop.
//!
//! Host names in rewritten GLSL start with `lp_`: `lp_u_` uniforms, `lp_t_`
//! samplers, `lp_i_` images, `lp_a_` vertex attributes, `lp_v` stage variables,
//! `lp_o` fragment outputs, `lp_c` copies of pack functions for the samplers and
//! images passed to them, `lp_k_` constants with the value the source gives a
//! name that became a uniform or depends on one, and `lp_x_` pack names that
//! GLSL 450 reserves.
//!
//! Every error names the stage and the step that failed: `preprocess`,
//! `rewrite`, `glslang`, `split`, `naga-in`, `naga-validate`, `webgpu`,
//! `wgsl-out` or `rune`. Lines are those of the source text the caller passed.

#[cfg_attr(target_arch = "wasm32", path = "translate/web.rs")]
#[cfg_attr(not(target_arch = "wasm32"), path = "translate/native.rs")]
mod compiler;

use std::any::Any;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

#[cfg(target_arch = "wasm32")]
pub use compiler::install_worker_panic_hook;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::conditional::{self, Macros};
use crate::glsl::{
    self, Interpolation, Item, Kind, Span, Storage, Unit, Variable, matrix_type, vector_type,
};
use crate::options::render_stage;
use crate::types::{
    Access, AlphaTest, BufferSlot, Compare, ComputeModule, Dimension, DrawModules, Format,
    ImageSlot, Layout, PackError, Sampling, Scalar, TextureSlot, UniformField, UniformType,
    WorkGroups,
};

/// The browser device uses WebGPU's default limit; Rune's native backends allow more.
const WEBGPU_STAGE_VARIABLES: usize = 16;
const MAX_STAGE_VARIABLES: usize = if cfg!(target_arch = "wasm32") {
    WEBGPU_STAGE_VARIABLES
} else {
    30
};
/// Draw buffers a fragment shader can write.
const MAX_OUTPUTS: usize = 8;
/// Bounds the vectors one stage variable may split into.
const MAX_LEAVES: usize = 256;
const MAX_UNIFORM_ELEMENTS: u32 = 1024;
/// Bounds the copies of functions with sampler and image parameters in a stage.
const MAX_COPIES: usize = 512;
/// Elements of `gl_TexCoord` and `gl_FragData`.
const BUILTIN_ELEMENTS: u8 = 8;
/// A constant that the host can raise per frame, so it becomes a uniform.
const SHADOW_DISTANCE: &str = "shadowDistance";
/// Functions that Rune's HLSL calls under names that are free in GLSL. A variable
/// of such a name would hide the function.
const HLSL_FUNCTIONS: [&str; 20] = [
    "asfloat",
    "asint",
    "asuint",
    "countbits",
    "ddx",
    "ddx_coarse",
    "ddx_fine",
    "ddy",
    "ddy_coarse",
    "ddy_fine",
    "f16tof32",
    "f32tof16",
    "firstbithigh",
    "firstbitlow",
    "frac",
    "lerp",
    "mad",
    "mul",
    "reversebits",
    "rsqrt",
];

static COMPONENTS: [&str; 4] = ["x", "y", "z", "w"];

/// The renderer that consumes the translated WGSL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Msl,
    Hlsl,
    Spirv,
    #[cfg(target_arch = "wasm32")]
    WebGpu,
}

impl Backend {
    #[cfg(target_arch = "wasm32")]
    pub fn native() -> Self {
        Self::WebGpu
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn native() -> Self {
        if cfg!(target_vendor = "apple") {
            Self::Msl
        } else if cfg!(windows) {
            Self::Hlsl
        } else {
            Self::Spirv
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramKind {
    /// Draws geometry with the host's vertex attributes.
    Scene,
    /// Draws three vertices that cover the view, without vertex buffers.
    FullScreen,
}

pub struct DrawSource<'a> {
    /// Names starting with `shadow` see the light's matrices as built-ins.
    pub name: &'a str,
    pub vertex: &'a str,
    pub fragment: &'a str,
    pub kind: ProgramKind,
    /// The buffer behind each fragment output location. Writes to further
    /// locations are dropped. A location the shader never writes is absent
    /// from the module.
    pub outputs: &'a [u8],
    /// The formats of those buffers, in the same order. Values for wide
    /// normalized formats are quantized here, since the GPU may store them as
    /// floats. Outputs without an entry are written as they are.
    pub formats: &'a [Format],
    pub alpha_test: Option<AlphaTest>,
    /// Whether `shadowtex0` and `shadowtex1` compare. The type a pack declares
    /// decides how its samplers are translated, not this.
    pub hardware_shadows: [bool; 2],
    pub macros: &'a Macros,
    /// The formats of the textures behind images. Those whose declaration has a
    /// format may be absent.
    pub images: &'a BTreeMap<String, Format>,
    /// Whether the 3D texture bound to a sampler clamps to its edges. Asked only
    /// for samplers that become [`Dimension::Slices`].
    pub clamps: &'a dyn Fn(&str) -> bool,
    /// Whether the texture bound to a sampler has mipmaps that are in use. Asked
    /// only for Direct3D, where the other textures are read at level 0.
    pub mipmapped: &'a dyn Fn(&str) -> bool,
}

pub struct ComputeSource<'a> {
    pub name: &'a str,
    pub source: &'a str,
    pub groups: WorkGroups,
    pub macros: &'a Macros,
    /// As in [`DrawSource::images`].
    pub images: &'a BTreeMap<String, Format>,
    /// As in [`DrawSource::clamps`].
    pub clamps: &'a dyn Fn(&str) -> bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
    Compute,
}

impl Stage {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vertex => "vertex",
            Self::Fragment => "fragment",
            Self::Compute => "compute",
        }
    }
}

/// An intermediate text of a translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Artifact {
    /// The pack's GLSL without directives and macros.
    Preprocessed,
    /// The GLSL given to glslang.
    Rewritten,
    Wgsl,
}

/// Receives each artifact as soon as it exists, so also those of a program that
/// fails later.
pub type Trace<'t> = &'t mut dyn FnMut(Stage, Artifact, &str);

pub fn draw(source: &DrawSource<'_>, backend: Backend) -> Result<DrawModules, PackError> {
    translate_draw(source, backend, None)
}

pub fn draw_traced(
    source: &DrawSource<'_>,
    backend: Backend,
    trace: Trace<'_>,
) -> Result<DrawModules, PackError> {
    translate_draw(source, backend, Some(trace))
}

pub fn compute(source: &ComputeSource<'_>, backend: Backend) -> Result<ComputeModule, PackError> {
    translate_compute(source, backend, None)
}

pub fn compute_traced(
    source: &ComputeSource<'_>,
    backend: Backend,
    trace: Trace<'_>,
) -> Result<ComputeModule, PackError> {
    translate_compute(source, backend, Some(trace))
}

/// The output locations a fragment source writes, sorted, as [`draw`] numbers
/// them. `gl_FragColor` counts as location 0.
pub(crate) fn declared_outputs(
    name: &str,
    fragment: &str,
    macros: &Macros,
) -> Result<Vec<u8>, PackError> {
    #[cfg(target_arch = "wasm32")]
    let _program = compiler::Program::enter(name);
    let stage = Stage::Fragment;
    let fail = |message: String| failure(name, stage, "rewrite", &message);
    let filtered = Filtered::new(name, stage, fragment, macros)?;
    let unit = filtered.unit(name, stage, &mut None)?;
    let images = BTreeMap::new();
    let host = Host {
        scene: false,
        light_view: false,
        separate_ao: false,
        slices: false,
        metal: false,
        images: &images,
        clamps: &|_| false,
    };
    let mut rewriter = Rewriter::new(&unit, stage, &host, filtered.version());
    rewriter.run().map_err(fail)?;
    let outputs = rewriter.outputs().map_err(fail)?;
    let mut locations: Vec<u8> = outputs
        .written
        .keys()
        .filter_map(|&location| u8::try_from(location).ok())
        .collect();
    if outputs.broadcast && locations.first() != Some(&0) {
        locations.insert(0, 0);
    }
    Ok(locations)
}

fn failure(name: &str, stage: Stage, step: &str, message: &str) -> PackError {
    PackError::new(name, format!("{} {step}: {message}", stage.name()))
}

fn translate_draw(
    source: &DrawSource<'_>,
    backend: Backend,
    mut trace: Option<Trace<'_>>,
) -> Result<DrawModules, PackError> {
    let name = source.name;
    #[cfg(target_arch = "wasm32")]
    let _program = compiler::Program::enter(name);
    let fail = |stage: Stage| move |message: String| failure(name, stage, "rewrite", &message);
    let vertex_text = Filtered::new(name, Stage::Vertex, source.vertex, source.macros);
    let fragment_text = Filtered::new(name, Stage::Fragment, source.fragment, source.macros);
    let (vertex_text, fragment_text) = (vertex_text?, fragment_text?);
    let vertex_unit = vertex_text.unit(name, Stage::Vertex, &mut trace);
    let fragment_unit = fragment_text.unit(name, Stage::Fragment, &mut trace);
    let (vertex_unit, fragment_unit) = (vertex_unit?, fragment_unit?);

    let host = Host {
        scene: source.kind == ProgramKind::Scene,
        light_view: name.starts_with("shadow"),
        separate_ao: source.macros.contains_key("LP_SEPARATE_AO"),
        slices: backend == Backend::Spirv,
        metal: backend == Backend::Msl,
        images: source.images,
        clamps: source.clamps,
    };
    let mut vertex = Rewriter::new(&vertex_unit, Stage::Vertex, &host, vertex_text.version());
    vertex.run().map_err(fail(Stage::Vertex))?;
    let mut fragment = Rewriter::new(
        &fragment_unit,
        Stage::Fragment,
        &host,
        fragment_text.version(),
    );
    fragment.run().map_err(fail(Stage::Fragment))?;

    let links = Links::new(&vertex, &fragment).map_err(fail(Stage::Fragment))?;
    let outputs = fragment.outputs().map_err(fail(Stage::Fragment))?;
    let mut resources = Resources::default();
    resources
        .merge(&vertex.resources)
        .map_err(fail(Stage::Vertex))?;
    resources
        .merge(&fragment.resources)
        .map_err(fail(Stage::Fragment))?;

    let vertex_main = format!(
        "void main() {{\nlp_init();\nlp_main();\n{}gl_Position = vec4(lp_Position.x, \
         -lp_Position.y, (lp_Position.z + lp_Position.w) * 0.5, lp_Position.w);\n}}",
        links.vertex_writes
    );
    let fragment_main = fragment.fragment_main(source, &links, &outputs);
    let output_count = source.outputs.len().min(MAX_OUTPUTS);
    let fragment_declarations =
        links.fragment_declarations + &outputs.declarations(output_count as u32);

    let vertex_samplers = vertex.resources.sampler_slots(&resources);
    let fragment_samplers = fragment.resources.sampler_slots(&resources);
    let vertex = vertex.finish(&resources, &links.vertex_declarations, &vertex_main);
    let fragment = fragment.finish(&resources, &fragment_declarations, &fragment_main);
    if let Some(trace) = &mut trace {
        trace(Stage::Vertex, Artifact::Rewritten, &vertex.text);
        trace(Stage::Fragment, Artifact::Rewritten, &fragment.text);
    }

    let layout = resources.layout();
    reject_volumes(name, &layout, backend)?;
    let compiler = ProgramCompiler {
        name,
        backend,
        layout: &layout,
        mipmapped: source.mipmapped,
    };
    let vertex = compiler.compile(Stage::Vertex, &vertex, &vertex_samplers, &mut trace);
    let fragment = compiler.compile(Stage::Fragment, &fragment, &fragment_samplers, &mut trace);
    let (vertex, fragment) = (vertex?, fragment?);
    Ok(DrawModules {
        vertex: vertex.source,
        fragment: fragment.source,
        written_outputs: fragment.written_outputs,
        layout,
    })
}

fn translate_compute(
    source: &ComputeSource<'_>,
    backend: Backend,
    mut trace: Option<Trace<'_>>,
) -> Result<ComputeModule, PackError> {
    let (name, stage) = (source.name, Stage::Compute);
    #[cfg(target_arch = "wasm32")]
    let _program = compiler::Program::enter(name);
    let fail = |message: String| failure(name, stage, "rewrite", &message);
    let filtered = Filtered::new(name, stage, source.source, source.macros)?;
    let unit = filtered.unit(name, stage, &mut trace)?;
    let host = Host {
        scene: false,
        light_view: false,
        separate_ao: false,
        slices: backend == Backend::Spirv,
        metal: backend == Backend::Msl,
        images: source.images,
        clamps: source.clamps,
    };
    let mut rewriter = Rewriter::new(&unit, stage, &host, filtered.version());
    rewriter.read_local_size().map_err(fail)?;
    rewriter.run().map_err(fail)?;
    let mut resources = Resources::default();
    resources.merge(&rewriter.resources).map_err(fail)?;

    let local_size = rewriter.local_size;
    let [x, y, z] = local_size;
    let samplers = rewriter.resources.sampler_slots(&resources);
    let text = rewriter.finish(
        &resources,
        &format!("layout(local_size_x = {x}, local_size_y = {y}, local_size_z = {z}) in;"),
        "void main() {\nlp_init();\nlp_main();\n}",
    );
    if let Some(trace) = &mut trace {
        trace(stage, Artifact::Rewritten, &text.text);
    }
    let layout = resources.layout();
    reject_volumes(name, &layout, backend)?;
    let compiled = ProgramCompiler {
        name,
        backend,
        layout: &layout,
        mipmapped: &|_| false,
    }
    .compile(stage, &text, &samplers, &mut trace)?;
    Ok(ComputeModule {
        name: name.to_owned(),
        source: compiled.source,
        layout,
        local_size,
        #[cfg(any(target_arch = "wasm32", test))]
        workgroup_bytes: compiled.workgroup_bytes,
        groups: source.groups,
    })
}

/// Rune's native HLSL and SPIR-V backends cannot write to volumes through slices.
fn reject_volumes(name: &str, layout: &Layout, backend: Backend) -> Result<(), PackError> {
    let mut images = layout.images.iter();
    match images.find(|image| image.dimension == Dimension::D3) {
        Some(image) if matches!(backend, Backend::Hlsl | Backend::Spirv) => Err(PackError::new(
            name,
            format!(
                "rewrite: the 3D image `{}` is only supported on macOS or WebGPU",
                image.name
            ),
        )),
        _ => Ok(()),
    }
}

/// A source without its inactive branches, and the macros it starts with.
struct Filtered {
    macros: Macros,
    text: String,
}

impl Filtered {
    fn new(name: &str, stage: Stage, source: &str, macros: &Macros) -> Result<Self, PackError> {
        let mut macros = macros.clone();
        macros.insert("__VERSION__".to_owned(), glsl::version(source).to_owned());
        let text = conditional::filter(name, source, &macros)
            .map_err(|error| failure(name, stage, "preprocess", &error.message))?;
        Ok(Self { macros, text })
    }

    fn version(&self) -> u32 {
        glsl::version(&self.text).parse().unwrap_or(110)
    }

    fn unit(
        &self,
        name: &str,
        stage: Stage,
        trace: &mut Option<Trace<'_>>,
    ) -> Result<Unit<'_>, PackError> {
        let tokens = glsl::preprocess(&self.text, &self.macros)
            .map_err(|message| failure(name, stage, "preprocess", &message))?;
        if let Some(trace) = trace {
            trace(stage, Artifact::Preprocessed, &glsl::source_text(&tokens));
        }
        Unit::parse(tokens).map_err(|message| failure(name, stage, "rewrite", &message))
    }
}

/// GLSL under construction, with the source line behind each of its lines.
#[derive(Default)]
struct Writer {
    text: String,
    /// 0 for lines the host adds.
    lines: Vec<u32>,
}

impl Writer {
    /// Adds a token, on a new line when the source line changes.
    fn push(&mut self, token: &str, line: u32) {
        if self.lines.last() == Some(&line) {
            self.text.push(' ');
        } else {
            self.start_line(line);
        }
        self.text.push_str(token);
    }

    fn start_line(&mut self, line: u32) {
        if !self.lines.is_empty() {
            self.text.push('\n');
        }
        self.lines.push(line);
    }

    /// Adds whole lines of the host's.
    fn host(&mut self, text: &str) {
        for line in text.lines() {
            self.start_line(0);
            self.text.push_str(line);
        }
    }

    fn append(&mut self, other: &Self) {
        if other.lines.is_empty() {
            return;
        }
        if !self.lines.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(&other.text);
        self.lines.extend_from_slice(&other.lines);
    }

    /// Describes a line, counted from 1, for an error message.
    fn locate(&self, line: usize) -> String {
        let index = line.wrapping_sub(1);
        let code = excerpt(&self.text, index);
        match self.lines.get(index) {
            Some(&source) if source > 0 => format!(" [line {source}: {code}]"),
            _ => format!(" [generated: {code}]"),
        }
    }
}

fn excerpt(text: &str, line: usize) -> String {
    let code = text.lines().nth(line).unwrap_or_default().trim();
    code.chars().take(160).collect()
}

fn wgsl_message(error: rune_wgsl::WgslError, wgsl: &str) -> String {
    match error.span {
        Some(span) if span.line > 0 => {
            let code = excerpt(wgsl, span.line as usize - 1);
            format!("{} [WGSL line {}: {code}]", error.message, span.line)
        }
        _ => error.message,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Uniform {
    name: String,
    ty: UniformType,
    /// Elements of an array.
    count: Option<u32>,
    default: Option<[f32; 4]>,
}

impl Uniform {
    /// The std140 size, alignment and array stride. Three components take up four: Rune loads a
    /// `vec3` from a block as a `packed_float3`, which Metal does not multiply with matrices.
    fn std140(&self) -> (u32, u32, u32) {
        let (size, align) = match self.ty {
            UniformType::Vector(_, width) => {
                let size = 4 * u32::from(width).next_power_of_two();
                (size, size)
            }
            UniformType::Matrix(columns) => (16 * u32::from(columns), 16),
        };
        match self.count {
            None => (size, align, 0),
            Some(count) => {
                let stride = size.next_multiple_of(16);
                (stride * count, 16, stride)
            }
        }
    }

    /// Whether the block member already has the type the pack reads. Others are
    /// copied into a global of that type.
    fn is_plain(&self) -> bool {
        self.count.is_none()
            && !matches!(
                self.ty,
                UniformType::Vector(Scalar::Bool, _)
                    | UniformType::Vector(_, 3)
                    | UniformType::Matrix(2)
            )
    }

    /// The block member. Its layout is the same under std140 and WGSL rules.
    fn member(&self) -> String {
        let name = &self.name;
        match (self.ty, self.count) {
            (UniformType::Vector(scalar, width), None) => {
                let width = width.next_power_of_two();
                format!("{} lp_u_{name};", type_text(stored(scalar), width))
            }
            (UniformType::Vector(scalar, _), Some(count)) => {
                format!("{} lp_u_{name}[{count}];", type_text(stored(scalar), 4))
            }
            (UniformType::Matrix(2), count) => {
                format!("vec4 lp_u_{name}[{}];", 2 * count.unwrap_or(1))
            }
            (UniformType::Matrix(size), None) => format!("mat{size} lp_u_{name};"),
            (UniformType::Matrix(size), Some(count)) => {
                format!("mat{size} lp_u_{name}[{count}];")
            }
        }
    }

    /// Fills the global that stands for a uniform that is not plain.
    fn copy(&self) -> String {
        let member = format!("lp_u_{}", self.name);
        let value = match (self.ty, self.count) {
            (UniformType::Matrix(2), None) => format!("mat2({member}[0].xy, {member}[1].xy)"),
            (UniformType::Matrix(2), Some(_)) => {
                format!("mat2({member}[2 * i].xy, {member}[2 * i + 1].xy)")
            }
            (UniformType::Matrix(_), _) => format!("{member}[i]"),
            (UniformType::Vector(scalar, width), count) => {
                let value = match count {
                    None if width == 3 => format!("{member}.xyz"),
                    None => member,
                    Some(_) => {
                        let swizzle = [".x", ".xy", ".xyz", ""][usize::from(width) - 1];
                        format!("{member}[i]{swizzle}")
                    }
                };
                match (scalar, width) {
                    (Scalar::Bool, 1) => format!("({value} != 0u)"),
                    (Scalar::Bool, _) => format!("notEqual({value}, uvec{width}(0u))"),
                    _ => value,
                }
            }
        };
        let name = safe(&self.name);
        match self.count {
            None => format!("{name} = {value};\n"),
            Some(count) => {
                format!("for (int i = 0; i < {count}; i++) {name}[i] = {value};\n")
            }
        }
    }
}

/// Booleans have no layout, so blocks hold them as unsigned integers.
fn stored(scalar: Scalar) -> Scalar {
    match scalar {
        Scalar::Bool => Scalar::Uint,
        other => other,
    }
}

fn type_text(scalar: Scalar, width: u8) -> String {
    let (single, prefix) = match scalar {
        Scalar::Float => ("float", ""),
        Scalar::Int => ("int", "i"),
        Scalar::Uint => ("uint", "u"),
        Scalar::Bool => ("bool", "b"),
    };
    if width == 1 {
        single.to_owned()
    } else {
        format!("{prefix}vec{width}")
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Sampler {
    name: String,
    glsl: &'static str,
    dimension: Dimension,
    sampling: Sampling,
    /// Slices end at the first and last one instead of repeating.
    clamps: bool,
}

/// The GLSL type that stands for a sampler type. `slices` turns volumes into
/// arrays.
fn sampler_type(ty: &str, slices: bool) -> Option<(&'static str, Dimension, Sampling)> {
    Some(match ty {
        "sampler1D" | "sampler2D" => ("sampler2D", Dimension::D2, Sampling::Float),
        "sampler3D" if slices => ("sampler2DArray", Dimension::Slices, Sampling::Float),
        "sampler3D" => ("sampler3D", Dimension::D3, Sampling::Float),
        "sampler2DShadow" => ("sampler2DShadow", Dimension::D2, Sampling::Compare),
        "isampler1D" | "isampler2D" => ("isampler2D", Dimension::D2, Sampling::Int),
        "isampler3D" if slices => ("isampler2DArray", Dimension::Slices, Sampling::Int),
        "isampler3D" => ("isampler3D", Dimension::D3, Sampling::Int),
        "usampler1D" | "usampler2D" => ("usampler2D", Dimension::D2, Sampling::Uint),
        "usampler3D" if slices => ("usampler2DArray", Dimension::Slices, Sampling::Uint),
        "usampler3D" => ("usampler3D", Dimension::D3, Sampling::Uint),
        _ => return None,
    })
}

fn image_dimension(ty: &str) -> Option<Dimension> {
    match ty {
        "image2D" | "iimage2D" | "uimage2D" => Some(Dimension::D2),
        "image3D" | "iimage3D" | "uimage3D" => Some(Dimension::D3),
        _ => None,
    }
}

/// How a normalized format stores a number, as GLSL.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Quantization {
    lowest: &'static str,
    /// Steps between 0 and 1.
    steps: &'static str,
}

impl Quantization {
    /// `None` for formats that the GPU stores as they are.
    fn of(format: Format) -> Option<Self> {
        let (lowest, steps) = match format {
            Format::R8Snorm | Format::Rg8Snorm | Format::Rgb8Snorm | Format::Rgba8Snorm => {
                ("-1.0", "127.0")
            }
            Format::R16 | Format::Rg16 | Format::Rgb16 | Format::Rgba16 => ("0.0", "65535.0"),
            Format::R16Snorm | Format::Rg16Snorm | Format::Rgb16Snorm | Format::Rgba16Snorm => {
                ("-1.0", "32767.0")
            }
            _ => return None,
        };
        Some(Self { lowest, steps })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Image {
    name: String,
    glsl: String,
    dimension: Dimension,
    /// `None` when neither the declaration nor the host knows it.
    format: Option<Format>,
    read_only: bool,
    write_only: bool,
    loaded: bool,
    stored: bool,
    quantization: Option<Quantization>,
}

impl Image {
    fn access(&self) -> Access {
        if self.read_only || (!self.write_only && !self.stored) {
            Access::Read
        } else if self.write_only || !self.loaded {
            Access::Write
        } else {
            Access::ReadWrite
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Buffer {
    index: u8,
    read_only: bool,
}

/// What the stages of a program bind.
#[derive(Default)]
struct Resources {
    uniforms: Vec<Uniform>,
    samplers: Vec<Sampler>,
    images: Vec<Image>,
    buffers: Vec<Buffer>,
}

impl Resources {
    /// Adds a stage's resources. The same name must mean the same thing.
    fn merge(&mut self, stage: &Self) -> Result<(), String> {
        for uniform in &stage.uniforms {
            match self.uniforms.iter_mut().find(|u| u.name == uniform.name) {
                None => self.uniforms.push(uniform.clone()),
                Some(known) if (known.ty, known.count) == (uniform.ty, uniform.count) => {
                    known.default = known.default.or(uniform.default);
                }
                Some(_) => {
                    return Err(format!(
                        "uniform `{}` is declared with two types",
                        uniform.name
                    ));
                }
            }
        }
        for sampler in &stage.samplers {
            match self.samplers.iter().find(|s| s.name == sampler.name) {
                None => self.samplers.push(sampler.clone()),
                Some(known) if known == sampler => {}
                Some(_) => {
                    return Err(format!(
                        "sampler `{}` is declared with two types",
                        sampler.name
                    ));
                }
            }
        }
        for image in &stage.images {
            if image.format.is_none() {
                return Err(format!("image `{}` has no format", image.name));
            }
            match self.images.iter_mut().find(|i| i.name == image.name) {
                None => self.images.push(image.clone()),
                Some(known) if known.glsl == image.glsl && known.format == image.format => {
                    known.read_only &= image.read_only;
                    known.write_only &= image.write_only;
                    known.loaded |= image.loaded || image.access() != Access::Write;
                    known.stored |= image.stored || image.access() != Access::Read;
                }
                Some(_) => {
                    return Err(format!("image `{}` is declared with two types", image.name));
                }
            }
        }
        for buffer in &stage.buffers {
            match self.buffers.iter_mut().find(|b| b.index == buffer.index) {
                None => self.buffers.push(buffer.clone()),
                Some(known) => known.read_only &= buffer.read_only,
            }
        }
        Ok(())
    }

    /// This stage's sampler names with their slot in `all`.
    fn sampler_slots(&self, all: &Self) -> Vec<(String, u32)> {
        self.samplers
            .iter()
            .filter_map(|sampler| {
                let slot = all.samplers.iter().position(|s| s.name == sampler.name)?;
                Some((format!("lp_t_{}", sampler.name), slot as u32))
            })
            .collect()
    }

    fn layout(&self) -> Layout {
        let mut end = 0_u32;
        let uniforms = self
            .uniforms
            .iter()
            .map(|uniform| {
                let (size, align, stride) = uniform.std140();
                let offset = end.next_multiple_of(align);
                end = offset + size;
                UniformField {
                    name: uniform.name.clone(),
                    ty: uniform.ty,
                    offset,
                    array: uniform.count.map(|count| (count, stride)),
                    default: uniform.default,
                }
            })
            .collect();
        let textures = self
            .samplers
            .iter()
            .zip(0_u32..)
            .map(|(sampler, slot)| TextureSlot {
                name: sampler.name.clone(),
                binding: 2 * slot,
                dimension: sampler.dimension,
                sampling: sampler.sampling,
            })
            .collect();
        let images: Vec<ImageSlot> = self
            .images
            .iter()
            .zip(0_u32..)
            .filter_map(|(image, binding)| {
                Some(ImageSlot {
                    name: image.name.clone(),
                    binding,
                    dimension: image.dimension,
                    format: image.format?,
                    access: image.access(),
                })
            })
            .collect();
        let buffers = self
            .buffers
            .iter()
            .zip(self.images.len() as u32..)
            .map(|(buffer, binding)| BufferSlot {
                index: buffer.index,
                binding,
                read_only: buffer.read_only,
            })
            .collect();
        Layout {
            uniforms,
            uniform_size: end.next_multiple_of(16),
            textures,
            images,
            buffers,
        }
    }

    /// The uniform block, empty when there are no uniforms.
    fn block(&self) -> String {
        if self.uniforms.is_empty() {
            return String::new();
        }
        let mut text = String::from("layout(std140, set = 0, binding = 0) uniform LpUniforms {\n");
        for uniform in &self.uniforms {
            text.push_str(&uniform.member());
            text.push('\n');
        }
        text.push_str("};");
        text
    }
}

const HOST_FRAME: &str = "layout(std140, set = 0, binding = 1) uniform HostFrame {
vec4 lp_section;
vec4 lp_camera;
};";
const HOST_FRAME_NAMES: [&str; 2] = ["lp_section", "lp_camera"];

const HOST_DRAW: &str = "layout(std140, set = 1, binding = 0) uniform HostDraw {
vec4 lp_origin;
vec4 lp_extent;
ivec4 lp_ids;
vec4 lp_entity_color;
vec4 lp_layer;
};";
const HOST_DRAW_NAMES: [&str; 5] = [
    "lp_origin",
    "lp_extent",
    "lp_ids",
    "lp_entity_color",
    "lp_layer",
];

/// Scene vertex attributes by location.
const ATTRIBUTES: [(&str, &str); 9] = [
    ("vec4", "lp_a_position"),
    ("vec2", "lp_a_uv"),
    ("vec4", "lp_a_normal"),
    ("vec4", "lp_a_color"),
    ("vec4", "lp_a_light"),
    ("vec4", "lp_a_tangent"),
    ("vec2", "lp_a_mid_uv"),
    ("ivec4", "lp_a_mid_block"),
    ("int", "lp_a_id"),
];

/// The layer cut, which matches `outside_section` in the app's `model.wgsl`.
const OUTSIDE: &str = "bool lp_outside(float y, float normal_y) {
if (lp_section.z <= 0.5 || lp_layer.y >= 0.5) return false;
float layer = floor(y + 0.5);
float f = fract(y + 0.5);
if (f < 0.01 || f > 0.99) {
float plane = floor(y) + 0.5;
if (normal_y > 0.5) layer = floor(plane);
else if (normal_y < -0.5) layer = floor(plane) + 1.0;
}
return layer < lp_section.x || layer > lp_section.y;
}";

const MODF: &str = "float lp_modf(float x, out float i) { i = trunc(x); return x - i; }
vec2 lp_modf(vec2 x, out vec2 i) { i = trunc(x); return x - i; }
vec3 lp_modf(vec3 x, out vec3 i) { i = trunc(x); return x - i; }
vec4 lp_modf(vec4 x, out vec4 i) { i = trunc(x); return x - i; }";

const FREXP: &str = "float lp_frexp(float x, out int e) {
e = x == 0.0 ? 0 : int(floor(log2(abs(x)))) + 1;
return x * exp2(-float(e));
}
vec2 lp_frexp(vec2 x, out ivec2 e) {
int a, b;
vec2 m = vec2(lp_frexp(x.x, a), lp_frexp(x.y, b));
e = ivec2(a, b);
return m;
}
vec3 lp_frexp(vec3 x, out ivec3 e) {
int a, b, c;
vec3 m = vec3(lp_frexp(x.x, a), lp_frexp(x.y, b), lp_frexp(x.z, c));
e = ivec3(a, b, c);
return m;
}
vec4 lp_frexp(vec4 x, out ivec4 e) {
int a, b, c, d;
vec4 m = vec4(lp_frexp(x.x, a), lp_frexp(x.y, b), lp_frexp(x.z, c), lp_frexp(x.w, d));
e = ivec4(a, b, c, d);
return m;
}";

const OUTER_PRODUCT: &str =
    "mat2 lp_outerProduct(vec2 c, vec2 r) { return mat2(c * r.x, c * r.y); }
mat2x3 lp_outerProduct(vec3 c, vec2 r) { return mat2x3(c * r.x, c * r.y); }
mat2x4 lp_outerProduct(vec4 c, vec2 r) { return mat2x4(c * r.x, c * r.y); }
mat3x2 lp_outerProduct(vec2 c, vec3 r) { return mat3x2(c * r.x, c * r.y, c * r.z); }
mat3 lp_outerProduct(vec3 c, vec3 r) { return mat3(c * r.x, c * r.y, c * r.z); }
mat3x4 lp_outerProduct(vec4 c, vec3 r) { return mat3x4(c * r.x, c * r.y, c * r.z); }
mat4x2 lp_outerProduct(vec2 c, vec4 r) { return mat4x2(c * r.x, c * r.y, c * r.z, c * r.w); }
mat4x3 lp_outerProduct(vec3 c, vec4 r) { return mat4x3(c * r.x, c * r.y, c * r.z, c * r.w); }
mat4 lp_outerProduct(vec4 c, vec4 r) { return mat4(c * r.x, c * r.y, c * r.z, c * r.w); }";

const CARRY: &str = "uint lp_uaddCarry(uint x, uint y, out uint carry) {
uint sum = x + y;
carry = sum < x ? 1u : 0u;
return sum;
}
uint lp_usubBorrow(uint x, uint y, out uint borrow) {
borrow = x < y ? 1u : 0u;
return x - y;
}
void lp_umulExtended(uint x, uint y, out uint high, out uint low) {
uint xl = x & 0xffffu, xh = x >> 16u, yl = y & 0xffffu, yh = y >> 16u;
uint ll = xl * yl, lh = xl * yh, hl = xh * yl;
uint middle = (ll >> 16u) + (lh & 0xffffu) + (hl & 0xffffu);
high = xh * yh + (lh >> 16u) + (hl >> 16u) + (middle >> 16u);
low = x * y;
}
void lp_imulExtended(int x, int y, out int high, out int low) {
uint h, l;
lp_umulExtended(uint(x), uint(y), h, l);
high = int(h) - (x < 0 ? y : 0) - (y < 0 ? x : 0);
low = int(l);
}";

const QUERY_LOD: &str = "vec2 lp_queryLod(vec2 size, vec2 uv) {
vec2 dx = dFdx(uv * size), dy = dFdy(uv * size);
float lod = 0.5 * log2(max(dot(dx, dx), dot(dy, dy)));
return vec2(max(lod, 0.0), lod);
}";

/// `bitfieldExtract` and `bitfieldInsert` limit the range to the 32 bits, as WGSL does.
macro_rules! bit_functions {
    ($($int:literal $uint:literal),+) => {
        concat!($(
            $int, " lp_bitCount(", $uint, " x) {
x -= (x >> 1) & 0x55555555u;
x = (x & 0x33333333u) + ((x >> 2) & 0x33333333u);
x = (x + (x >> 4)) & 0x0f0f0f0fu;
return ", $int, "((x * 0x01010101u) >> 24);
}
", $int, " lp_bitCount(", $int, " x) { return lp_bitCount(", $uint, "(x)); }
", $uint, " lp_bitfieldReverse(", $uint, " x) {
x = ((x >> 1) & 0x55555555u) | ((x & 0x55555555u) << 1);
x = ((x >> 2) & 0x33333333u) | ((x & 0x33333333u) << 2);
x = ((x >> 4) & 0x0f0f0f0fu) | ((x & 0x0f0f0f0fu) << 4);
x = ((x >> 8) & 0x00ff00ffu) | ((x & 0x00ff00ffu) << 8);
return (x >> 16) | (x << 16);
}
", $int, " lp_bitfieldReverse(", $int, " x) { return ", $int, "(lp_bitfieldReverse(", $uint, "(x))); }
", $int, " lp_findMSB(", $uint, " x) {
x |= x >> 1;
x |= x >> 2;
x |= x >> 4;
x |= x >> 8;
x |= x >> 16;
return lp_bitCount(x) - 1;
}
", $int, " lp_findMSB(", $int, " x) { return lp_findMSB(", $uint, "(x ^ (x >> 31))); }
", $int, " lp_findLSB(", $uint, " x) { return lp_findMSB(x & (~x + 1u)); }
", $int, " lp_findLSB(", $int, " x) { return lp_findLSB(", $uint, "(x)); }
", $uint, " lp_bitfieldExtract(", $uint, " x, int offset, int bits) {
int start = clamp(offset, 0, 32), count = clamp(bits, 0, 32 - start);
if (count == 0) return ", $uint, "(0u);
return (x << (32 - start - count)) >> (32 - count);
}
", $int, " lp_bitfieldExtract(", $int, " x, int offset, int bits) {
int start = clamp(offset, 0, 32), count = clamp(bits, 0, 32 - start);
if (count == 0) return ", $int, "(0);
return (x << (32 - start - count)) >> (32 - count);
}
", $uint, " lp_bitfieldInsert(", $uint, " x, ", $uint, " insert, int offset, int bits) {
int start = clamp(offset, 0, 32), count = clamp(bits, 0, 32 - start);
if (count == 0) return x;
uint mask = (0xffffffffu >> (32 - count)) << start;
return (x & ~mask) | ((insert << start) & mask);
}
", $int, " lp_bitfieldInsert(", $int, " x, ", $int, " insert, int offset, int bits) {
return ", $int, "(lp_bitfieldInsert(", $uint, "(x), ", $uint, "(insert), offset, bits));
}
"),+)
    };
}

const BITS: &str = bit_functions!("int" "uint", "ivec2" "uvec2", "ivec3" "uvec3", "ivec4" "uvec4");

/// Rounds as WGSL defines it.
const PACK: &str = "uint lp_packUnorm2x16(vec2 v) {
uvec2 n = uvec2(floor(clamp(v, 0.0, 1.0) * 65535.0 + 0.5));
return n.x | (n.y << 16);
}
uint lp_packSnorm2x16(vec2 v) {
uvec2 n = uvec2(ivec2(floor(clamp(v, -1.0, 1.0) * 32767.0 + 0.5))) & 0xffffu;
return n.x | (n.y << 16);
}
uint lp_packUnorm4x8(vec4 v) {
uvec4 n = uvec4(floor(clamp(v, 0.0, 1.0) * 255.0 + 0.5));
return n.x | (n.y << 8) | (n.z << 16) | (n.w << 24);
}
uint lp_packSnorm4x8(vec4 v) {
uvec4 n = uvec4(ivec4(floor(clamp(v, -1.0, 1.0) * 127.0 + 0.5))) & 0xffu;
return n.x | (n.y << 8) | (n.z << 16) | (n.w << 24);
}
vec2 lp_unpackUnorm2x16(uint x) { return vec2(x & 0xffffu, x >> 16) / 65535.0; }
vec2 lp_unpackSnorm2x16(uint x) { return max(vec2(ivec2(x << 16, x) >> 16) / 32767.0, -1.0); }
vec4 lp_unpackUnorm4x8(uint x) {
return vec4(uvec4(x, x >> 8, x >> 16, x >> 24) & 0xffu) / 255.0;
}
vec4 lp_unpackSnorm4x8(uint x) {
return max(vec4(ivec4(x << 24, x << 16, x << 8, x) >> 24) / 127.0, -1.0);
}";

/// Rounds to the nearest 16-bit float, and to the even one between two. That takes integers
/// because Rune's `round` for Metal goes away from zero between two.
const PACK_FLOAT: &str = "uint lp_to_f16(float value) {
uint bits = floatBitsToUint(value);
uint sign = (bits >> 16) & 0x8000u, size = bits & 0x7fffffffu;
if (size > 0x7f800000u) return sign | 0x7e00u;
if (size >= 0x47800000u) return sign | 0x7c00u;
if (size < 0x33000000u) return sign;
uint drop = 13u;
if (size < 0x38800000u) {
drop = 126u - (size >> 23);
size = (size & 0x7fffffu) | 0x800000u;
} else {
size -= 0x38000000u;
}
return sign | ((size + (1u << (drop - 1u)) - 1u + ((size >> drop) & 1u)) >> drop);
}
float lp_from_f16(uint bits) {
uint sign = (bits & 0x8000u) << 16, exponent = (bits >> 10) & 31u, fraction = bits & 0x3ffu;
if (exponent == 0u) {
return uintBitsToFloat(sign | floatBitsToUint(float(fraction) / 16777216.0));
}
exponent = exponent == 31u ? 255u : exponent + 112u;
return uintBitsToFloat(sign | (exponent << 23) | (fraction << 13));
}
uint lp_packHalf2x16(vec2 v) { return lp_to_f16(v.x) | (lp_to_f16(v.y) << 16); }
vec2 lp_unpackHalf2x16(uint x) { return vec2(lp_from_f16(x & 0xffffu), lp_from_f16(x >> 16)); }";

const FACE_FORWARD: &str =
    "float lp_faceforward(float n, float i, float r) { return r * i < 0.0 ? n : -n; }
vec2 lp_faceforward(vec2 n, vec2 i, vec2 r) { return dot(r, i) < 0.0 ? n : -n; }
vec3 lp_faceforward(vec3 n, vec3 i, vec3 r) { return dot(r, i) < 0.0 ? n : -n; }
vec4 lp_faceforward(vec4 n, vec4 i, vec4 r) { return dot(r, i) < 0.0 ? n : -n; }";

/// Metal has these only for vectors.
const LENGTH: &str = "float lp_length(float x) { return abs(x); }
float lp_length(vec2 x) { return length(x); }
float lp_length(vec3 x) { return length(x); }
float lp_length(vec4 x) { return length(x); }
float lp_distance(float x, float y) { return abs(x - y); }
float lp_distance(vec2 x, vec2 y) { return distance(x, y); }
float lp_distance(vec3 x, vec3 y) { return distance(x, y); }
float lp_distance(vec4 x, vec4 y) { return distance(x, y); }";

/// Stores like a normalized format, where NaN becomes 0. The test reads bits
/// because Metal's fast math drops comparisons of a value with itself.
const QUANTIZE: &str = "vec4 lp_quantize(vec4 value, float lowest, float steps) {
bvec4 is_nan = greaterThan(floatBitsToUint(value) & 0x7fffffffu, uvec4(0x7f800000u));
vec4 number = mix(value, vec4(0.0), is_nan);
return round(clamp(number, lowest, 1.0) * steps) / steps;
}";

/// Starts the names of the functions that return how many slices a volume has.
const LAYERS: &str = "lp_layers_";

/// The functions that replace lookups in a sampler, because WGSL cannot sample
/// integer textures and a sliced volume is an array. Integers are read at the
/// nearest texel. Slices repeat unless the sampler clamps.
fn lookups(sampler: &Sampler, stage: Stage) -> String {
    let name = &sampler.name;
    let is_sliced = sampler.dimension == Dimension::Slices;
    let (color, is_integer) = match sampler.sampling {
        Sampling::Float | Sampling::Compare => ("vec4", false),
        Sampling::Int => ("ivec4", true),
        Sampling::Uint => ("uvec4", true),
    };
    let mut text = String::new();
    if is_sliced {
        let _ = writeln!(
            text,
            "int {LAYERS}{name}() {{ return 0; }}
ivec3 lp_size_{name}(int lod) {{
return ivec3(textureSize(lp_t_{name}, lod).xy, {LAYERS}{name}());
}}
{color} lp_fetch_{name}(ivec3 p, int lod) {{
return texelFetch(lp_t_{name}, ivec3(p.xy, p.z), lod);
}}"
        );
    }
    if is_integer {
        let (size, fetch) = if is_sliced {
            (format!("lp_size_{name}("), format!("lp_fetch_{name}("))
        } else {
            (
                format!("textureSize(lp_t_{name}, "),
                format!("texelFetch(lp_t_{name}, "),
            )
        };
        let width = if sampler.dimension == Dimension::D2 {
            2
        } else {
            3
        };
        let _ = writeln!(
            text,
            "{color} lp_nearest_{name}(vec{width} uv, int lod) {{
ivec{width} size = {size}lod);
return {fetch}clamp(ivec{width}(floor(uv * vec{width}(size))), ivec{width}(0), size - 1), lod);
}}"
        );
    } else if is_sliced {
        let mut functions = vec![("texture", "", ""), ("textureLod", ", float lod", ", lod")];
        if stage == Stage::Fragment {
            functions.push(("texture", ", float bias", ", bias"));
        }
        let (depth, first, second) = if sampler.clamps {
            (
                "clamp(p.z * layers - 0.5, 0.0, layers - 1.0)",
                "low",
                "min(low + 1.0, layers - 1.0)",
            )
        } else {
            (
                "fract(p.z) * layers - 0.5",
                "mod(low, layers)",
                "mod(low + 1.0, layers)",
            )
        };
        for (function, parameter, argument) in functions {
            let _ = writeln!(
                text,
                "vec4 lp_{function}_{name}(vec3 p{parameter}) {{
float layers = float({LAYERS}{name}());
float z = {depth};
float low = floor(z);
vec4 a = {function}(lp_t_{name}, vec3(p.xy, {first}){argument});
vec4 b = {function}(lp_t_{name}, vec3(p.xy, {second}){argument});
return mix(a, b, z - low);
}}"
            );
        }
    }
    text
}

/// Functions naga cannot read or write, with their replacements.
const REPLACED: [(&str, &str, &str); 7] = [
    ("modf", "lp_modf", MODF),
    ("frexp", "lp_frexp", FREXP),
    ("outerProduct", "lp_outerProduct", OUTER_PRODUCT),
    ("uaddCarry", "lp_uaddCarry", CARRY),
    ("usubBorrow", "lp_usubBorrow", CARRY),
    ("umulExtended", "lp_umulExtended", CARRY),
    ("imulExtended", "lp_imulExtended", CARRY),
];

/// Functions that Rune writes into Metal code as WGSL names them, where Metal lacks the name or
/// an overload. Apple's compiler is the first to notice. Without a helper, the replacement is
/// built in.
const REPLACED_FOR_METAL: [(&str, &str, &str); 25] = [
    ("length", "lp_length", LENGTH),
    ("distance", "lp_distance", LENGTH),
    ("bitCount", "lp_bitCount", BITS),
    ("bitfieldExtract", "lp_bitfieldExtract", BITS),
    ("bitfieldInsert", "lp_bitfieldInsert", BITS),
    ("bitfieldReverse", "lp_bitfieldReverse", BITS),
    ("findLSB", "lp_findLSB", BITS),
    ("findMSB", "lp_findMSB", BITS),
    ("packUnorm2x16", "lp_packUnorm2x16", PACK),
    ("packSnorm2x16", "lp_packSnorm2x16", PACK),
    ("packUnorm4x8", "lp_packUnorm4x8", PACK),
    ("packSnorm4x8", "lp_packSnorm4x8", PACK),
    ("unpackUnorm2x16", "lp_unpackUnorm2x16", PACK),
    ("unpackSnorm2x16", "lp_unpackSnorm2x16", PACK),
    ("unpackUnorm4x8", "lp_unpackUnorm4x8", PACK),
    ("unpackSnorm4x8", "lp_unpackSnorm4x8", PACK),
    ("packHalf2x16", "lp_packHalf2x16", PACK_FLOAT),
    ("unpackHalf2x16", "lp_unpackHalf2x16", PACK_FLOAT),
    ("faceforward", "lp_faceforward", FACE_FORWARD),
    ("dFdxFine", "dFdx", ""),
    ("dFdyFine", "dFdy", ""),
    ("fwidthFine", "fwidth", ""),
    ("dFdxCoarse", "dFdx", ""),
    ("dFdyCoarse", "dFdy", ""),
    ("fwidthCoarse", "fwidth", ""),
];

/// Names that Iris declares in scene programs, with their types.
const IMPLICIT: [(&str, &str); 14] = [
    ("mc_chunkFade", "float"),
    ("modelViewMatrix", "mat4"),
    ("modelViewMatrixInverse", "mat4"),
    ("projectionMatrix", "mat4"),
    ("projectionMatrixInverse", "mat4"),
    ("normalMatrix", "mat3"),
    ("textureMatrix", "mat4"),
    ("chunkOffset", "vec3"),
    ("vaPosition", "vec3"),
    ("vaColor", "vec4"),
    ("vaNormal", "vec3"),
    ("vaUV0", "vec2"),
    ("vaUV1", "ivec2"),
    ("vaUV2", "ivec2"),
];

/// Built-in names behind `gl_` that become `lp_` globals.
const BUILTINS: [&str; 46] = [
    "Vertex",
    "Normal",
    "Color",
    "SecondaryColor",
    "MultiTexCoord0",
    "MultiTexCoord1",
    "MultiTexCoord2",
    "MultiTexCoord3",
    "MultiTexCoord4",
    "MultiTexCoord5",
    "MultiTexCoord6",
    "MultiTexCoord7",
    "TextureMatrix",
    "ModelViewMatrix",
    "ModelViewMatrixInverse",
    "ModelViewMatrixTranspose",
    "ModelViewMatrixInverseTranspose",
    "ProjectionMatrix",
    "ProjectionMatrixInverse",
    "ProjectionMatrixTranspose",
    "ProjectionMatrixInverseTranspose",
    "ModelViewProjectionMatrix",
    "ModelViewProjectionMatrixInverse",
    "ModelViewProjectionMatrixTranspose",
    "ModelViewProjectionMatrixInverseTranspose",
    "NormalMatrix",
    "Position",
    "PointSize",
    "ClipVertex",
    "ClipDistance",
    "CullDistance",
    "FrontColor",
    "BackColor",
    "FrontSecondaryColor",
    "BackSecondaryColor",
    "TexCoord",
    "FogFragCoord",
    "Fog",
    "FragColor",
    "FragData",
    "PointCoord",
    "PrimitiveID",
    "SampleID",
    "Layer",
    "ViewportIndex",
    "HelperInvocation",
];

/// The corner of a triangle that covers the view, whose visible part is 0..1.
const CORNER: &str = "vec2(float((gl_VertexIndex & 1) * 2), float(gl_VertexIndex & 2))";
const CORNER_TO_CLIP: &str =
    "mat4(2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, -1.0, 0.0, 1.0)";
const CLIP_TO_CORNER: &str =
    "mat4(0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.5, 0.5, 0.0, 1.0)";
/// Light coordinates of 0..240 to the centres of a 16 texel light map.
const LIGHT_MATRIX: &str = "mat4(0.00390625, 0.0, 0.0, 0.0, 0.0, 0.00390625, 0.0, 0.0, \
     0.0, 0.0, 0.00390625, 0.0, 0.03125, 0.03125, 0.03125, 1.0)";

/// Renames what GLSL 450 for Vulkan reserves and older GLSL leaves to the pack.
fn safe(name: &str) -> Cow<'_, str> {
    let reserved = is_qualifier(name)
        || matches!(
            name,
            "common"
                | "partition"
                | "active"
                | "asm"
                | "class"
                | "union"
                | "enum"
                | "typedef"
                | "template"
                | "this"
                | "goto"
                | "public"
                | "static"
                | "extern"
                | "external"
                | "interface"
                | "long"
                | "short"
                | "half"
                | "fixed"
                | "unsigned"
                | "input"
                | "output"
                | "filter"
                | "sizeof"
                | "cast"
                | "namespace"
                | "using"
                | "inline"
                | "noinline"
                | "superp"
                | "resource"
                | "packed"
                | "sampler"
                | "samplerShadow"
                | "texture"
                | "textureLod"
                | "textureProj"
                | "textureGrad"
                | "textureSize"
                | "texelFetch"
                | "texture1D"
                | "texture2D"
                | "texture3D"
                | "textureCube"
                | "texture2DRect"
                | "texture1DArray"
                | "texture2DArray"
                | "textureCubeArray"
                | "textureBuffer"
                | "texture2DMS"
                | "texture2DMSArray"
                | "itexture2D"
                | "itexture3D"
                | "utexture2D"
                | "utexture3D"
                | "subpassInput"
                | "subpassInputMS"
        );
    if reserved {
        format!("lp_x_{name}").into()
    } else {
        name.into()
    }
}

/// Words that qualify a declaration in GLSL 450 but may be names before it.
fn is_qualifier(name: &str) -> bool {
    matches!(
        name,
        "sample"
            | "patch"
            | "precise"
            | "smooth"
            | "flat"
            | "centroid"
            | "noperspective"
            | "invariant"
            | "buffer"
            | "shared"
            | "coherent"
            | "volatile"
            | "restrict"
            | "readonly"
            | "writeonly"
            | "subroutine"
    )
}

/// The version that made `name` a built-in function, when that is after 120.
fn builtin_since(name: &str) -> Option<u32> {
    Some(match name {
        "round" | "roundEven" | "trunc" | "isnan" | "isinf" | "sinh" | "cosh" | "tanh"
        | "asinh" | "acosh" | "atanh" | "modf" => 130,
        "inverse" => 140,
        "determinant" => 150,
        "floatBitsToInt" | "floatBitsToUint" | "intBitsToFloat" | "uintBitsToFloat" => 330,
        "fma" | "frexp" | "ldexp" | "bitCount" | "bitfieldExtract" | "bitfieldInsert"
        | "bitfieldReverse" | "findLSB" | "findMSB" | "uaddCarry" | "usubBorrow"
        | "umulExtended" | "imulExtended" | "packUnorm4x8" | "packSnorm4x8" | "unpackUnorm4x8"
        | "unpackSnorm4x8" | "packUnorm2x16" | "unpackUnorm2x16" => 400,
        "packSnorm2x16" | "unpackSnorm2x16" | "packHalf2x16" | "unpackHalf2x16" => 420,
        _ => return None,
    })
}

/// Functions glslang evaluates when their arguments are constant.
fn folds(name: &str) -> bool {
    matches!(
        name,
        "radians"
            | "degrees"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "exp"
            | "log"
            | "exp2"
            | "log2"
            | "sqrt"
            | "inversesqrt"
            | "abs"
            | "sign"
            | "floor"
            | "ceil"
            | "fract"
            | "length"
            | "normalize"
            | "distance"
            | "dot"
            | "cross"
            | "min"
            | "max"
            | "mix"
            | "mod"
            | "pow"
            | "clamp"
            | "step"
            | "smoothstep"
            | "reflect"
            | "refract"
    )
}

/// A texture function in its GLSL 450 spelling.
struct TextureFunction {
    target: String,
    line: bool,
    /// Returns the comparison as a colour.
    shadow: bool,
}

impl TextureFunction {
    fn parse(name: &str) -> Option<Self> {
        const MODERN: [&str; 18] = [
            "texture",
            "textureLod",
            "textureProj",
            "textureProjLod",
            "textureGrad",
            "textureProjGrad",
            "textureOffset",
            "textureLodOffset",
            "textureProjOffset",
            "textureProjLodOffset",
            "textureGradOffset",
            "textureSize",
            "textureGather",
            "textureGatherOffset",
            "textureQueryLod",
            "textureQueryLOD",
            "texelFetch",
            "texelFetchOffset",
        ];
        const SUFFIXES: [&str; 11] = [
            "",
            "Lod",
            "Proj",
            "ProjLod",
            "Grad",
            "ProjGrad",
            "Offset",
            "LodOffset",
            "ProjOffset",
            "ProjLodOffset",
            "GradOffset",
        ];
        /// Old prefix, new prefix, one-dimensional, comparing.
        const FAMILIES: [(&str, &str, bool, bool); 14] = [
            ("texture2DRect", "texture", false, false),
            ("texture1D", "texture", true, false),
            ("texture2D", "texture", false, false),
            ("texture3D", "texture", false, false),
            ("textureCube", "texture", false, false),
            ("shadow2DRect", "texture", false, true),
            ("shadow1D", "texture", true, true),
            ("shadow2D", "texture", false, true),
            ("texelFetch1D", "texelFetch", true, false),
            ("texelFetch2D", "texelFetch", false, false),
            ("texelFetch3D", "texelFetch", false, false),
            ("textureSize1D", "textureSize", true, false),
            ("textureSize2D", "textureSize", false, false),
            ("textureSize3D", "textureSize", false, false),
        ];
        if MODERN.contains(&name) {
            return Some(Self {
                target: name.to_owned(),
                line: false,
                shadow: false,
            });
        }
        let base = name
            .strip_suffix("EXT")
            .or(name.strip_suffix("ARB"))
            .unwrap_or(name);
        FAMILIES.iter().find_map(|&(old, new, line, shadow)| {
            let suffix = base.strip_prefix(old)?;
            SUFFIXES.contains(&suffix).then(|| Self {
                target: format!("{new}{suffix}"),
                line,
                shadow,
            })
        })
    }
}

/// A piece of a rewritten call.
enum Piece<'p> {
    Text(&'p str),
    Code(Span),
}

/// What the program runs in.
struct Host<'h> {
    scene: bool,
    /// Built-in matrices are the light's.
    light_view: bool,
    separate_ao: bool,
    /// Volumes are bound as arrays with one layer per slice.
    slices: bool,
    /// Functions of [`REPLACED_FOR_METAL`] are replaced.
    metal: bool,
    images: &'h BTreeMap<String, Format>,
    clamps: &'h dyn Fn(&str) -> bool,
}

/// A function with sampler or image parameters. naga loses how those are used
/// between functions, so every set of arguments gets a copy without them.
struct Overload<'u> {
    /// The `(` of the parameters.
    open: usize,
    parameters: Vec<Parameter<'u>>,
    body: Option<Span>,
}

struct Parameter<'u> {
    span: Span,
    /// The type and name of a sampler or image.
    opaque: Option<(&'u str, &'u str)>,
}

impl<'u> Overload<'u> {
    /// `None` for a function without such parameters.
    fn new(unit: &'u Unit<'_>, header: &Span, body: Option<&Span>) -> Result<Option<Self>, String> {
        let open = header
            .clone()
            .find(|&index| unit.text(index) == "(")
            .unwrap_or(header.start);
        let parameters: Vec<_> = unit
            .parts(open + 1..unit.closing(open)?)
            .into_iter()
            .map(|span| {
                let ty = span.clone().find(|&index| {
                    let ty = unit.text(index);
                    sampler_type(ty, false).is_some() || image_dimension(ty).is_some()
                });
                Parameter {
                    span,
                    opaque: ty.map(|index| (unit.text(index), unit.text(index + 1))),
                }
            })
            .collect();
        let is_opaque = parameters
            .iter()
            .any(|parameter| parameter.opaque.is_some());
        Ok(is_opaque.then(|| Self {
            open,
            parameters,
            body: body.cloned(),
        }))
    }

    /// Pairs the names of the sampler and image parameters with `globals`.
    fn names(&self, globals: &[&'u str]) -> Vec<(&'u str, &'u str)> {
        self.parameters
            .iter()
            .filter_map(|parameter| Some(parameter.opaque?.1))
            .zip(globals.iter().copied())
            .collect()
    }
}

/// A call to a copy of a function.
struct CopyCall<'u> {
    overload: Rc<Overload<'u>>,
    /// The copy's index in [`Rewriter::combinations`].
    index: usize,
    arguments: Vec<Span>,
}

/// One vector of a stage variable.
struct Leaf {
    /// The expression that reads or writes it.
    target: String,
    scalar: Scalar,
    width: u8,
    interpolation: Option<Interpolation>,
}

impl Leaf {
    fn new(target: impl Into<String>, scalar: Scalar, width: u8) -> Self {
        Self {
            target: target.into(),
            scalar,
            width,
            interpolation: None,
        }
    }

    fn components(&self) -> impl Iterator<Item = String> {
        let names = &COMPONENTS[..usize::from(self.width)];
        names.iter().map(move |component| {
            if self.width == 1 {
                self.target.clone()
            } else {
                format!("{}.{component}", self.target)
            }
        })
    }
}

/// What a fragment shader reads from the vertex shader.
enum Key<'u> {
    Named(&'u str),
    Builtin(&'static str, u8),
    /// The pack ID of the vertex.
    Id,
    /// The height and vertical normal that decide the layer cut.
    Cut,
}

struct Read<'u> {
    key: Key<'u>,
    leaves: Vec<Leaf>,
}

/// A constant declared in a function.
struct Local<'u> {
    name: &'u str,
    /// It depends on [`SHADOW_DISTANCE`], and `lp_k_<name>` is its constant twin.
    is_pinned: bool,
}

/// Rewrites one stage.
struct Rewriter<'u, 'a> {
    unit: &'u Unit<'a>,
    stage: Stage,
    host: &'u Host<'u>,
    version: u32,
    local_size: [u32; 3],
    /// May list a uniform twice: once by the pack and once for a built-in.
    resources: Resources,
    /// Uniforms, samplers and images whose host name replaces theirs.
    renames: FxHashMap<&'u str, String>,
    functions: FxHashSet<&'u str>,
    structs: FxHashSet<&'u str>,
    /// Global constants glslang can evaluate.
    constants: FxHashSet<&'u str>,
    /// The default of [`SHADOW_DISTANCE`] until code reads the uniform.
    distance: Option<f32>,
    /// Global constants that depend on [`SHADOW_DISTANCE`]. They are variables,
    /// with a twin `lp_k_<name>` that keeps the value the source gives them.
    pinned: FxHashSet<&'u str>,
    /// Constants of the function at hand, tracked once anything is pinned.
    locals: Vec<Local<'u>>,
    /// How many `locals` there were at the start of each open scope.
    scopes: Vec<usize>,
    /// Whether pinned names stand for their constant twins, as in array sizes.
    fixed: bool,
    /// Interface variables seen, since GL allows declaring them twice.
    declared: FxHashSet<&'u str>,
    /// Global samplers and images with the types the pack gives them.
    opaque: FxHashMap<&'u str, &'u str>,
    overloads: FxHashMap<&'u str, Vec<Rc<Overload<'u>>>>,
    /// Distinct lists of globals passed to overloads. The index names the copies.
    combinations: Vec<Vec<&'u str>>,
    /// The combinations an overload needs copies for, by [`Overload::open`].
    copies: FxHashMap<usize, Vec<usize>>,
    /// Sampler and image parameters of the copy at hand with their globals.
    bound: Vec<(&'u str, &'u str)>,
    builtins: BTreeSet<&'static str>,
    helpers: BTreeSet<&'static str>,
    fog: BTreeSet<&'u str>,
    /// Used elements of `gl_TexCoord` and `gl_FragData`.
    coordinates: BTreeSet<u8>,
    data: BTreeSet<u8>,
    varyings: Vec<&'u Variable<'a>>,
    results: Vec<&'u Variable<'a>>,
    reads_id: bool,
    writes_depth: bool,
    /// Declarations of host globals.
    globals: String,
    /// Fills host globals before anything of the pack's runs.
    prologue: String,
    body: Writer,
    /// Global initialisers that are not constant.
    init: Writer,
}

impl<'u, 'a> Rewriter<'u, 'a> {
    fn new(unit: &'u Unit<'a>, stage: Stage, host: &'u Host<'u>, version: u32) -> Self {
        Self {
            unit,
            stage,
            host,
            version,
            local_size: [1; 3],
            resources: Resources::default(),
            renames: FxHashMap::default(),
            functions: FxHashSet::default(),
            structs: FxHashSet::default(),
            constants: FxHashSet::default(),
            distance: None,
            pinned: FxHashSet::default(),
            locals: Vec::new(),
            scopes: Vec::new(),
            fixed: false,
            declared: FxHashSet::default(),
            opaque: FxHashMap::default(),
            overloads: FxHashMap::default(),
            combinations: Vec::new(),
            copies: FxHashMap::default(),
            bound: Vec::new(),
            builtins: BTreeSet::new(),
            helpers: BTreeSet::new(),
            fog: BTreeSet::new(),
            coordinates: BTreeSet::new(),
            data: BTreeSet::new(),
            varyings: Vec::new(),
            results: Vec::new(),
            reads_id: false,
            writes_depth: false,
            globals: String::new(),
            prologue: String::new(),
            body: Writer::default(),
            init: Writer::default(),
        }
    }

    fn read_local_size(&mut self) -> Result<(), String> {
        let mut found = false;
        for (name, value) in &self.unit.input_layout {
            let axis = match name.as_ref() {
                "local_size_x" => 0,
                "local_size_y" => 1,
                "local_size_z" => 2,
                _ => continue,
            };
            let value = value.clone().unwrap_or_default();
            self.local_size[axis] = self.unit.integer(value)?.max(1);
            found = true;
        }
        if found {
            Ok(())
        } else {
            Err("the shader declares no local size".to_owned())
        }
    }

    /// Rewrites everything `main` can reach.
    fn run(&mut self) -> Result<(), String> {
        let unit = self.unit;
        let live = unit.reachable()?;
        let items: Vec<&'u Item<'a>> = unit
            .items
            .iter()
            .zip(&live)
            .filter_map(|(item, &live)| live.then_some(item))
            .collect();
        for &item in &items {
            match item {
                Item::Function { name, .. } => {
                    self.functions.insert(name);
                }
                Item::Struct { name, .. } => {
                    self.structs.insert(name);
                }
                _ => {}
            }
        }
        if self.stage == Stage::Vertex {
            self.builtins.insert("Position");
        }
        for &item in &items {
            if let Item::Variable(variable) = item
                && variable.qualifiers.storage == Storage::Uniform
            {
                self.uniform(variable)?;
            }
        }
        self.declared.clear();
        if self.host.scene {
            self.declare_implicit(&items);
        }
        self.find_copies(&items)?;

        let mut body = Writer::default();
        let mut init = Writer::default();
        for &item in &items {
            self.item(item, &mut body, &mut init)?;
        }
        self.body = body;
        self.init = init;
        for name in std::mem::take(&mut self.builtins) {
            self.define_builtin(name);
            self.builtins.insert(name);
        }
        Ok(())
    }

    /// Declares the names of [`IMPLICIT`] that live code uses and the pack does
    /// not declare.
    fn declare_implicit(&mut self, items: &[&'u Item<'a>]) {
        let unit = self.unit;
        let mut used: FxHashSet<&str> = FxHashSet::default();
        for &item in items {
            let code = match item {
                Item::Function { body, .. } => body,
                Item::Variable(variable) => &variable.init,
                Item::Struct { .. } | Item::Block { .. } => continue,
            };
            let indices = code.iter().cloned().flatten();
            used.extend(indices.map(|index| unit.text(index)));
        }
        for (name, ty) in IMPLICIT {
            let is_declared = unit
                .items
                .iter()
                .any(|item| matches!(item, Item::Variable(variable) if variable.name == name));
            if is_declared || !used.contains(name) {
                continue;
            }
            let value = if self.stage == Stage::Vertex {
                self.attribute(name)
            } else {
                self.host_value(name)
            };
            if let Some(value) = value.and_then(|(value, width)| cast(ty, &value, width)) {
                let _ = writeln!(self.globals, "{ty} {name};");
                let _ = writeln!(self.prologue, "{name} = {value};");
            }
        }
    }

    /// Finds the copies that live functions with sampler or image parameters
    /// need, starting from the code outside of such functions.
    fn find_copies(&mut self, items: &[&'u Item<'a>]) -> Result<(), String> {
        let unit = self.unit;
        let mut queue = Vec::new();
        for &item in items {
            match item {
                Item::Function { name, header, body } => {
                    match Overload::new(unit, header, body.as_ref())? {
                        Some(overload) => {
                            let overloads = self.overloads.entry(name).or_default();
                            overloads.push(Rc::new(overload));
                        }
                        None => queue.extend(body.clone().map(|body| (body, Vec::new()))),
                    }
                }
                Item::Variable(variable) => {
                    queue.extend(variable.init.clone().map(|init| (init, Vec::new())));
                }
                Item::Struct { .. } | Item::Block { .. } => {}
            }
        }
        let mut count = 0;
        while let Some((span, bound)) = queue.pop() {
            self.bound = bound;
            for at in span {
                if unit.text(at + 1) != "(" || (at > 0 && unit.tokens[at - 1].is(".")) {
                    continue;
                }
                let Some(overloads) = self.overloads.get(unit.text(at)) else {
                    continue;
                };
                let arguments = unit.parts(at + 2..unit.closing(at + 1)?);
                for overload in overloads {
                    let Some(globals) = self.bind(overload, &arguments) else {
                        continue;
                    };
                    let known = self.combinations.iter().position(|known| *known == globals);
                    let index = known.unwrap_or(self.combinations.len());
                    if known.is_none() {
                        self.combinations.push(globals);
                    }
                    let copies = self.copies.entry(overload.open).or_default();
                    if copies.contains(&index) {
                        continue;
                    }
                    copies.push(index);
                    count += 1;
                    if count > MAX_COPIES {
                        return Err(format!(
                            "line {}: functions get more than {MAX_COPIES} different sets of \
                             samplers",
                            unit.tokens[at].line
                        ));
                    }
                    if let Some(body) = &overload.body {
                        let bound = overload.names(&self.combinations[index]);
                        queue.push((body.clone(), bound));
                    }
                }
            }
        }
        self.bound.clear();
        Ok(())
    }

    /// The global sampler or image that `name` stands for, and its type.
    fn global(&self, name: &str) -> Option<(&'u str, &'u str)> {
        let bound = self.bound.iter().find(|(parameter, _)| *parameter == name);
        let name = bound.map_or(name, |(_, global)| *global);
        let (name, ty) = self.opaque.get_key_value(name)?;
        Some((*name, *ty))
    }

    /// The globals a call passes for the sampler and image parameters of an
    /// overload. `None` when the call is to another overload.
    fn bind(&self, overload: &Overload<'u>, arguments: &[Span]) -> Option<Vec<&'u str>> {
        if arguments.len() != overload.parameters.len() {
            return None;
        }
        overload
            .parameters
            .iter()
            .zip(arguments)
            .filter_map(|(parameter, argument)| Some((parameter.opaque?.0, argument)))
            .map(|(wanted, argument)| {
                let (name, ty) = self.global(self.unit.text(argument.start))?;
                (argument.len() == 1 && ty == wanted).then_some(name)
            })
            .collect()
    }

    /// The copy that the call at `at` is to. `None` for a function without
    /// sampler and image parameters.
    fn copy_call(&self, at: usize) -> Result<Option<CopyCall<'u>>, String> {
        let Some(overloads) = self.overloads.get(self.unit.text(at)) else {
            return Ok(None);
        };
        let arguments = self.unit.parts(at + 2..self.unit.closing(at + 1)?);
        let copy = overloads.iter().find_map(|overload| {
            let globals = self.bind(overload, &arguments)?;
            let index = self
                .combinations
                .iter()
                .position(|known| *known == globals)?;
            Some((Rc::clone(overload), index))
        });
        Ok(copy.map(|(overload, index)| CopyCall {
            overload,
            index,
            arguments,
        }))
    }

    fn uniform(&mut self, variable: &'u Variable<'a>) -> Result<(), String> {
        let name: &'u str = &variable.name;
        let ty: &'u str = &variable.ty;
        let line = variable.line;
        if !self.declared.insert(name) {
            return Ok(());
        }
        let unsupported =
            || format!("line {line}: uniform `{name}` has the unsupported type `{ty}`");
        if let Some((value, width)) = self.host_value(name) {
            let value = cast(ty, &value, width).ok_or_else(unsupported)?;
            let _ = writeln!(self.prologue, "{} = {value};", safe(name));
            return Ok(());
        }
        if let Some((glsl, dimension, sampling)) = sampler_type(ty, self.host.slices) {
            if !variable.dims.is_empty() {
                return Err(format!(
                    "line {line}: sampler array `{name}` is not supported"
                ));
            }
            self.opaque.insert(name, ty);
            self.renames.insert(name, format!("lp_t_{name}"));
            self.resources.samplers.push(Sampler {
                name: name.to_owned(),
                glsl,
                dimension,
                sampling,
                clamps: dimension == Dimension::Slices && (self.host.clamps)(name),
            });
            return Ok(());
        }
        if let Some(dimension) = image_dimension(ty) {
            let qualifiers = &variable.qualifiers;
            let declared = qualifiers
                .layout
                .iter()
                .find_map(|(entry, value)| value.is_none().then(|| Format::parse(entry)).flatten());
            let actual = self.host.images.get(name).copied();
            let format = declared.or(actual).map(Format::storage);
            let is_float = ty.starts_with("image");
            let quantized = actual.or(declared).filter(|_| is_float);
            self.opaque.insert(name, ty);
            self.renames.insert(name, format!("lp_i_{name}"));
            self.resources.images.push(Image {
                name: name.to_owned(),
                glsl: ty.to_owned(),
                dimension,
                format,
                read_only: qualifiers.read_only,
                write_only: qualifiers.write_only,
                loaded: false,
                stored: false,
                quantization: quantized.and_then(Quantization::of),
            });
            return Ok(());
        }

        let kind = match (vector_type(ty), matrix_type(ty)) {
            (Some((scalar, width)), _) => UniformType::Vector(scalar, width),
            (_, Some((columns, rows))) if columns == rows => UniformType::Matrix(columns),
            _ => return Err(unsupported()),
        };
        let count = match variable.dims.as_slice() {
            [] => None,
            [size] => Some(
                Some(self.unit.integer(size.clone())?)
                    .filter(|count| (1..=MAX_UNIFORM_ELEMENTS).contains(count))
                    .ok_or_else(|| {
                        format!("line {line}: uniform `{name}` has too many elements")
                    })?,
            ),
            _ => return Err(unsupported()),
        };
        let default = match (&variable.init, kind) {
            (None, _) => None,
            (Some(init), UniformType::Vector(scalar, width)) if count.is_none() => {
                let value = self
                    .unit
                    .constant(init.clone())
                    .and_then(|value| value.convert(scalar, width))
                    .ok_or_else(|| {
                        format!("line {line}: the initialiser of uniform `{name}` is not constant")
                    })?;
                let mut default = [0.0; 4];
                for (slot, value) in default.iter_mut().zip(value.values).take(width.into()) {
                    *slot = value as f32;
                }
                Some(default)
            }
            (Some(_), _) => {
                return Err(format!(
                    "line {line}: the initialiser of uniform `{name}` is not a scalar or vector"
                ));
            }
        };
        let uniform = Uniform {
            name: name.to_owned(),
            ty: kind,
            count,
            default,
        };
        if uniform.is_plain() {
            self.renames.insert(name, format!("lp_u_{name}"));
        } else {
            self.prologue.push_str(&uniform.copy());
        }
        self.resources.uniforms.push(uniform);
        Ok(())
    }

    fn item(
        &mut self,
        item: &'u Item<'a>,
        body: &mut Writer,
        init: &mut Writer,
    ) -> Result<(), String> {
        let unit = self.unit;
        match item {
            Item::Function {
                name,
                header,
                body: statements,
            } => {
                let name: &'u str = name;
                let statements = statements.as_ref();
                let line = unit.tokens[header.start].line;
                if name == "main" {
                    if statements.is_some() {
                        body.push("void lp_main()", line);
                        self.statements(body, statements, line)?;
                    }
                    return Ok(());
                }
                let mut overloads = self.overloads.get(name).into_iter().flatten();
                let overload = overloads
                    .find(|overload| header.contains(&overload.open))
                    .cloned();
                let Some(overload) = overload else {
                    self.rewrite(body, header.clone())?;
                    return self.statements(body, statements, line);
                };
                for index in self.copies.remove(&overload.open).unwrap_or_default() {
                    self.bound = overload.names(&self.combinations[index]);
                    self.rewrite(body, header.start..overload.open - 1)?;
                    body.push(&format!("lp_c{index}_{name}("), line);
                    let parameters = overload.parameters.iter();
                    let plain = parameters.filter(|parameter| parameter.opaque.is_none());
                    self.list(body, plain.map(|parameter| parameter.span.clone()), line)?;
                    body.push(")", line);
                    self.statements(body, statements, line)?;
                }
                self.bound.clear();
                Ok(())
            }
            Item::Struct { name, fields, line } => {
                body.push(&format!("struct {} {{", safe(name)), *line);
                self.fields(body, fields, *line)?;
                body.push("};", *line);
                Ok(())
            }
            Item::Block {
                name,
                qualifiers,
                fields,
                instance,
                line,
            } => {
                let line = *line;
                if qualifiers.storage != Storage::Buffer {
                    return Err(format!(
                        "line {line}: uniform block `{name}` is not supported"
                    ));
                }
                let index = qualifiers
                    .layout_value("binding")
                    .ok_or_else(|| format!("line {line}: buffer `{name}` has no binding"))?;
                let index = u8::try_from(unit.integer(index)?)
                    .map_err(|_| format!("line {line}: buffer `{name}` has no valid binding"))?;
                let packing = if qualifiers.layout.iter().any(|(entry, _)| entry == "std140") {
                    "std140"
                } else {
                    "std430"
                };
                let access = if qualifiers.read_only {
                    "readonly "
                } else {
                    ""
                };
                let declaration = format!(
                    "layout({packing}, set = 3, binding = lp_buffer_{index}) {access}buffer {} {{",
                    safe(name)
                );
                body.push(&declaration, line);
                self.fields(body, fields, line)?;
                body.push("}", line);
                if let Some((instance, dims)) = instance {
                    body.push(&safe(instance), line);
                    self.dimensions(body, dims, None, line)?;
                }
                body.push(";", line);
                self.resources.buffers.push(Buffer {
                    index,
                    read_only: qualifiers.read_only,
                });
                Ok(())
            }
            Item::Variable(variable) => self.variable(variable, body, init),
        }
    }

    fn fields(
        &mut self,
        out: &mut Writer,
        fields: &'u [glsl::Field<'a>],
        line: u32,
    ) -> Result<(), String> {
        for field in fields {
            out.push(&safe(&field.ty), line);
            out.push(&safe(&field.name), line);
            self.dimensions(out, &field.dims, None, line)?;
            out.push(";", line);
        }
        Ok(())
    }

    /// Writes array sizes. `count` sizes the first one if the source does not.
    fn dimensions(
        &mut self,
        out: &mut Writer,
        dims: &[Span],
        count: Option<usize>,
        line: u32,
    ) -> Result<(), String> {
        for (index, dimension) in dims.iter().enumerate() {
            out.push("[", line);
            match count {
                Some(count) if index == 0 && dimension.is_empty() => {
                    out.push(&count.to_string(), line);
                }
                _ => self.rewrite_fixed(out, dimension.clone())?,
            }
            out.push("]", line);
        }
        Ok(())
    }

    fn variable(
        &mut self,
        variable: &'u Variable<'a>,
        body: &mut Writer,
        init: &mut Writer,
    ) -> Result<(), String> {
        let name: &'u str = &variable.name;
        let line = variable.line;
        let storage = variable.qualifiers.storage;
        let own = matches!(storage, Storage::Global | Storage::Const);
        if !own && (self.renames.contains_key(name) || !self.declared.insert(name)) {
            return Ok(());
        }

        let value = variable.init.as_ref().filter(|_| own);
        let count = value.and_then(|value| self.element_count(value));
        let constant = value.filter(|value| self.foldable(value));
        if storage == Storage::Const
            && let Some(value) = value
        {
            let is_distance =
                name == SHADOW_DISTANCE && variable.ty == "float" && variable.dims.is_empty();
            let distance = is_distance
                .then(|| {
                    let value = self.unit.constant(value.clone())?;
                    value.convert(Scalar::Float, 1)
                })
                .flatten();
            if distance.is_some() || constant.is_none() {
                self.pin(body, variable, value, count)?;
            }
            if let Some(distance) = distance {
                self.distance = Some(distance.values[0] as f32);
                self.renames.insert(name, format!("lp_u_{name}"));
                return Ok(());
            }
        }
        if constant.is_some() && storage == Storage::Const {
            self.constants.insert(name);
            body.push("const", line);
        }
        if storage == Storage::Shared {
            body.push("shared", line);
        }
        body.push(&safe(&variable.ty), line);
        body.push(&safe(name), line);
        self.dimensions(body, &variable.dims, count, line)?;
        if let Some(value) = constant {
            body.push("=", line);
            self.rewrite(body, value.clone())?;
        }
        body.push(";", line);

        if let (Some(value), None) = (value, constant) {
            init.push(&safe(name), line);
            init.push("=", line);
            self.assigned(init, variable, value.clone(), count)?;
            init.push(";", line);
        }
        match (storage, self.stage) {
            (Storage::Input, Stage::Vertex) => {
                let value = self
                    .attribute(name)
                    .and_then(|(value, width)| cast(&variable.ty, &value, width))
                    .unwrap_or_else(|| format!("{}(0)", variable.ty));
                if variable.dims.is_empty() {
                    let _ = writeln!(self.prologue, "{} = {value};", safe(name));
                }
            }
            (Storage::Output | Storage::Varying, Stage::Vertex)
            | (Storage::Input | Storage::Varying, Stage::Fragment) => self.varyings.push(variable),
            (Storage::Output, Stage::Fragment) => self.results.push(variable),
            _ => {}
        }
        Ok(())
    }

    /// Writes the constant twin of a global whose value the source fixes.
    fn pin(
        &mut self,
        out: &mut Writer,
        variable: &'u Variable<'a>,
        value: &Span,
        count: Option<usize>,
    ) -> Result<(), String> {
        let line = variable.line;
        self.fixed = true;
        if self.foldable(value) {
            out.push("const", line);
            out.push(&safe(&variable.ty), line);
            out.push(&format!("lp_k_{}", variable.name), line);
            self.dimensions(out, &variable.dims, count, line)?;
            out.push("=", line);
            self.rewrite(out, value.clone())?;
            out.push(";", line);
            self.pinned.insert(&variable.name);
        }
        self.fixed = false;
        Ok(())
    }

    /// Rewrites the declaration at a `const` in a function when it depends on
    /// [`SHADOW_DISTANCE`]: a variable, after a constant twin where the source
    /// fixes the value. Returns the index after it, or `None` for anything else.
    fn local_constant(&mut self, out: &mut Writer, at: usize) -> Result<Option<usize>, String> {
        if self.pinned.is_empty() {
            return Ok(None);
        }
        let unit = self.unit;
        let line = unit.tokens[at].line;
        let mut names = at + 2;
        while unit.text(names) == "[" {
            names = unit.closing(names)? + 1;
        }
        let mut end = names;
        loop {
            match unit.text(end) {
                ";" => break,
                "(" | "[" | "{" => end = unit.closing(end)? + 1,
                // A parameter.
                "" | ")" | "]" | "}" => return Ok(None),
                _ => end += 1,
            }
        }
        let mut values = Vec::new();
        for declarator in unit.parts(names..end) {
            let Some(equals) = declarator.clone().find(|&index| unit.text(index) == "=") else {
                return Ok(None);
            };
            values.push((unit.text(declarator.start), equals + 1..declarator.end));
        }

        let mut read = values.iter().flat_map(|(_, value)| value.clone());
        if !read.any(|index| self.is_pinned(unit.text(index))) {
            for (name, value) in values {
                if self.foldable(&value) {
                    self.locals.push(Local {
                        name,
                        is_pinned: false,
                    });
                }
            }
            return Ok(None);
        }
        let known = self.locals.len();
        let outer = std::mem::replace(&mut self.fixed, true);
        let mut is_constant = true;
        for (name, value) in values {
            is_constant &= self.foldable(&value);
            self.locals.push(Local {
                name,
                is_pinned: true,
            });
        }
        if is_constant {
            out.push("const", line);
            self.rewrite(out, at + 1..end)?;
            out.push(";", line);
        } else {
            self.locals.truncate(known);
        }
        self.fixed = outer;
        self.rewrite(out, at + 1..end)?;
        out.push(";", line);
        Ok(Some(end + 1))
    }

    /// Whether a name has a constant twin.
    fn is_pinned(&self, name: &str) -> bool {
        let local = self.locals.iter().rev().find(|local| local.name == name);
        local.map_or_else(|| self.pinned.contains(name), |local| local.is_pinned)
    }

    /// Whether glslang knows the value that a name stands for at the moment.
    fn is_constant(&self, name: &str) -> bool {
        match self.locals.iter().rev().find(|local| local.name == name) {
            Some(local) => self.fixed || !local.is_pinned,
            None => self.constants.contains(name) || (self.fixed && self.pinned.contains(name)),
        }
    }

    /// The elements of `type[](a, b)` or `{a, b}`.
    fn element_count(&self, value: &Span) -> Option<usize> {
        let unit = self.unit;
        let mut index = value.start;
        while index < value.end {
            match unit.text(index) {
                "[" => index = unit.closing(index).ok()?,
                "(" | "{" => {
                    let close = unit.closing(index).ok()?;
                    return Some(unit.parts(index + 1..close).len());
                }
                _ => {}
            }
            index += 1;
        }
        None
    }

    /// Writes an initialiser as the right side of an assignment, where GLSL
    /// has no `{a, b}` lists.
    fn assigned(
        &mut self,
        out: &mut Writer,
        variable: &'u Variable<'a>,
        value: Span,
        count: Option<usize>,
    ) -> Result<(), String> {
        let unit = self.unit;
        let line = variable.line;
        if unit.text(value.start) != "{" {
            return self.rewrite(out, value);
        }
        let inner = value.start + 1..unit.closing(value.start)?;
        if inner.clone().any(|index| unit.text(index) == "{") {
            return Err(format!(
                "line {line}: the nested initialiser of `{}` is not supported",
                variable.name
            ));
        }
        out.push(&safe(&variable.ty), line);
        self.dimensions(out, &variable.dims, count, line)?;
        out.push("(", line);
        self.rewrite(out, inner)?;
        out.push(")", line);
        Ok(())
    }

    /// Whether glslang can evaluate an initialiser.
    fn foldable(&self, value: &Span) -> bool {
        let unit = self.unit;
        value.clone().all(|index| {
            let token = &unit.tokens[index];
            let name = token.text.as_ref();
            token.kind != Kind::Name
                || (index > 0 && unit.tokens[index - 1].is("."))
                || matches!(name, "true" | "false")
                || vector_type(name).is_some()
                || matrix_type(name).is_some()
                || self.is_constant(name)
                || self.structs.contains(name)
                || (unit.text(index + 1) == "(" && folds(name) && !self.functions.contains(name))
        })
    }

    fn rewrite(&mut self, out: &mut Writer, span: Span) -> Result<(), String> {
        let unit = self.unit;
        let mut at = span.start;
        while at < span.end {
            let token = &unit.tokens[at];
            if token.is("[") {
                let close = unit.closing(at)?;
                out.push("[", token.line);
                self.rewrite_fixed(out, at + 1..close)?;
                out.push("]", unit.tokens[close].line);
                at = close + 1;
            } else if token.kind != Kind::Name {
                match token.text.as_ref() {
                    "{" => self.scopes.push(self.locals.len()),
                    "}" => {
                        let outer = self.scopes.pop().unwrap_or_default();
                        self.locals.truncate(outer);
                    }
                    _ => {}
                }
                out.push(&token.text, token.line);
                at += 1;
            } else if at > 0 && unit.tokens[at - 1].is(".") {
                out.push(&safe(&token.text), token.line);
                at += 1;
            } else if token.is("case") {
                let end = self.label_end(at + 1).min(span.end);
                out.push("case", token.line);
                self.rewrite_fixed(out, at + 1..end)?;
                at = end;
            } else if token.is("const")
                && let Some(next) = self.local_constant(out, at)?
            {
                at = next;
            } else if unit.text(at + 1) == "(" {
                at = self.call(out, at)?;
            } else {
                at = self.identifier(out, at);
            }
        }
        Ok(())
    }

    /// Rewrites code that must be constant, or that indexes what such code sized.
    fn rewrite_fixed(&mut self, out: &mut Writer, span: Span) -> Result<(), String> {
        let outer = std::mem::replace(&mut self.fixed, true);
        self.rewrite(out, span)?;
        self.fixed = outer;
        Ok(())
    }

    /// The `:` after the `case` label that starts at `start`.
    fn label_end(&self, start: usize) -> usize {
        let mut choices = 0_usize;
        let mut at = start;
        loop {
            match self.unit.text(at) {
                "" => return at,
                ":" if choices == 0 => return at,
                ":" => choices -= 1,
                "?" => choices += 1,
                _ => {}
            }
            at += 1;
        }
    }

    /// Writes a function's body, or the end of its prototype.
    fn statements(
        &mut self,
        out: &mut Writer,
        statements: Option<&Span>,
        line: u32,
    ) -> Result<(), String> {
        let Some(statements) = statements else {
            out.push(";", line);
            return Ok(());
        };
        out.push("{", line);
        self.rewrite(out, statements.clone())?;
        self.locals.clear();
        self.scopes.clear();
        let end = self.unit.tokens.get(statements.end);
        out.push("}", end.map_or(line, |end| end.line));
        Ok(())
    }

    /// Rewrites spans with commas between them.
    fn list(
        &mut self,
        out: &mut Writer,
        spans: impl Iterator<Item = Span>,
        line: u32,
    ) -> Result<(), String> {
        for (index, span) in spans.enumerate() {
            if index > 0 {
                out.push(",", line);
            }
            self.rewrite(out, span)?;
        }
        Ok(())
    }

    fn pieces(
        &mut self,
        out: &mut Writer,
        line: u32,
        pieces: impl IntoIterator<Item = Piece<'u>>,
    ) -> Result<(), String> {
        for piece in pieces {
            match piece {
                Piece::Text(text) => out.push(text, line),
                Piece::Code(span) => self.rewrite(out, span)?,
            }
        }
        Ok(())
    }

    /// Rewrites a name that is not called. Returns the index after it.
    fn identifier(&mut self, out: &mut Writer, at: usize) -> usize {
        let unit = self.unit;
        let token = &unit.tokens[at];
        let (name, line): (&'u str, u32) = (token.text.as_ref(), token.line);
        if let Some(builtin) = name.strip_prefix("gl_") {
            self.builtin(out, at, builtin);
            return at + 1;
        }
        if self.fixed && self.is_pinned(name) {
            out.push(&format!("lp_k_{name}"), line);
            return at + 1;
        }
        if name == SHADOW_DISTANCE
            && let Some(distance) = self.distance.take()
        {
            self.resources.uniforms.push(Uniform {
                name: name.to_owned(),
                ty: UniformType::Vector(Scalar::Float, 1),
                count: None,
                default: Some([distance, 0.0, 0.0, 0.0]),
            });
        }
        let bound = self.bound.iter().find(|(parameter, _)| *parameter == name);
        let global = bound.map_or(name, |(_, global)| *global);
        if let Some(renamed) = self.renames.get(global) {
            out.push(renamed, line);
            // `call` handles the usual uses of images; any other may do anything.
            if let Some(image) = self.resources.images.iter_mut().find(|i| i.name == global) {
                image.loaded = true;
                image.stored = true;
            }
            return at + 1;
        }
        let next = unit.tokens.get(at + 1);
        if is_qualifier(name) && next.is_some_and(|next| next.kind == Kind::Name) {
            out.push(name, line);
        } else {
            out.push(&safe(name), line);
        }
        at + 1
    }

    /// Writes the name `gl_<name>` stands for.
    fn builtin(&mut self, out: &mut Writer, at: usize, name: &'u str) {
        let unit = self.unit;
        let line = unit.tokens[at].line;
        let element = if unit.text(at + 1) == "[" && unit.text(at + 3) == "]" {
            unit.text(at + 2).parse::<u8>().ok()
        } else {
            None
        };
        let mark = |elements: &mut BTreeSet<u8>| match element {
            Some(element) if element < BUILTIN_ELEMENTS => {
                elements.insert(element);
            }
            _ => elements.extend(0..BUILTIN_ELEMENTS),
        };
        match name {
            "VertexID" => return out.push("gl_VertexIndex", line),
            "InstanceID" => return out.push("gl_InstanceIndex", line),
            "WorkGroupSize" => {
                let [x, y, z] = self.local_size;
                return out.push(&format!("uvec3({x}u, {y}u, {z}u)"), line);
            }
            "FragDepth" => self.writes_depth = true,
            "TexCoord" => mark(&mut self.coordinates),
            "FragData" => mark(&mut self.data),
            "Fog" => {
                self.fog.insert(unit.text(at + 2));
            }
            _ => {}
        }
        match BUILTINS.iter().copied().find(|builtin| *builtin == name) {
            Some(builtin) => {
                self.builtins.insert(builtin);
                out.push(&format!("lp_{name}"), line);
            }
            None => out.push(&unit.tokens[at].text, line),
        }
    }

    fn function_name(&self, name: &'u str) -> Cow<'u, str> {
        // The pack replaces a function its GLSL version lacks. With another
        // return type or qualifiers that clashes with the built-in.
        if builtin_since(name).is_some_and(|since| self.version < since) {
            return format!("lp_x_{name}").into();
        }
        safe(name)
    }

    /// Rewrites a called name and, where needed, its arguments. Returns the
    /// index of the first token left to rewrite.
    fn call(&mut self, out: &mut Writer, at: usize) -> Result<usize, String> {
        let unit = self.unit;
        let token = &unit.tokens[at];
        let (name, line): (&'u str, u32) = (token.text.as_ref(), token.line);
        if self.functions.contains(name) {
            let Some(copy) = self.copy_call(at)? else {
                out.push(&self.function_name(name), line);
                return Ok(at + 1);
            };
            out.push(&format!("lp_c{}_{name}(", copy.index), line);
            let parameters = copy.overload.parameters.iter();
            let plain = parameters
                .zip(copy.arguments)
                .filter(|(parameter, _)| parameter.opaque.is_none());
            self.list(out, plain.map(|(_, argument)| argument), line)?;
            out.push(")", line);
            return Ok(unit.closing(at + 1)? + 1);
        }
        if name.starts_with("imageAtomic")
            || matches!(
                name,
                "textureGatherOffsets"
                    | "interpolateAtCentroid"
                    | "interpolateAtSample"
                    | "interpolateAtOffset"
            )
        {
            return Err(format!("line {line}: `{name}` has no WGSL equivalent"));
        }
        // Constants may only call functions that glslang evaluates, and those never reach Metal.
        let is_constant = folds(name) && self.foldable(&(at + 2..unit.closing(at + 1)?));
        let for_metal: &[_] = if self.host.metal && !is_constant {
            &REPLACED_FOR_METAL
        } else {
            &[]
        };
        let mut replaced = REPLACED.iter().chain(for_metal);
        if let Some(&(_, replacement, helper)) = replaced.find(|(old, _, _)| *old == name) {
            if !helper.is_empty() {
                self.helpers.insert(helper);
            }
            out.push(replacement, line);
            return Ok(at + 1);
        }
        if name == "ftransform" {
            self.builtins.insert("ModelViewProjectionMatrix");
            self.builtins.insert("Vertex");
            out.push("(lp_ModelViewProjectionMatrix * lp_Vertex)", line);
            return Ok(unit.closing(at + 1)? + 1);
        }
        if matches!(name, "imageLoad" | "imageStore" | "imageSize")
            && matches!(unit.text(at + 3), "," | ")")
            && let Some((global, _)) = self.global(unit.text(at + 2))
            && let Some(image) = self
                .resources
                .images
                .iter_mut()
                .find(|image| image.name == global)
        {
            image.loaded |= name == "imageLoad";
            image.stored |= name == "imageStore";
            let quantization = image.quantization.filter(|_| name == "imageStore");
            out.push(&format!("{name}(lp_i_{}", image.name), line);
            let Some(Quantization { lowest, steps }) = quantization else {
                return Ok(at + 3);
            };
            let close = unit.closing(at + 1)?;
            let arguments = unit.parts(at + 2..close);
            let [_, texel, value] = arguments.as_slice() else {
                return Ok(at + 3);
            };
            self.helpers.insert(QUANTIZE);
            out.push(",", line);
            self.rewrite(out, texel.clone())?;
            out.push(", lp_quantize(", line);
            self.rewrite(out, value.clone())?;
            out.push(&format!(", {lowest}, {steps}))"), line);
            return Ok(close + 1);
        }
        match TextureFunction::parse(name) {
            Some(function) => self.texture_call(out, at, &function),
            None => {
                out.push(&safe(name), line);
                Ok(at + 1)
            }
        }
    }

    fn texture_call(
        &mut self,
        out: &mut Writer,
        at: usize,
        function: &TextureFunction,
    ) -> Result<usize, String> {
        use Piece::{Code, Text};

        let unit = self.unit;
        let line = unit.tokens[at].line;
        let open = at + 1;
        let close = unit.closing(open)?;
        let arguments = unit.parts(open + 1..close);
        let first = match arguments.first() {
            Some(first) if first.len() == 1 => unit.text(first.start),
            _ => "",
        };
        let (sampler, ty) = self.global(first).unwrap_or_default();
        let after = close + 1;
        let target = function.target.as_str();
        let argument = |index: usize| Code(arguments[index].clone());

        if function.line || ty.ends_with("sampler1D") {
            let size = arguments.len();
            let call = match target {
                "texture" if size >= 2 => ["texture(", ", vec2(", ", 0.5)"],
                "textureLod" if size == 3 => ["textureLod(", ", vec2(", ", 0.5)"],
                "texelFetch" if size == 3 => ["texelFetch(", ", ivec2(", ", 0)"],
                "textureSize" if size == 2 && !function.shadow => {
                    let pieces = [
                        Text("textureSize("),
                        argument(0),
                        Text(","),
                        argument(1),
                        Text(").x"),
                    ];
                    self.pieces(out, line, pieces)?;
                    return Ok(after);
                }
                _ => {
                    return Err(format!(
                        "line {line}: `{}` on a 1D texture is not supported",
                        unit.text(at)
                    ));
                }
            };
            if function.shadow {
                return Err(format!("line {line}: 1D shadow maps are not supported"));
            }
            let pieces = [
                Text(call[0]),
                argument(0),
                Text(call[1]),
                argument(1),
                Text(call[2]),
            ];
            self.pieces(out, line, pieces)?;
            if size > 2 {
                self.pieces(out, line, [Text(","), argument(2)])?;
            }
            out.push(")", line);
            return Ok(after);
        }

        let is_integer = ty.starts_with("isampler") || ty.starts_with("usampler");
        let is_sliced = self.host.slices && ty.ends_with("sampler3D");
        match (target, arguments.len()) {
            ("texture" | "textureLod", 2 | 3) if is_integer => {
                out.push(&format!("lp_nearest_{sampler}("), line);
                self.rewrite(out, arguments[1].clone())?;
                out.push(", int(", line);
                if target == "textureLod" && arguments.len() == 3 {
                    self.rewrite(out, arguments[2].clone())?;
                } else {
                    out.push("0", line);
                }
                out.push("))", line);
                Ok(after)
            }
            (_, size) if is_sliced => {
                let lookup = match (target, size) {
                    ("texture", 2 | 3) | ("textureLod", 3) => target,
                    ("texelFetch", 3) => "fetch",
                    ("textureSize", 2) => "size",
                    _ => {
                        return Err(format!(
                            "line {line}: `{}` on a 3D texture is not supported on Linux",
                            unit.text(at)
                        ));
                    }
                };
                out.push(&format!("lp_{lookup}_{sampler}("), line);
                self.rewrite(out, arguments[1].start..close)?;
                out.push(")", line);
                Ok(after)
            }
            ("texelFetchOffset", 4) => {
                // naga ignores offsets of fetches.
                let pieces = [
                    Text("texelFetch("),
                    argument(0),
                    Text(", ("),
                    argument(1),
                    Text(") + ("),
                    argument(3),
                    Text("),"),
                    argument(2),
                    Text(")"),
                ];
                self.pieces(out, line, pieces)?;
                Ok(after)
            }
            ("textureGatherOffset", 3 | 4) if !ty.ends_with("Shadow") => {
                let pieces = [
                    Text("textureGather("),
                    argument(0),
                    Text(", ("),
                    argument(1),
                    Text(") + vec2("),
                    argument(2),
                    Text(") / vec2(textureSize("),
                    argument(0),
                    Text(", 0))"),
                ];
                self.pieces(out, line, pieces)?;
                if arguments.len() == 4 {
                    self.pieces(out, line, [Text(","), argument(3)])?;
                }
                out.push(")", line);
                Ok(after)
            }
            ("textureQueryLod" | "textureQueryLOD", 2) => {
                self.helpers.insert(QUERY_LOD);
                let pieces = [
                    Text("lp_queryLod(vec2(textureSize("),
                    argument(0),
                    Text(", 0)),"),
                    argument(1),
                    Text(")"),
                ];
                self.pieces(out, line, pieces)?;
                Ok(after)
            }
            _ if function.shadow => {
                out.push("vec4(vec3(", line);
                out.push(target, line);
                out.push("(", line);
                self.rewrite(out, open + 1..close)?;
                out.push(")), 1.0)", line);
                Ok(after)
            }
            _ => {
                out.push(target, line);
                Ok(open)
            }
        }
    }

    fn matrix_uniform(&mut self, name: &str) -> String {
        self.resources.uniforms.push(Uniform {
            name: name.to_owned(),
            ty: UniformType::Matrix(4),
            count: None,
            default: None,
        });
        format!("lp_u_{name}")
    }

    fn view(&mut self, inverse: bool) -> String {
        match (self.host.scene, self.host.light_view, inverse) {
            (false, _, _) => "mat4(1.0)".to_owned(),
            (true, false, false) => self.matrix_uniform("gbufferModelView"),
            (true, false, true) => self.matrix_uniform("gbufferModelViewInverse"),
            (true, true, false) => self.matrix_uniform("shadowModelView"),
            (true, true, true) => self.matrix_uniform("shadowModelViewInverse"),
        }
    }

    fn projection(&mut self, inverse: bool) -> String {
        match (self.host.scene, self.host.light_view, inverse) {
            (false, _, false) => CORNER_TO_CLIP.to_owned(),
            (false, _, true) => CLIP_TO_CORNER.to_owned(),
            (true, false, false) => self.matrix_uniform("gbufferProjection"),
            (true, false, true) => self.matrix_uniform("gbufferProjectionInverse"),
            (true, true, false) => self.matrix_uniform("shadowProjection"),
            (true, true, true) => self.matrix_uniform("shadowProjectionInverse"),
        }
    }

    /// Views only rotate and move, so normals turn with their upper 3x3.
    fn normal_matrix(&mut self) -> String {
        format!("mat3({})", self.view(false))
    }

    /// The vertex's ID in draws of the render stage it belongs to, elsewhere 0.
    fn id_at(&mut self, stage: i32) -> String {
        let id = if self.stage == Stage::Vertex {
            "lp_a_id"
        } else {
            self.reads_id = true;
            "lp_id"
        };
        format!("(lp_ids.y == {stage} ? {id} : 0)")
    }

    /// The value of a uniform the host fills per vertex or per draw, and its
    /// components; 0 for a matrix.
    fn host_value(&mut self, name: &str) -> Option<(String, u8)> {
        let scene = self.host.scene;
        let (value, width) = match name {
            "entityId" if scene => return Some((self.id_at(render_stage::ENTITIES), 1)),
            "blockEntityId" if scene => {
                return Some((self.id_at(render_stage::BLOCK_ENTITIES), 1));
            }
            "entityColor" if scene => ("lp_entity_color", 4),
            "renderStage" if scene => ("lp_ids.y", 1),
            "atlasSize" if scene => ("lp_ids.zw", 2),
            "chunkOffset" | "modelOffset" => ("vec3(0.0)", 3),
            "mc_chunkFade" => ("1.0", 1),
            "textureMatrix" => ("mat4(1.0)", 0),
            "modelViewMatrix" => return Some((self.view(false), 0)),
            "modelViewMatrixInverse" => return Some((self.view(true), 0)),
            "projectionMatrix" => return Some((self.projection(false), 0)),
            "projectionMatrixInverse" => return Some((self.projection(true), 0)),
            "normalMatrix" => return Some((self.normal_matrix(), 0)),
            _ => return None,
        };
        Some((value.to_owned(), width))
    }

    /// The value of a vertex attribute and its components.
    fn attribute(&mut self, name: &str) -> Option<(String, u8)> {
        if let Some(value) = self.host_value(name) {
            return Some(value);
        }
        let scene = self.host.scene;
        let (value, width) = match name {
            "vaPosition" | "Position" => return Some((self.position(), 4)),
            "vaColor" | "Color" => return Some((self.color(), 4)),
            "vaNormal" | "Normal" => return Some((self.normal(), 3)),
            "vaUV0" | "UV0" => return Some((self.coordinates(0), 4)),
            "vaUV1" | "UV1" => ("ivec2(0, 10)", 2),
            "vaUV2" | "UV2" if scene => ("ivec2(lp_a_light.xy * 240.0 + 0.5)", 2),
            "mc_Entity" if scene => {
                let (entities, block_entities) =
                    (render_stage::ENTITIES, render_stage::BLOCK_ENTITIES);
                let id = format!(
                    "(lp_ids.y == {entities} || lp_ids.y == {block_entities} ? -1 : lp_a_id)"
                );
                return Some((format!("vec4(float({id}), float(lp_ids.x), 0.0, 0.0)"), 4));
            }
            "mc_midTexCoord" if scene => ("vec4(lp_a_mid_uv, 0.0, 1.0)", 4),
            "at_tangent" if scene => ("lp_a_tangent", 4),
            "at_midBlock" if scene => ("vec4(lp_a_mid_block)", 4),
            _ => return None,
        };
        Some((value.to_owned(), width))
    }

    fn position(&self) -> String {
        if self.host.scene {
            "vec4(lp_origin.xyz + lp_a_position.xyz * lp_extent.xyz - vec3(0.0, lp_origin.w, 0.0) \
             - lp_camera.xyz, 1.0)"
                .to_owned()
        } else {
            format!("vec4({CORNER}, 0.0, 1.0)")
        }
    }

    fn normal(&self) -> String {
        let normal = if self.host.scene {
            "lp_a_normal.xyz"
        } else {
            "vec3(0.0, 0.0, 1.0)"
        };
        normal.to_owned()
    }

    fn color(&self) -> String {
        let color = match (self.host.scene, self.host.separate_ao) {
            (false, _) => "vec4(1.0)",
            (true, true) => "vec4(lp_a_color.rgb, lp_a_light.z)",
            (true, false) => "vec4(lp_a_color.rgb * lp_a_light.z, lp_a_color.a)",
        };
        color.to_owned()
    }

    /// `gl_MultiTexCoord<index>`.
    fn coordinates(&self, index: u8) -> String {
        match (index, self.host.scene) {
            (0, true) => "vec4(lp_a_uv, 0.0, 1.0)".to_owned(),
            (0, false) => format!("vec4({CORNER}, 0.0, 1.0)"),
            (1 | 2, true) => "vec4(lp_a_light.xy * 240.0, 0.0, 1.0)".to_owned(),
            _ => "vec4(0.0, 0.0, 0.0, 1.0)".to_owned(),
        }
    }

    /// Declares `lp_<name>` and fills it, unless the stage interface does.
    fn define_builtin(&mut self, name: &'static str) {
        let vertex = self.stage == Stage::Vertex;
        let (ty, value): (&str, Option<String>) = match name {
            "TextureMatrix" => {
                let light = if self.host.scene {
                    LIGHT_MATRIX
                } else {
                    "mat4(1.0)"
                };
                let _ = writeln!(
                    self.globals,
                    "const mat4 lp_TextureMatrix[8] = mat4[8](mat4(1.0), {light}, {light}, \
                     mat4(1.0), mat4(1.0), mat4(1.0), mat4(1.0), mat4(1.0));"
                );
                return;
            }
            "TexCoord" | "FragData" => {
                let _ = writeln!(self.globals, "vec4 lp_{name}[{BUILTIN_ELEMENTS}];");
                return;
            }
            "ClipDistance" | "CullDistance" => {
                let _ = writeln!(self.globals, "float lp_{name}[8];");
                return;
            }
            "Fog" => return self.define_fog(),
            "Vertex" => ("vec4", Some(self.position())),
            "Normal" => ("vec3", Some(self.normal())),
            "Color" => ("vec4", vertex.then(|| self.color())),
            "MultiTexCoord0" => ("vec4", Some(self.coordinates(0))),
            "MultiTexCoord1" => ("vec4", Some(self.coordinates(1))),
            "MultiTexCoord2" => ("vec4", Some(self.coordinates(2))),
            "MultiTexCoord3" | "MultiTexCoord4" | "MultiTexCoord5" | "MultiTexCoord6"
            | "MultiTexCoord7" => ("vec4", Some(self.coordinates(3))),
            "NormalMatrix" => ("mat3", Some(self.normal_matrix())),
            "Position" => ("vec4", Some("vec4(0.0, 0.0, 0.0, 1.0)".to_owned())),
            "PointCoord" => ("vec2", Some("vec2(0.5)".to_owned())),
            "PointSize" | "FogFragCoord" => ("float", None),
            "PrimitiveID" | "SampleID" | "Layer" | "ViewportIndex" => ("int", None),
            "HelperInvocation" => ("bool", None),
            _ => match self.builtin_matrix(name) {
                Some(matrix) => ("mat4", Some(matrix)),
                None => ("vec4", None),
            },
        };
        let _ = writeln!(self.globals, "{ty} lp_{name};");
        if let Some(value) = value {
            let _ = writeln!(self.prologue, "lp_{name} = {value};");
        }
    }

    fn builtin_matrix(&mut self, name: &str) -> Option<String> {
        let (name, transpose) = match name.strip_suffix("Transpose") {
            Some(name) => (name, true),
            None => (name, false),
        };
        let (name, inverse) = match name.strip_suffix("Inverse") {
            Some(name) => (name, true),
            None => (name, false),
        };
        let matrix = match name {
            "ModelViewMatrix" => self.view(inverse),
            "ProjectionMatrix" => self.projection(inverse),
            "ModelViewProjectionMatrix" => {
                let (view, projection) = (self.view(inverse), self.projection(inverse));
                if inverse {
                    format!("{view} * {projection}")
                } else {
                    format!("{projection} * {view}")
                }
            }
            _ => return None,
        };
        Some(if transpose {
            format!("transpose({matrix})")
        } else {
            matrix
        })
    }

    fn define_fog(&mut self) {
        self.globals.push_str(
            "struct lp_FogParameters { vec4 color; float density; float start; float end; \
             float scale; };\nlp_FogParameters lp_Fog;\n",
        );
        let fields = [
            ("color", "vec4(lp_u_fogColor.xyz, 1.0)", "fogColor"),
            ("density", "lp_u_fogDensity", "fogDensity"),
            ("start", "lp_u_fogStart", "fogStart"),
            ("end", "lp_u_fogEnd", "fogEnd"),
        ];
        let scaled = self.fog.contains("scale");
        for (field, value, uniform) in fields {
            let bound = scaled && matches!(field, "start" | "end");
            if !self.fog.contains(field) && !bound {
                continue;
            }
            let width = if field == "color" { 3 } else { 1 };
            self.resources.uniforms.push(Uniform {
                name: uniform.to_owned(),
                ty: UniformType::Vector(Scalar::Float, width),
                count: None,
                default: None,
            });
            let _ = writeln!(self.prologue, "lp_Fog.{field} = {value};");
        }
        if scaled {
            self.prologue
                .push_str("lp_Fog.scale = 1.0 / (lp_Fog.end - lp_Fog.start);\n");
        }
    }

    /// Splits a variable into the vectors that can pass between stages.
    fn leaves(
        &self,
        path: String,
        ty: &str,
        dims: &[Span],
        interpolation: Option<Interpolation>,
        leaves: &mut Vec<Leaf>,
    ) -> Result<(), String> {
        // The path grows with every level, which also ends a structure that contains itself.
        if leaves.len() > MAX_LEAVES || path.len() > 512 {
            return Err(format!("`{path}` is too large to pass between stages"));
        }
        let mut push = |target: String, scalar: Scalar, width: u8| {
            leaves.push(Leaf {
                target,
                scalar,
                width,
                interpolation,
            });
        };
        if let [outer, inner @ ..] = dims {
            let count = self.unit.integer(outer.clone())?;
            if count as usize > MAX_LEAVES {
                return Err(format!("`{path}` is too large to pass between stages"));
            }
            for index in 0..count {
                self.leaves(format!("{path}[{index}]"), ty, inner, interpolation, leaves)?;
            }
        } else if let Some((scalar, width)) = vector_type(ty) {
            push(path, scalar, width);
        } else if let Some((columns, rows)) = matrix_type(ty) {
            for column in 0..columns {
                push(format!("{path}[{column}]"), Scalar::Float, rows);
            }
        } else if let Some(fields) = self.unit.fields(ty).filter(|fields| !fields.is_empty()) {
            for field in fields {
                self.leaves(
                    format!("{path}.{}", safe(&field.name)),
                    &field.ty,
                    &field.dims,
                    field.interpolation.or(interpolation),
                    leaves,
                )?;
            }
        } else {
            return Err(format!("`{path}` has the unsupported type `{ty}`"));
        }
        Ok(())
    }

    fn variable_leaves(&self, variable: &Variable<'a>) -> Result<Vec<Leaf>, String> {
        let mut leaves = Vec::new();
        self.leaves(
            safe(&variable.name).into_owned(),
            &variable.ty,
            &variable.dims,
            variable.qualifiers.interpolation,
            &mut leaves,
        )?;
        Ok(leaves)
    }

    /// What this fragment shader reads from the vertex shader.
    fn reads(&self) -> Result<Vec<Read<'u>>, String> {
        let mut reads = Vec::new();
        if self.host.scene {
            reads.push(Read {
                key: Key::Cut,
                leaves: vec![Leaf::new("lp_cut", Scalar::Float, 2)],
            });
        }
        if self.reads_id {
            reads.push(Read {
                key: Key::Id,
                leaves: vec![Leaf::new("lp_id", Scalar::Int, 1)],
            });
        }
        for variable in &self.varyings {
            reads.push(Read {
                key: Key::Named(&variable.link),
                leaves: self.variable_leaves(variable)?,
            });
        }
        for (name, width) in [("Color", 4), ("SecondaryColor", 4), ("FogFragCoord", 1)] {
            if self.builtins.contains(name) {
                reads.push(Read {
                    key: Key::Builtin(name, 0),
                    leaves: vec![Leaf::new(format!("lp_{name}"), Scalar::Float, width)],
                });
            }
        }
        for &index in &self.coordinates {
            reads.push(Read {
                key: Key::Builtin("TexCoord", index),
                leaves: vec![Leaf::new(format!("lp_TexCoord[{index}]"), Scalar::Float, 4)],
            });
        }
        Ok(reads)
    }

    /// Where this vertex shader holds what a fragment shader reads. Empty when
    /// it never writes it.
    fn written(&self, key: &Key<'_>) -> Result<Vec<Leaf>, String> {
        let (name, target, width) = match key {
            Key::Named(link) => {
                return match self.varyings.iter().find(|v| v.link == *link) {
                    Some(variable) => self.variable_leaves(variable),
                    None => Ok(Vec::new()),
                };
            }
            Key::Id => return Ok(vec![Leaf::new("lp_a_id", Scalar::Int, 1)]),
            Key::Cut => {
                return Ok(vec![
                    Leaf::new(
                        "lp_layer.x + lp_a_position.y * lp_extent.y",
                        Scalar::Float,
                        1,
                    ),
                    Leaf::new("lp_a_normal.y", Scalar::Float, 1),
                ]);
            }
            Key::Builtin("Color", _) => ("FrontColor", "lp_FrontColor".to_owned(), 4),
            Key::Builtin("SecondaryColor", _) => (
                "FrontSecondaryColor",
                "lp_FrontSecondaryColor".to_owned(),
                4,
            ),
            Key::Builtin("TexCoord", index) => ("TexCoord", format!("lp_TexCoord[{index}]"), 4),
            Key::Builtin(name, _) => (*name, format!("lp_{name}"), 1),
        };
        if self.builtins.contains(name) {
            Ok(vec![Leaf::new(target, Scalar::Float, width)])
        } else {
            Ok(Vec::new())
        }
    }

    fn outputs(&self) -> Result<Outputs, String> {
        let mut written = BTreeMap::new();
        let mut floating = Vec::new();
        for variable in &self.results {
            let (scalar, width) = vector_type(&variable.ty).ok_or_else(|| {
                format!(
                    "line {}: output `{}` has the unsupported type `{}`",
                    variable.line, variable.name, variable.ty
                )
            })?;
            let name = safe(&variable.name);
            let values: Vec<Leaf> = match variable.dims.as_slice() {
                [] => vec![Leaf::new(name, scalar, width)],
                [size, ..] => (0..self.unit.integer(size.clone())?.min(MAX_OUTPUTS as u32))
                    .map(|index| Leaf::new(format!("{name}[{index}]"), scalar, width))
                    .collect(),
            };
            let location = match variable.qualifiers.layout_value("location") {
                Some(location) => Some(self.unit.integer(location)?),
                None => variable
                    .name
                    .strip_prefix("outColor")
                    .and_then(|digits| digits.parse().ok()),
            };
            match location {
                Some(location) => {
                    for (value, offset) in values.into_iter().zip(0..) {
                        written.insert(location.saturating_add(offset), value);
                    }
                }
                None => floating.push(values),
            }
        }
        for index in &self.data {
            let value = Leaf::new(format!("lp_FragData[{index}]"), Scalar::Float, 4);
            written.insert(u32::from(*index), value);
        }
        // GL gives outputs without a location the first free ones, in order.
        let mut free = 0;
        for value in floating.into_iter().flatten() {
            while written.contains_key(&free) {
                free += 1;
            }
            written.insert(free, value);
        }
        Ok(Outputs {
            written,
            broadcast: self.builtins.contains("FragColor"),
        })
    }

    /// The host's part of a fragment shader: the layer cut, the pack's `main`,
    /// the alpha test and the outputs.
    fn fragment_main(
        &mut self,
        source: &DrawSource<'_>,
        links: &Links,
        outputs: &Outputs,
    ) -> String {
        if self.host.scene {
            self.globals.push_str("vec2 lp_cut;\n");
            self.helpers.insert(OUTSIDE);
        }
        if self.reads_id {
            self.globals.push_str("int lp_id;\n");
        }
        let mut text = format!(
            "void lp_unpack() {{\n{}}}\nvoid main() {{\nlp_unpack();\n",
            links.fragment_reads
        );
        if self.host.scene {
            text.push_str("if (lp_outside(lp_cut.x, lp_cut.y)) discard;\n");
        }
        text.push_str("lp_init();\n");
        if self.writes_depth {
            text.push_str("gl_FragDepth = gl_FragCoord.z;\n");
        }
        text.push_str("lp_main();\n");
        if let Some(test) = source.alpha_test
            && let Some(alpha) = outputs.alpha()
        {
            let reference = test.reference;
            let operator = match test.compare {
                Compare::Never => Some(""),
                Compare::Less => Some("<"),
                Compare::Equal => Some("=="),
                Compare::LessEqual => Some("<="),
                Compare::Greater => Some(">"),
                Compare::NotEqual => Some("!="),
                Compare::GreaterEqual => Some(">="),
                Compare::Always => None,
            };
            match operator {
                Some("") => text.push_str("discard;\n"),
                Some(operator) => {
                    let _ = writeln!(text, "if (!({alpha} {operator} {reference:?})) discard;");
                }
                None => {}
            }
        }
        let count = source.outputs.len().min(MAX_OUTPUTS) as u32;
        let mut formats = source.formats.iter().copied();
        if formats.any(|format| Quantization::of(format).is_some()) {
            self.helpers.insert(QUANTIZE);
        }
        text.push_str(&outputs.writes(count, source.formats));
        text.push('}');
        text
    }

    /// Joins the pack's code with the host's declarations and entry point.
    fn finish(self, resources: &Resources, declarations: &str, main: &str) -> Writer {
        let mut host = [self.prologue.as_str(), declarations, main].join("\n");
        for helper in &self.helpers {
            host.push_str(helper);
        }
        let uses = |names: &[&str]| names.iter().any(|&name| host.contains(name));

        let mut text = Writer::default();
        text.host("#version 450 core");
        for (buffer, binding) in resources.buffers.iter().zip(resources.images.len()..) {
            text.host(&format!("#define lp_buffer_{} {binding}", buffer.index));
        }
        text.host(&resources.block());
        if uses(&HOST_FRAME_NAMES) {
            text.host(HOST_FRAME);
        }
        if uses(&HOST_DRAW_NAMES) {
            text.host(HOST_DRAW);
        }
        for (location, (ty, name)) in ATTRIBUTES.iter().enumerate() {
            if uses(&[*name]) {
                text.host(&format!("layout(location = {location}) in {ty} {name};"));
            }
        }
        for (slot, sampler) in self.resources.samplers.iter().enumerate() {
            text.host(&format!(
                "layout(set = 2, binding = {slot}) uniform {} lp_t_{};",
                sampler.glsl, sampler.name
            ));
            text.host(&lookups(sampler, self.stage));
        }
        for own in &self.resources.images {
            let slot = resources.images.iter().zip(0..);
            for (image, binding) in slot.filter(|(image, _)| image.name == own.name) {
                let access = match image.access() {
                    Access::Read => "readonly ",
                    Access::Write => "writeonly ",
                    Access::ReadWrite => "",
                };
                let format = image.format.map_or(String::new(), |format| {
                    format!(", {}", format.name().to_ascii_lowercase())
                });
                text.host(&format!(
                    "layout(set = 3, binding = {binding}{format}) uniform {access}{} lp_i_{};",
                    image.glsl, image.name
                ));
            }
        }
        text.host(declarations);
        text.host(&self.globals);
        for helper in &self.helpers {
            text.host(helper);
        }
        text.append(&self.body);
        text.host("void lp_init() {");
        text.host(&self.prologue);
        text.append(&self.init);
        text.host("}");
        text.host(main);
        text
    }
}

/// Converts a host value of `width` components, 0 for a matrix, to the type the
/// pack declares. Missing components are 0.
fn cast(ty: &str, value: &str, width: u8) -> Option<String> {
    if matrix_type(ty).is_some() {
        return (width == 0).then(|| format!("{ty}({value})"));
    }
    let (_, wanted) = vector_type(ty)?;
    if width == 0 {
        return None;
    }
    let padding = ", 0".repeat(usize::from(wanted.saturating_sub(width)));
    Some(format!("{ty}({value}{padding})"))
}

/// The variables between a vertex and a fragment shader, packed into vectors of
/// four so that both stages agree and few locations are used.
struct Links {
    vertex_declarations: String,
    vertex_writes: String,
    fragment_declarations: String,
    fragment_reads: String,
}

/// Scalars that share an interpolation and a type.
struct LinkGroup {
    interpolation: Interpolation,
    scalar: Scalar,
    /// Vertex shader expressions.
    sources: Vec<String>,
}

/// The group and index of a scalar. `None` reads 0.
type LinkComponent = Option<(usize, usize)>;

impl Links {
    fn new(vertex: &Rewriter<'_, '_>, fragment: &Rewriter<'_, '_>) -> Result<Self, String> {
        let mut groups: Vec<LinkGroup> = Vec::new();
        // A fragment vector and where its components are.
        let mut vectors: Vec<(String, Vec<LinkComponent>)> = Vec::new();
        for read in fragment.reads()? {
            let written = vertex.written(&read.key)?;
            let wanted: usize = read.leaves.iter().map(|leaf| usize::from(leaf.width)).sum();
            let given: usize = written.iter().map(|leaf| usize::from(leaf.width)).sum();
            // Single vectors of different sizes are resized; drivers differ on them.
            let resizable = written.len() <= 1 && read.leaves.len() == 1;
            if wanted != given && !written.is_empty() && !resizable {
                let name = read.leaves.first().map_or("", |leaf| leaf.target.as_str());
                return Err(format!("`{name}` has another type in the vertex shader"));
            }
            let mut sources = written.iter().flat_map(|leaf| {
                let scalar = leaf.scalar;
                leaf.components().map(move |component| (component, scalar))
            });
            for leaf in &read.leaves {
                let components = (0..leaf.width)
                    .map(|_| {
                        let (source, scalar) = sources.next()?;
                        let interpolation = if scalar == Scalar::Float {
                            leaf.interpolation.unwrap_or(Interpolation::Smooth)
                        } else {
                            Interpolation::Flat
                        };
                        let known = groups.iter().position(|group| {
                            (group.interpolation, group.scalar) == (interpolation, scalar)
                        });
                        let group = known.unwrap_or_else(|| {
                            groups.push(LinkGroup {
                                interpolation,
                                scalar,
                                sources: Vec::new(),
                            });
                            groups.len() - 1
                        });
                        groups[group].sources.push(source);
                        Some((group, groups[group].sources.len() - 1))
                    })
                    .collect();
                let assignment =
                    format!("{} = {}", leaf.target, type_text(leaf.scalar, leaf.width));
                vectors.push((assignment, components));
            }
        }

        let mut links = Self {
            vertex_declarations: String::new(),
            vertex_writes: String::new(),
            fragment_declarations: String::new(),
            fragment_reads: String::new(),
        };
        let mut first_locations = Vec::with_capacity(groups.len());
        let mut location = 0;
        for group in &groups {
            first_locations.push(location);
            let qualifier = match group.interpolation {
                Interpolation::Smooth => "",
                Interpolation::Centroid => "centroid ",
                Interpolation::Linear => "noperspective ",
                Interpolation::Flat => "flat ",
            };
            let ty = type_text(group.scalar, 4);
            for sources in group.sources.chunks(4) {
                let mut sources = sources.to_vec();
                sources.resize(4, "0".to_owned());
                let _ = writeln!(
                    links.vertex_writes,
                    "lp_v{location} = {ty}({});",
                    sources.join(", ")
                );
                let _ = writeln!(
                    links.vertex_declarations,
                    "layout(location = {location}) {qualifier}out {ty} lp_v{location};"
                );
                let _ = writeln!(
                    links.fragment_declarations,
                    "layout(location = {location}) {qualifier}in {ty} lp_v{location};"
                );
                location += 1;
            }
        }
        if location > MAX_STAGE_VARIABLES {
            return Err(format!(
                "the stages share {location} vectors, more than {MAX_STAGE_VARIABLES}"
            ));
        }
        for (assignment, components) in vectors {
            let components: Vec<String> = components
                .into_iter()
                .map(|component| match component {
                    Some((group, index)) => format!(
                        "lp_v{}.{}",
                        first_locations[group] + index / 4,
                        COMPONENTS[index % 4]
                    ),
                    None => "0".to_owned(),
                })
                .collect();
            let _ = writeln!(
                links.fragment_reads,
                "{assignment}({});",
                components.join(", ")
            );
        }
        Ok(links)
    }
}

/// What a fragment shader writes, by output location.
struct Outputs {
    written: BTreeMap<u32, Leaf>,
    /// `gl_FragColor` goes to every location nothing else writes.
    broadcast: bool,
}

impl Outputs {
    /// The scalar type and four-component value of a location.
    fn value(&self, location: u32) -> Option<(Scalar, String)> {
        let Some(leaf) = self.written.get(&location) else {
            return self
                .broadcast
                .then(|| (Scalar::Float, "lp_FragColor".to_owned()));
        };
        let ty = type_text(leaf.scalar, 4);
        let target = &leaf.target;
        let value = match leaf.width {
            1 => format!("{ty}({target}, 0, 0, 1)"),
            2 => format!("{ty}({target}, 0, 1)"),
            3 => format!("{ty}({target}, 1)"),
            _ => target.clone(),
        };
        Some((leaf.scalar, value))
    }

    /// The alpha the game tests by itself. Programs with `out` variables test their own, and may
    /// store something else there.
    fn alpha(&self) -> Option<&'static str> {
        const FIRST: &str = "lp_FragData[0]";
        match self.written.get(&0) {
            Some(leaf) => (leaf.target == FIRST).then_some("lp_FragData[0].a"),
            None => self.broadcast.then_some("lp_FragColor.a"),
        }
    }

    fn declarations(&self, count: u32) -> String {
        let mut text = String::new();
        for location in 0..count {
            if let Some((scalar, _)) = self.value(location) {
                let ty = type_text(scalar, 4);
                let _ = writeln!(
                    text,
                    "layout(location = {location}) out {ty} lp_o{location};"
                );
            }
        }
        text
    }

    fn writes(&self, count: u32, formats: &[Format]) -> String {
        let mut text = String::new();
        for location in 0..count {
            let Some((scalar, value)) = self.value(location) else {
                continue;
            };
            let format = formats.get(location as usize).copied();
            let quantization = format
                .and_then(Quantization::of)
                .filter(|_| scalar == Scalar::Float);
            let _ = match quantization {
                Some(Quantization { lowest, steps }) => writeln!(
                    text,
                    "lp_o{location} = lp_quantize({value}, {lowest}, {steps});"
                ),
                None => writeln!(text, "lp_o{location} = {value};"),
            };
        }
        text
    }
}

/// The step that failed and why.
type Failure = (&'static str, String);

/// Only unwinding builds can turn a third-party panic into a program error.
/// On the web the panic hook reports the failure before the worker aborts.
fn guard<T>(step: &'static str, run: impl FnOnce() -> Result<T, String>) -> Result<T, Failure> {
    catch_unwind(AssertUnwindSafe(run))
        .unwrap_or_else(|panic| Err(panic_message(panic.as_ref())))
        .map_err(|message| (step, message))
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    let text = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown cause");
    format!("panicked: {text}")
}

struct CompiledStage {
    source: String,
    written_outputs: u8,
    #[cfg(any(target_arch = "wasm32", test))]
    workgroup_bytes: u32,
}

struct ProgramCompiler<'a> {
    name: &'a str,
    backend: Backend,
    layout: &'a Layout,
    mipmapped: &'a dyn Fn(&str) -> bool,
}

impl ProgramCompiler<'_> {
    /// Turns rewritten GLSL into WGSL and checks that the backend accepts it.
    /// `samplers` lists the names in binding order with their slots in the program.
    fn compile(
        &self,
        stage: Stage,
        text: &Writer,
        samplers: &[(String, u32)],
        trace: &mut Option<Trace<'_>>,
    ) -> Result<CompiledStage, PackError> {
        let fail = |(step, message): Failure| failure(self.name, stage, step, &message);
        let words = guard("glslang", || {
            let mut words =
                compiler::compile(stage, &text.text).map_err(|log| glslang_message(&log, text))?;
            truncate_remainders(&mut words);
            limit_constants(&mut words);
            Ok(words)
        })
        .map_err(fail)?;
        let adapt = |module: &mut naga::Module| {
            if self.backend == Backend::Hlsl {
                suit_direct3d(module, self.mipmapped);
            }
        };
        let webgpu = cfg!(target_arch = "wasm32").then_some(self.layout);
        let compiled = wgsl(stage, &words, samplers, adapt, webgpu).map_err(fail)?;
        if let Some(trace) = trace {
            trace(stage, Artifact::Wgsl, &compiled.source);
        }
        guard("rune", || {
            compiler::validate(self.backend, &compiled.source)
                .map_err(|error| wgsl_message(error, &compiled.source))
        })
        .map_err(fail)?;
        Ok(compiled)
    }
}

/// Replaces every `OpSMod` with `OpSRem`. naga reads the former with casts to
/// numbers as wide as the whole vector, so to 64 bits for an `ivec2`. The two
/// differ only for negative operands, where GLSL leaves `%` undefined.
fn truncate_remainders(words: &mut [u32]) {
    const HEADER: usize = 5;
    const S_REM: u32 = 138;
    const S_MOD: u32 = 139;
    let mut at = HEADER;
    while let Some(word) = words.get_mut(at) {
        if *word & 0xffff == S_MOD {
            *word = (*word & 0xffff_0000) | S_REM;
        }
        at += (*word >> 16).max(1) as usize;
    }
}

/// Replaces infinite constants with the largest numbers and NaN with 0. Options at the end of their
/// range make packs divide by 0, which glslang evaluates and naga refuses to read.
fn limit_constants(words: &mut [u32]) {
    const HEADER: usize = 5;
    const TYPE_FLOAT: u32 = 22;
    const CONSTANT: u32 = 43;
    let mut float = None;
    let mut at = HEADER;
    while let Some(&word) = words.get(at) {
        let length = (word >> 16).max(1) as usize;
        match (word & 0xffff, words.get_mut(at + 1..at + length)) {
            (TYPE_FLOAT, Some([id, 32, ..])) => float = Some(*id),
            (CONSTANT, Some([ty, _, value])) if Some(*ty) == float => {
                let number = f32::from_bits(*value);
                if number.is_nan() {
                    *value = 0;
                } else {
                    *value = number.clamp(f32::MIN, f32::MAX).to_bits();
                }
            }
            _ => {}
        }
        at += length;
    }
}

/// The first error of a glslang log, such as
/// `ERROR: 0:12: 'x' : undeclared identifier`, with the code it is about.
fn glslang_message(log: &str, text: &Writer) -> String {
    let error = log
        .lines()
        .find_map(|line| line.trim().strip_prefix("ERROR: "))
        .unwrap_or(log.trim());
    let located = error.split_once(':').and_then(|(_, rest)| {
        let (line, message) = rest.split_once(':')?;
        Some((line.trim().parse().ok()?, message.trim()))
    });
    match located {
        Some((line, message)) => format!("{message}{}", text.locate(line)),
        None => error.to_owned(),
    }
}

fn wgsl(
    stage: Stage,
    words: &[u32],
    samplers: &[(String, u32)],
    adapt: impl FnOnce(&mut naga::Module),
    webgpu: Option<&Layout>,
) -> Result<CompiledStage, Failure> {
    let words = guard("split", || {
        let mut corrections = spirv_webgpu_transform::CorrectionMap::default();
        spirv_webgpu_transform::combimgsampsplitter(words, &mut corrections)
            .and_then(|words| spirv_webgpu_transform::isnanisinfpatch(&words))
            .map_err(|()| "the combined samplers could not be split".to_owned())
    })?;
    let mut module = guard("naga-in", || {
        // The rewritten `main` already converts the clip space.
        let options = naga::front::spv::Options {
            adjust_coordinate_space: false,
            ..Default::default()
        };
        let bytes = spirv_webgpu_transform::u32_slice_to_u8_vec(&words);
        naga::front::spv::parse_u8_slice(&bytes, &options).map_err(|error| error.to_string())
    })?;
    guard("split", || bind_samplers(&mut module, samplers))?;
    fill_layer_counts(&mut module);
    adapt(&mut module);
    guard("naga-validate", || validate(&module))?;
    guard("wgsl-out", || {
        naga::compact::compact(&mut module, naga::compact::KeepUnused::No);
        Ok(())
    })?;
    if let Some(layout) = webgpu {
        guard("webgpu", || webgpu_limits(stage, &module, layout))?;
    }
    guard("wgsl-out", || {
        let info = validate(&module)?;
        // WebGPU otherwise rejects implicit derivatives in divergent branches.
        let mut text = String::new();
        if webgpu.is_some() && stage == Stage::Fragment {
            text.push_str("diagnostic(off, derivative_uniformity);\n");
        }
        let mut writer =
            naga::back::wgsl::Writer::new(text, naga::back::wgsl::WriterFlags::empty());
        writer
            .write(&module, &info)
            .map_err(|error| error.to_string())?;
        Ok(CompiledStage {
            source: writer.finish(),
            written_outputs: if stage == Stage::Fragment {
                written_outputs(&module)
            } else {
                0
            },
            #[cfg(any(target_arch = "wasm32", test))]
            workgroup_bytes: if stage == Stage::Compute {
                workgroup_bytes(&module, &info)
            } else {
                0
            },
        })
    })
}

/// Read the compacted entry point that the WGSL writer used. A single output
/// can have its own binding, while multiple outputs are members of a struct.
fn written_outputs(module: &naga::Module) -> u8 {
    let Some(result) = &module.entry_points[0].function.result else {
        return 0;
    };
    let bit = |binding: &Option<naga::Binding>| match binding {
        Some(naga::Binding::Location { location, .. }) => 1_u8.checked_shl(*location).unwrap_or(0),
        _ => 0,
    };
    match &module.types[result.ty].inner {
        naga::TypeInner::Struct { members, .. } => members
            .iter()
            .fold(0, |bits, member| bits | bit(&member.binding)),
        _ => bit(&result.binding),
    }
}

fn webgpu_limits(stage: Stage, module: &naga::Module, layout: &Layout) -> Result<(), String> {
    use naga::{Binding, BuiltIn};

    if stage == Stage::Vertex {
        // Only bindings that survive compaction are visible to the vertex stage.
        for (_, variable) in module.global_variables.iter() {
            let Some(binding) = &variable.binding else {
                continue;
            };
            if binding.group != 3 {
                continue;
            }
            let slot = binding.binding;
            if let Some(image) = layout.images.get(slot as usize) {
                if image.access != Access::Read {
                    return Err(format!("image `{}` must be read-only", image.name));
                }
            } else if let Some(buffer) = layout.buffers.iter().find(|b| b.binding == slot)
                && !buffer.read_only
            {
                return Err(format!("storage buffer {} must be read-only", buffer.index));
            }
        }
        return Ok(());
    }

    if stage == Stage::Fragment {
        let mut vectors = 0;
        let mut builtins = 0;
        for input in &module.entry_points[0].function.arguments {
            match input.binding {
                Some(Binding::Location { .. }) => vectors += 1,
                Some(Binding::BuiltIn(BuiltIn::Position { .. })) => {}
                Some(Binding::BuiltIn(
                    BuiltIn::FrontFacing | BuiltIn::SampleIndex | BuiltIn::SampleMask,
                )) => builtins += 1,
                Some(Binding::BuiltIn(other)) => {
                    return Err(format!("unsupported fragment input `{other:?}`"));
                }
                None => {}
            }
        }
        if vectors + builtins > WEBGPU_STAGE_VARIABLES {
            return Err(format!(
                "{vectors} varying vectors and {builtins} built-in inputs exceed \
                 maxInterStageShaderVariables ({WEBGPU_STAGE_VARIABLES})"
            ));
        }
    }

    webgpu_images(&layout.images)
}

fn webgpu_images(images: &[ImageSlot]) -> Result<(), String> {
    // The bind group includes every image, even if the shader no longer references it.
    for image in images {
        if image.access == Access::ReadWrite
            && !matches!(image.format, Format::R32f | Format::R32i | Format::R32ui)
        {
            return Err(format!(
                "image `{}` uses {} storage, but read-write access requires R32F, R32I or R32UI",
                image.name,
                image.format.name()
            ));
        }
    }
    Ok(())
}

#[cfg(any(target_arch = "wasm32", test))]
fn workgroup_bytes(module: &naga::Module, info: &naga::valid::ModuleInfo) -> u32 {
    let main = info.get_entry_point(0);
    let mut bytes = 0_u32;
    for (handle, var) in module.global_variables.iter() {
        if var.space == naga::AddressSpace::WorkGroup && !main[handle].is_empty() {
            let size = module.types[var.ty].inner.size(module.to_ctx());
            bytes = bytes.saturating_add(size.next_multiple_of(16));
        }
    }
    bytes
}

/// Packs sample inside branches all the time, so uniformity is not checked.
fn validate(module: &naga::Module) -> Result<naga::valid::ModuleInfo, String> {
    let flags =
        naga::valid::ValidationFlags::all() - naga::valid::ValidationFlags::CONTROL_FLOW_UNIFORMITY;
    naga::valid::Validator::new(flags, naga::valid::Capabilities::all())
        .validate(module)
        .map_err(|error| {
            let mut text = error.to_string();
            let mut source = std::error::Error::source(&error);
            while let Some(error) = source {
                let _ = write!(text, ": {error}");
                source = error.source();
            }
            text
        })
}

/// Avoids what Direct3D rejects although WGSL allows it.
fn suit_direct3d(module: &mut naga::Module, mipmapped: &dyn Fn(&str) -> bool) {
    use naga::{Binding, BuiltIn, Expression, SampleLevel};

    let rename = |name: &mut Option<String>| {
        if let Some(name) = name
            && HLSL_FUNCTIONS.contains(&name.as_str())
        {
            name.insert_str(0, "lp_");
        }
    };
    for (_, variable) in module.global_variables.iter_mut() {
        rename(&mut variable.name);
        // Rune calls a constructor for the initial value, but declares none for structs with
        // arrays. The vertex stage sets the position anyway.
        if module.types[variable.ty].name.as_deref() == Some("gl_PerVertex") {
            variable.init = None;
        }
    }

    // Finding the level takes neighbouring pixels, so a loop that does it must be unrolled, which
    // fails for most. Without mipmaps the level is always 0.
    let globals = &module.global_variables;
    let has_level_0_only = |image: &Expression| match image {
        Expression::GlobalVariable(variable) => globals[*variable]
            .name
            .as_deref()
            .and_then(|name| name.strip_prefix("lp_t_"))
            .is_some_and(|sampler| !mipmapped(sampler)),
        _ => false,
    };
    let entries = module.entry_points.iter_mut();
    let functions = module.functions.iter_mut().map(|(_, function)| function);
    for function in functions.chain(entries.map(|entry| &mut entry.function)) {
        for argument in &mut function.arguments {
            rename(&mut argument.name);
        }
        for (_, variable) in function.local_variables.iter_mut() {
            rename(&mut variable.name);
        }
        let flat: Vec<_> = function
            .expressions
            .iter()
            .filter(|(_, expression)| match expression {
                Expression::ImageSample {
                    image,
                    level: SampleLevel::Auto | SampleLevel::Bias(_),
                    ..
                } => has_level_0_only(&function.expressions[*image]),
                _ => false,
            })
            .map(|(handle, _)| handle)
            .collect();
        for handle in flat {
            if let Expression::ImageSample { level, .. } = &mut function.expressions[handle] {
                *level = SampleLevel::Zero;
            }
        }
        simplify_loops(&mut function.body);
    }

    // The stages are linked by the order of their variables. The vertex stage has the locations
    // first and then the position. What the rasterizer adds must come last.
    for entry in &mut module.entry_points {
        if entry.stage != naga::ShaderStage::Fragment {
            continue;
        }
        let function = &mut entry.function;
        let mut arguments: Vec<_> = std::mem::take(&mut function.arguments)
            .into_iter()
            .enumerate()
            .collect();
        arguments.sort_by_key(|(_, argument)| match argument.binding {
            Some(Binding::Location { location, .. }) => (0, location),
            Some(Binding::BuiltIn(BuiltIn::Position { .. })) => (1, 0),
            _ => (2, 0),
        });
        let mut places = vec![0; arguments.len()];
        for (place, (old, _)) in (0..).zip(&arguments) {
            places[*old] = place;
        }
        for (_, expression) in function.expressions.iter_mut() {
            if let Expression::FunctionArgument(index) = expression {
                *index = places[*index as usize];
            }
        }
        function.arguments = arguments
            .into_iter()
            .map(|(_, argument)| argument)
            .collect();
    }
}

/// Moves what a loop does between its rounds to the end of its body, unless the body skips there
/// from elsewhere. Rune emulates the separate part with a nested loop, which can make fxc take
/// minutes to unroll the outer one.
fn simplify_loops(block: &mut naga::Block) {
    use naga::{Block, Span, Statement};

    /// Removes each `continue` that nothing follows.
    fn trim(block: &mut Block) {
        while matches!(block.last(), Some(Statement::Continue)) {
            block.cull(block.len() - 1..);
        }
        match block.last_mut() {
            Some(Statement::Block(inner)) => trim(inner),
            Some(Statement::If { accept, reject, .. }) => {
                trim(accept);
                trim(reject);
            }
            _ => {}
        }
    }

    fn continues(block: &Block) -> bool {
        block.iter().any(|statement| match statement {
            Statement::Continue => true,
            Statement::Block(inner) => continues(inner),
            Statement::If { accept, reject, .. } => continues(accept) || continues(reject),
            Statement::Switch { cases, .. } => cases.iter().any(|case| continues(&case.body)),
            _ => false,
        })
    }

    for statement in block.iter_mut() {
        match statement {
            Statement::Block(inner) => simplify_loops(inner),
            Statement::If { accept, reject, .. } => {
                simplify_loops(accept);
                simplify_loops(reject);
            }
            Statement::Switch { cases, .. } => {
                for case in cases {
                    simplify_loops(&mut case.body);
                }
            }
            Statement::Loop {
                body,
                continuing,
                break_if,
            } => {
                simplify_loops(body);
                trim(body);
                if continues(body) {
                    continue;
                }
                body.append(continuing);
                if let Some(condition) = break_if.take() {
                    let exit = Statement::If {
                        condition,
                        accept: vec![Statement::Break].into(),
                        reject: Block::new(),
                    };
                    body.push(exit, Span::UNDEFINED);
                }
            }
            _ => {}
        }
    }
}

/// Gives the functions that start with [`LAYERS`] their bodies. naga reads the
/// size of an array texture from SPIR-V without its layers.
fn fill_layer_counts(module: &mut naga::Module) {
    use naga::{Arena, Block, Expression, ImageQuery, Scalar, Span, Statement};

    for (_, function) in module.functions.iter_mut() {
        // glslang appends the parameter types to names, here just `(`.
        let Some(sampler) = function
            .name
            .as_deref()
            .and_then(|name| name.strip_prefix(LAYERS)?.strip_suffix('('))
        else {
            continue;
        };
        let mut globals = module.global_variables.iter();
        let Some((texture, _)) = globals.find(|(_, variable)| {
            let name = variable.name.as_deref();
            name.and_then(|name| name.strip_prefix("lp_t_")) == Some(sampler)
        }) else {
            continue;
        };
        let span = Span::UNDEFINED;
        let mut expressions = Arena::new();
        let image = expressions.append(Expression::GlobalVariable(texture), span);
        let computed = expressions.len();
        let query = ImageQuery::NumLayers;
        let layers = expressions.append(Expression::ImageQuery { image, query }, span);
        let target = Scalar::I32;
        let count = expressions.append(
            Expression::As {
                expr: layers,
                target,
            },
            span,
        );
        let mut body = Block::new();
        body.push(Statement::Emit(expressions.range_from(computed)), span);
        body.push(Statement::Return { value: Some(count) }, span);
        function.expressions = expressions;
        function.named_expressions.clear();
        function.local_variables = Arena::new();
        function.body = body;
    }
}

/// Moves each texture and its sampler to the bindings of its slot. A stage has
/// only the samplers it uses, numbered without gaps, and the splitter leaves
/// every sampler right behind its texture.
fn bind_samplers(module: &mut naga::Module, samplers: &[(String, u32)]) -> Result<(), String> {
    let mut slots: FxHashMap<u32, u32> = FxHashMap::default();
    for (_, variable) in module.global_variables.iter() {
        if let (Some(binding), Some(name)) = (&variable.binding, &variable.name)
            && let Some((_, slot)) = samplers.iter().find(|(sampler, _)| sampler == name)
        {
            slots.insert(binding.binding, 2 * slot);
            slots.insert(binding.binding + 1, 2 * slot + 1);
        }
    }
    for (_, variable) in module.global_variables.iter_mut() {
        if let Some(binding) = &mut variable.binding
            && binding.group == 2
        {
            binding.binding = *slots
                .get(&binding.binding)
                .ok_or_else(|| format!("binding {} belongs to no sampler", binding.binding))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every backend must accept a module.
    const BACKENDS: [Backend; 3] = [Backend::Msl, Backend::Hlsl, Backend::Spirv];

    struct Program<'a> {
        name: &'a str,
        kind: ProgramKind,
        vertex: &'a str,
        fragment: &'a str,
        outputs: &'a [u8],
        formats: &'a [Format],
        alpha_test: Option<AlphaTest>,
        clamps: bool,
        mipmapped: bool,
    }

    impl Default for Program<'_> {
        fn default() -> Self {
            Self {
                name: "composite",
                kind: ProgramKind::FullScreen,
                vertex: "#version 130\nout vec2 uv;\nvoid main() { gl_Position = ftransform(); uv = gl_MultiTexCoord0.xy; }",
                fragment: "#version 130\nin vec2 uv;\nvoid main() { gl_FragData[0] = vec4(uv, 0.0, 1.0); }",
                outputs: &[0],
                formats: &[],
                alpha_test: None,
                clamps: false,
                mipmapped: false,
            }
        }
    }

    impl Program<'_> {
        fn translate_for(&self, backend: Backend) -> Result<DrawModules, PackError> {
            let macros = Macros::new();
            let images = BTreeMap::new();
            let source = DrawSource {
                name: self.name,
                vertex: self.vertex,
                fragment: self.fragment,
                kind: self.kind,
                outputs: self.outputs,
                formats: self.formats,
                alpha_test: self.alpha_test,
                hardware_shadows: [false; 2],
                macros: &macros,
                images: &images,
                clamps: &|_| self.clamps,
                mipmapped: &|_| self.mipmapped,
            };
            draw(&source, backend)
        }

        /// The modules for the last backend.
        fn try_translate(&self) -> Result<DrawModules, PackError> {
            let mut modules = None;
            for backend in BACKENDS {
                modules = Some(self.translate_for(backend)?);
            }
            Ok(modules.unwrap())
        }

        fn translate(&self) -> DrawModules {
            self.try_translate()
                .unwrap_or_else(|error| panic!("{error}"))
        }
    }

    fn entry(wgsl: &str) -> rune_wgsl::EntryPointInfo {
        rune_wgsl::parse_and_validate(wgsl)
            .unwrap()
            .entry_point("main")
            .unwrap()
            .clone()
    }

    fn sorted(mut locations: Vec<u32>) -> Vec<u32> {
        locations.sort_unstable();
        locations
    }

    fn names(layout: &Layout) -> Vec<&str> {
        layout.uniforms.iter().map(|u| u.name.as_str()).collect()
    }

    #[test]
    fn a_terrain_program_of_version_120_reads_the_scene_attributes() {
        let modules = Program {
            name: "gbuffers_terrain",
            kind: ProgramKind::Scene,
            vertex: "#version 120
                attribute vec4 mc_Entity;
                varying vec2 texcoord;
                varying vec4 tint;
                varying float id;
                void main() {
                    gl_Position = ftransform();
                    texcoord = (gl_TextureMatrix[0] * gl_MultiTexCoord0).st;
                    tint = gl_Color;
                    id = mc_Entity.x;
                }",
            fragment: "#version 120
                uniform sampler2D texture;
                varying vec2 texcoord;
                varying vec4 tint;
                varying float id;
                void main() {
                    vec4 sample = texture2D(texture, texcoord) * tint;
                    gl_FragData[0] = sample + id;
                }",
            alpha_test: Some(AlphaTest {
                compare: Compare::Greater,
                reference: 0.1,
            }),
            ..Program::default()
        }
        .translate();
        let vertex = entry(&modules.vertex);
        // Position, UV, normal for the layer cut, colour, light and ID.
        assert_eq!(sorted(vertex.input_locations), [0, 1, 2, 3, 4, 8]);
        assert_eq!(entry(&modules.fragment).output_locations, [0]);
        assert_eq!(modules.written_outputs, 1);
        assert_eq!(
            names(&modules.layout),
            ["gbufferModelView", "gbufferProjection"]
        );
        assert_eq!(modules.layout.textures.len(), 1);
        assert_eq!(modules.layout.textures[0].name, "texture");
        assert!(modules.fragment.contains("discard"));
    }

    #[test]
    fn only_legacy_outputs_are_alpha_tested() {
        let discards = |fragment: &str| {
            let modules = Program {
                fragment,
                alpha_test: Some(AlphaTest {
                    compare: Compare::Greater,
                    reference: 0.25,
                }),
                ..Program::default()
            }
            .translate();
            modules.fragment.contains("discard")
        };
        assert!(discards(
            "#version 130\nin vec2 uv;\nvoid main() { gl_FragData[0] = uv.xyxy; }"
        ));
        assert!(discards(
            "#version 130\nin vec2 uv;\nvoid main() { gl_FragColor = uv.xyxy; }"
        ));
        assert!(!discards(
            "#version 330\nin vec2 uv;\nlayout(location = 0) out vec4 data;\n\
             void main() { data = uv.xyxy; }"
        ));
    }

    #[test]
    fn shadow_programs_use_the_light_matrices() {
        let modules = Program {
            name: "shadow",
            kind: ProgramKind::Scene,
            outputs: &[],
            ..Program::default()
        }
        .translate();
        assert_eq!(
            names(&modules.layout),
            ["shadowModelView", "shadowProjection"]
        );
        assert!(entry(&modules.fragment).output_locations.is_empty());
        assert_eq!(modules.written_outputs, 0);
    }

    #[test]
    fn matrices_and_structures_pass_between_stages_and_missing_inputs_read_zero() {
        let modules = Program {
            vertex: "#version 330 compatibility
                struct Light { vec3 color; float power[2]; };
                out mat3 basis; flat out Light light; flat out int id; out vec4 unread;
                void main() {
                    gl_Position = ftransform();
                    basis = mat3(1.0);
                    light = Light(vec3(1.0), float[2](0.5, 0.25));
                    id = gl_VertexID;
                    unread = vec4(1.0);
                }",
            fragment: "#version 330 compatibility
                struct Light { vec3 color; float power[2]; };
                in mat3 basis; flat in Light light; flat in int id; in vec3 missing;
                layout(location = 0) out vec3 color;
                void main() { color = basis * light.color * light.power[1] + float(id) + missing; }",
            ..Program::default()
        }
        .translate();
        let vertex = sorted(entry(&modules.vertex).output_locations);
        let fragment = sorted(entry(&modules.fragment).input_locations);
        assert_eq!(vertex, fragment);
        // Nine smooth floats, five flat ones and an integer.
        assert_eq!(vertex, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn full_screen_programs_need_no_vertex_buffer_or_host_data() {
        let modules = Program::default().translate();
        assert!(entry(&modules.vertex).input_locations.is_empty());
        assert_eq!(modules.layout, Layout::default());
        assert!(!modules.vertex.contains("@group"));
    }

    #[test]
    fn hardware_shadows_compare_and_textures_share_numbers_between_stages() {
        let modules = Program {
            vertex: "#version 120
                uniform sampler2D noisetex;
                varying vec2 uv;
                void main() { gl_Position = ftransform(); uv = texture2D(noisetex, vec2(0.5)).xy; }",
            fragment: "#version 120
                uniform sampler2D colortex0;
                uniform sampler2DShadow shadowtex0;
                varying vec2 uv;
                float lit(sampler2DShadow sampler, vec3 position) { return shadow2D(sampler, position).x; }
                void main() { gl_FragColor = texture2D(colortex0, uv) * lit(shadowtex0, vec3(uv, 0.5)); }",
            ..Program::default()
        }
        .translate();
        let slots: Vec<(&str, u32, Sampling)> = modules
            .layout
            .textures
            .iter()
            .map(|slot| (slot.name.as_str(), slot.binding, slot.sampling))
            .collect();
        assert_eq!(
            slots,
            [
                ("noisetex", 0, Sampling::Float),
                ("colortex0", 2, Sampling::Float),
                ("shadowtex0", 4, Sampling::Compare),
            ]
        );
        let fragment = rune_wgsl::parse_and_validate(&modules.fragment).unwrap();
        let mut bindings: Vec<_> = fragment
            .globals()
            .iter()
            .filter_map(|g| g.binding)
            .collect();
        bindings.sort_unstable();
        assert_eq!(bindings, [2, 3, 4, 5]);
    }

    #[test]
    fn functions_get_a_copy_for_each_set_of_samplers() {
        let modules = Program {
            fragment: "#version 120
                uniform sampler2D noisetex;
                uniform sampler2DShadow shadowtex0;
                uniform sampler2DShadow shadowtex1;
                varying vec2 uv;
                float lit(sampler2DShadow map, vec3 p);
                float soft(sampler2DShadow map, sampler2D noise, vec3 p) {
                    return lit(map, p + texture2D(noise, p.xy).xyz);
                }
                float lit(sampler2DShadow map, vec3 p) { return shadow2D(map, p).x; }
                void main() {
                    vec3 p = vec3(uv, 0.5);
                    gl_FragColor = vec4(soft(shadowtex0, noisetex, p), lit(shadowtex1, p), uv);
                }",
            ..Program::default()
        }
        .translate();
        let textures = &modules.layout.textures;
        let samplings: Vec<_> = textures.iter().map(|slot| slot.sampling).collect();
        assert_eq!(
            samplings,
            [Sampling::Float, Sampling::Compare, Sampling::Compare]
        );
    }

    #[test]
    fn linux_reads_volumes_as_slices() {
        let program = Program {
            fragment: "#version 330 compatibility
                uniform sampler3D volume;
                uniform usampler3D ids;
                in vec2 uv;
                vec4 blurred(sampler3D map, vec3 p) {
                    return texture(map, p) + texture(map, p, 1.0) + textureLod(map, p, 0.0);
                }
                void main() {
                    ivec3 size = textureSize(volume, 0);
                    gl_FragData[0] = blurred(volume, vec3(uv, 0.3));
                    gl_FragData[0] += texelFetch(volume, size - 1, 0);
                    gl_FragData[0] += vec4(texture(ids, vec3(uv, 0.5)));
                }",
            ..Program::default()
        };
        for (backend, dimension) in [
            (Backend::Msl, Dimension::D3),
            (Backend::Hlsl, Dimension::D3),
            (Backend::Spirv, Dimension::Slices),
        ] {
            let modules = program
                .translate_for(backend)
                .unwrap_or_else(|error| panic!("{error}"));
            let textures = &modules.layout.textures;
            assert!(textures.iter().all(|slot| slot.dimension == dimension));
            // The placeholder count of 0 would compile too.
            let counts = modules.fragment.contains("textureNumLayers");
            assert_eq!(counts, dimension == Dimension::Slices);
        }
    }

    #[test]
    fn scene_programs_may_use_the_names_iris_declares() {
        let modules = Program {
            name: "gbuffers_line",
            kind: ProgramKind::Scene,
            vertex: "#version 150 compatibility
                out float fade;
                void main() {
                    vec4 end = vec4(vaPosition + vaNormal, 1.0);
                    gl_Position = projectionMatrix * modelViewMatrix * end;
                    fade = mc_chunkFade;
                }",
            fragment: "#version 150 compatibility
                in float fade;
                void main() { gl_FragData[0] = vec4(fade * mc_chunkFade); }",
            ..Program::default()
        }
        .translate();
        assert_eq!(
            names(&modules.layout),
            ["gbufferModelView", "gbufferProjection"]
        );
    }

    #[test]
    fn remainders_of_signed_vectors_stay_32_bits_wide() {
        let modules = Program {
            fragment: "#version 130
                in vec2 uv;
                void main() {
                    ivec2 texel = ivec2(gl_FragCoord.xy);
                    gl_FragData[0] = vec4(texel % 4, texel.y % 3, uv.x);
                }",
            ..Program::default()
        }
        .translate();
        assert!(!modules.fragment.contains("i64"));
    }

    #[test]
    fn initialisers_may_depend_on_uniforms_and_inputs() {
        let modules = Program {
            fragment: "#version 130
                uniform float viewWidth;
                in vec2 uv;
                const float half_width = viewWidth * 0.5;
                float edges[] = float[](uv.x, half_width, 2.0);
                float unused = undeclared_function(1.0);
                float broken() { return undeclared; }
                void main() { gl_FragData[0] = vec4(edges[0] + edges[2]); }",
            ..Program::default()
        }
        .translate();
        assert_eq!(names(&modules.layout), ["viewWidth"]);
    }

    #[test]
    fn outputs_past_the_last_buffer_are_dropped() {
        let modules = Program {
            fragment: "#version 120
                varying vec2 uv;
                void main() {
                    gl_FragData[0] = vec4(1.0);
                    gl_FragData[1] = vec4(0.5);
                    gl_FragData[2] = vec4(uv, 0.0, 0.0);
                }",
            outputs: &[3, 1],
            ..Program::default()
        }
        .translate();
        assert_eq!(sorted(entry(&modules.fragment).output_locations), [0, 1]);
        assert_eq!(modules.written_outputs, 0b11);
    }

    #[test]
    fn output_mask_skips_depth_and_unwritten_locations() {
        let modules = Program {
            fragment: "#version 330
                layout(location = 2) out vec4 tint;
                void main() { gl_FragDepth = 0.5; tint = vec4(1.0); }",
            outputs: &[5, 0, 3],
            ..Program::default()
        }
        .translate();
        assert_eq!(modules.written_outputs, 0b100);
    }

    #[test]
    fn declared_outputs_fill_the_gaps_between_explicit_locations() {
        let macros = Macros::new();
        let declared = |source: &str| declared_outputs("final", source, &macros).unwrap();
        assert_eq!(
            declared(
                "#version 330
                layout(location = 1) out vec4 a; out vec4 b; out vec4 outColor3; out vec4 c;
                void main() { a = b = c = outColor3 = vec4(1.0); }"
            ),
            [0, 1, 2, 3]
        );
        assert_eq!(
            declared("#version 120\nvoid main() { gl_FragColor = vec4(1.0); }"),
            [0]
        );
    }

    #[test]
    fn constants_that_divide_by_zero_stay_finite() {
        let modules = Program {
            fragment: "#version 130
                const float falloff = -1.0 / 0.0; const float none = 0.0 / 0.0;
                in vec2 uv;
                void main() { gl_FragData[0] = vec4(exp2(uv.x * falloff), uv.y * none, 0.0, 1.0); }",
            ..Program::default()
        }
        .translate();
        assert!(
            modules
                .fragment
                .contains("-340282350000000000000000000000000000000f")
        );
    }

    #[test]
    fn a_parameter_may_have_the_name_of_a_vector_uniform() {
        Program {
            fragment: "#version 130
                uniform vec3 light; uniform mat3 turn;
                vec3 turned = turn * light;
                float facing(vec3 light, vec3 normal) { return dot(turn * light, normal); }
                void main() { gl_FragData[0] = vec4(turned, facing(light, turned)); }",
            ..Program::default()
        }
        .translate();
    }

    #[test]
    fn uniforms_follow_std140() {
        let modules = Program {
            fragment: "#version 130
                uniform float a = 0.5; uniform vec3 b; uniform float c; uniform mat4 d;
                uniform float e[3]; uniform bool f = true; uniform mat3 g; uniform ivec2 h = ivec2(1, 2);
                uniform vec4 unused;
                void main() {
                    gl_FragData[0] = d * vec4(b, a + c) + e[int(a)] + (f ? 1.0 : 0.0);
                    gl_FragData[0].xyz *= g * vec3(h, 1.0);
                }",
            ..Program::default()
        }
        .translate();
        let fields: Vec<_> = modules
            .layout
            .uniforms
            .iter()
            .map(|u| (u.name.as_str(), u.offset, u.array))
            .collect();
        assert_eq!(
            fields,
            [
                ("a", 0, None),
                ("b", 16, None),
                ("c", 32, None),
                ("d", 48, None),
                ("e", 112, Some((3, 16))),
                ("f", 160, None),
                ("g", 176, None),
                ("h", 224, None),
            ]
        );
        assert_eq!(modules.layout.uniform_size, 240);
        let defaults: Vec<_> = modules.layout.uniforms.iter().map(|u| u.default).collect();
        assert_eq!(defaults[0], Some([0.5, 0.0, 0.0, 0.0]));
        assert_eq!(defaults[5], Some([1.0, 0.0, 0.0, 0.0]));
        assert_eq!(defaults[7], Some([1.0, 2.0, 0.0, 0.0]));
        // The WGSL compiler must place every member where the host writes it.
        let wgsl = rune_wgsl::parse_and_validate(&modules.fragment).unwrap();
        let block = wgsl.struct_layout("LpUniforms").unwrap();
        let offsets: Vec<u32> = block.fields.iter().map(|field| field.offset).collect();
        assert_eq!(offsets[..4], [0, 16, 32, 48]);
    }

    fn compute_source(source: &str, images: &[(&str, Format)]) -> Result<ComputeModule, PackError> {
        compute_for(source, images, Backend::Msl)
    }

    fn compute_for(
        source: &str,
        images: &[(&str, Format)],
        backend: Backend,
    ) -> Result<ComputeModule, PackError> {
        let macros = Macros::new();
        let images = images
            .iter()
            .map(|(name, format)| ((*name).to_owned(), *format))
            .collect();
        compute(
            &ComputeSource {
                name: "deferred_a",
                source,
                groups: WorkGroups::Relative([1.0, 1.0]),
                macros: &macros,
                images: &images,
                clamps: &|_| false,
            },
            backend,
        )
    }

    #[test]
    fn values_for_wide_normalized_formats_are_quantized() {
        let drawn = |formats: &[Format]| {
            Program {
                formats,
                ..Program::default()
            }
            .translate()
            .fragment
        };
        let plain = drawn(&[]);
        assert_eq!(drawn(&[Format::Rgba8]), plain);
        assert_eq!(drawn(&[Format::Rgba16f]), plain);
        for (format, steps) in [
            (Format::Rgba16, "65535"),
            (Format::Rg16Snorm, "32767"),
            (Format::R8Snorm, "127"),
        ] {
            let wide = drawn(&[format]);
            assert!(wide.contains(steps), "{wide}");
            // Comparisons that fast math drops do not count as a NaN test.
            assert!(wide.contains("bitcast<"), "{wide}");
        }

        let source = "#version 430
            layout(local_size_x = 1) in;
            writeonly uniform image2D target;
            void main() { imageStore(target, ivec2(0), vec4(gl_GlobalInvocationID, 1.0)); }";
        for backend in BACKENDS {
            let stored = |format: Format| {
                compute_for(source, &[("target", format)], backend)
                    .unwrap_or_else(|error| panic!("{error}"))
                    .source
            };
            assert!(stored(Format::Rgba16).contains("65535"));
            assert!(!stored(Format::Rgba16f).contains("65535"));
        }
    }

    #[test]
    fn the_shadow_distance_is_a_uniform_and_sizes_keep_its_source_value() {
        let modules = Program {
            fragment: "#version 130
                const float shadowDistance = 128.0;
                const float bias = 1.0 - 25.6 / shadowDistance;
                const int cascades = int(shadowDistance) / 64;
                in vec2 uv;
                float weights[cascades];
                float fade(const float range) {
                    const float scale = bias * 2.0;
                    const int count = cascades + 1;
                    float steps[count];
                    steps[cascades] = scale;
                    switch (int(range)) {
                        case int(shadowDistance): return 0.0;
                        default: break;
                    }
                    return range / shadowDistance * steps[count - 1];
                }
                void main() {
                    weights[0] = fade(uv.x);
                    gl_FragData[0] = vec4(weights[0]);
                }",
            ..Program::default()
        }
        .translate();
        assert_eq!(names(&modules.layout), ["shadowDistance"]);
        let default = modules.layout.uniforms[0].default;
        assert_eq!(default, Some([128.0, 0.0, 0.0, 0.0]));

        let unused = Program {
            fragment: "#version 130
                const float shadowDistance = 128.0;
                in vec2 uv;
                void main() { gl_FragData[0] = vec4(uv, 0.0, 1.0); }",
            ..Program::default()
        }
        .translate();
        assert_eq!(unused.layout, Layout::default());
    }

    #[test]
    fn sliced_volumes_repeat_unless_their_texture_clamps() {
        let fragment = |clamps: bool| {
            Program {
                fragment: "#version 330 compatibility
                    uniform sampler3D volume;
                    in vec2 uv;
                    void main() { gl_FragData[0] = texture(volume, vec3(uv, 2.0)); }",
                clamps,
                ..Program::default()
            }
            .translate()
            .fragment
        };
        assert!(fragment(false).contains("fract("));
        assert!(!fragment(true).contains("fract("));
    }

    fn hlsl(wgsl: &str) -> String {
        rune_wgsl::compile_to_hlsl(wgsl, &Default::default())
            .unwrap()
            .source
    }

    #[test]
    fn direct3d_stages_declare_what_they_share_in_the_same_order() {
        let modules = Program {
            vertex: "#version 130
                out vec2 uv;
                flat out int id;
                out vec4 tint;
                void main() {
                    gl_Position = ftransform();
                    uv = gl_MultiTexCoord0.xy;
                    id = 3;
                    tint = gl_Color;
                }",
            fragment: "#version 130
                in vec2 uv;
                flat in int id;
                in vec4 tint;
                void main() {
                    float side = gl_FrontFacing ? gl_FragCoord.x : 0.0;
                    gl_FragData[0] = vec4(side, float(id), uv) * tint;
                }",
            ..Program::default()
        }
        .translate_for(Backend::Hlsl)
        .unwrap_or_else(|error| panic!("{error}"));
        let semantics = |text: &str| -> Vec<String> {
            text.split(" : ")
                .skip(1)
                .map(|rest| rest.split([',', ';', ')']).next().unwrap().to_owned())
                .filter(|semantic| !semantic.starts_with("SV_Target"))
                .collect()
        };
        let (vertex, fragment) = (hlsl(&modules.vertex), hlsl(&modules.fragment));
        let structs = vertex.split("struct ");
        let output = structs
            .filter_map(|text| text.split("};").next())
            .find(|text| text.contains("TEXCOORD"))
            .unwrap();
        let input = fragment
            .lines()
            .find(|line| line.contains(" main("))
            .unwrap();
        let mut shared = semantics(output);
        assert_eq!(shared.len(), 4, "{output}");
        shared.push("SV_IsFrontFace".to_owned());
        assert_eq!(semantics(input), shared);
    }

    #[test]
    fn direct3d_shaders_declare_the_constructors_they_call() {
        let vertex = hlsl(
            &Program::default()
                .translate_for(Backend::Hlsl)
                .unwrap()
                .vertex,
        );
        for call in vertex.split("_ctor_").skip(1) {
            let name = call.split('(').next().unwrap();
            let declaration = format!("{name} _ctor_{name}(");
            assert!(vertex.contains(&declaration), "{name} in {vertex}");
        }
    }

    #[test]
    fn direct3d_looks_for_a_level_only_in_textures_with_mipmaps() {
        let implicit = |mipmapped: bool, backend: Backend| {
            let modules = Program {
                fragment: "#version 130
                    uniform sampler2D colortex0;
                    in vec2 uv;
                    void main() {
                        gl_FragData[0] = texture(colortex0, uv) + texture(colortex0, uv, 1.0);
                    }",
                mipmapped,
                ..Program::default()
            }
            .translate_for(backend)
            .unwrap_or_else(|error| panic!("{error}"));
            let calls = ["textureSample(", "textureSampleBias("];
            calls.map(|call| modules.fragment.contains(call))
        };
        assert_eq!(implicit(false, Backend::Hlsl), [false; 2]);
        assert_eq!(implicit(true, Backend::Hlsl), [true; 2]);
        assert_eq!(implicit(false, Backend::Msl), [true; 2]);
    }

    #[test]
    fn direct3d_loops_are_plain_unless_they_skip_rounds() {
        let has_nested_loop = |skip: &str| {
            let fragment = format!(
                "#version 130
                in vec2 uv;
                void main() {{
                    float sum = 0.0;
                    for (int i = 0; i < 4; ++i) {{
                        {skip}
                        sum += uv.x * float(i);
                    }}
                    int j = 0;
                    do {{ sum += uv.y; }} while (++j < 4);
                    gl_FragData[0] = vec4(sum);
                }}"
            );
            let program = Program {
                fragment: &fragment,
                ..Program::default()
            };
            let modules = program.translate_for(Backend::Hlsl);
            let fragment = modules.unwrap_or_else(|error| panic!("{error}")).fragment;
            assert_eq!(fragment.matches("loop {").count(), 2, "{fragment}");
            hlsl(&fragment).contains("while (false)")
        };
        assert!(!has_nested_loop(""));
        assert!(has_nested_loop("if (uv.x > float(i)) continue;"));
    }

    #[test]
    fn direct3d_functions_are_not_hidden_by_variables() {
        let modules = Program {
            fragment: "#version 130
                in vec2 uv;
                float lerp = 0.5;
                float shade(float frac) { return mix(fract(frac), 1.0, lerp); }
                void main() {
                    vec2 frac = fract(uv);
                    gl_FragData[0] = vec4(frac, shade(frac.x), 1.0);
                }",
            ..Program::default()
        }
        .translate_for(Backend::Hlsl)
        .unwrap_or_else(|error| panic!("{error}"));
        let fragment = hlsl(&modules.fragment);
        for function in ["frac", "lerp"] {
            assert!(fragment.contains(&format!("{function}(")), "{fragment}");
            for end in [" =", ";", ",", ")"] {
                let variable = format!(" {function}{end}");
                assert!(!fragment.contains(&variable), "{variable} in {fragment}");
            }
        }
    }

    #[test]
    fn only_metal_writes_to_volumes() {
        let source = "#version 430
            layout(local_size_x = 4, local_size_y = 4, local_size_z = 4) in;
            layout(rgba16f) writeonly uniform image3D voxels;
            void main() { imageStore(voxels, ivec3(gl_GlobalInvocationID), vec4(1.0)); }";
        assert!(compute_for(source, &[], Backend::Msl).is_ok());
        for backend in [Backend::Hlsl, Backend::Spirv] {
            let error = compute_for(source, &[], backend).unwrap_err();
            assert!(error.message.contains("`voxels`"), "{error}");
        }
    }

    #[test]
    fn only_metal_gets_replacements_for_functions_it_lacks() {
        let source = "#version 450
            layout(local_size_x = 1) in;
            layout(rgba16f) writeonly uniform image2D target;
            void main() {
                uvec2 id = gl_GlobalInvocationID.xy;
                ivec3 bits = bitCount(ivec3(id, 1)) + findLSB(ivec3(id, 1)) + findMSB(ivec3(id, 1));
                uint packed = packUnorm4x8(vec4(id, id)) ^ packHalf2x16(vec2(id))
                    ^ bitfieldExtract(bitfieldReverse(id.x), 4, 8) ^ packSnorm2x16(vec2(id));
                bits.x = bitfieldInsert(bits.x, bits.y, 3, 5);
                vec2 pair = unpackHalf2x16(packed) + unpackUnorm2x16(packed);
                vec3 side = faceforward(vec3(pair, 1.0), vec3(bits), unpackSnorm4x8(packed).xyz);
                imageStore(target, ivec2(id), vec4(side, 1.0));
            }";
        let missing = [
            "countOneBits(",
            "firstTrailingBit(",
            "firstLeadingBit(",
            "pack4x8unorm(",
            "pack2x16float(",
            "extractBits(",
            "reverseBits(",
            "pack2x16snorm(",
            "insertBits(",
            "unpack2x16float(",
            "unpack2x16unorm(",
            "faceForward(",
            "unpack4x8snorm(",
        ];
        for backend in BACKENDS {
            let module =
                compute_for(source, &[], backend).unwrap_or_else(|error| panic!("{error}"));
            for function in missing {
                assert_eq!(
                    module.source.contains(function),
                    backend != Backend::Msl,
                    "{function} for {backend:?} in {}",
                    module.source
                );
            }
        }

        let derivatives = Program {
            fragment: "#version 450
                in vec2 uv;
                void main() { gl_FragData[0] = vec4(dFdxFine(uv), fwidthCoarse(uv)); }",
            ..Program::default()
        };
        let drawn = |backend| derivatives.translate_for(backend).unwrap().fragment;
        assert!(drawn(Backend::Spirv).contains("dpdxFine("));
        let metal = drawn(Backend::Msl);
        assert!(
            metal.contains("dpdx(") && metal.contains("fwidth("),
            "{metal}"
        );
    }

    #[test]
    fn metal_keeps_functions_that_constants_call() {
        let program = Program {
            fragment: "#version 330
                const float size = length(vec2(3.0, 4.0));
                const int count = int(distance(size, 2.0));
                in vec2 uv;
                float weights[count];
                void main() {
                    float inner[int(length(size))];
                    weights[2] = length(uv.x) + distance(uv, vec2(size));
                    inner[4] = distance(uv.x, size);
                    gl_FragData[0] = vec4(weights[2] + inner[4]);
                }",
            ..Program::default()
        };
        let drawn = program.translate().fragment;
        assert!(drawn.contains("array<f32, 3>") && drawn.contains("array<f32, 5>"));
        let metal = program.translate_for(Backend::Msl).unwrap().fragment;
        assert!(
            metal.contains("lp_length") && metal.contains("lp_distance"),
            "{metal}"
        );
    }

    #[test]
    fn a_function_the_pack_defines_is_not_replaced() {
        // Built in since GLSL 400.
        let program = Program {
            fragment: "#version 330
                in vec2 uv;
                float packUnorm4x8(vec4 v) { return v.x * 77.0; }
                void main() { gl_FragData[0] = vec4(packUnorm4x8(uv.xyxy)); }",
            ..Program::default()
        };
        let metal = program.translate_for(Backend::Msl).unwrap().fragment;
        assert!(metal.contains("77") && !metal.contains("255"), "{metal}");
    }

    fn webgpu_stage(stage: Stage, glsl: &str, layout: &Layout) -> Result<(), Failure> {
        let words = compiler::compile(stage, glsl).unwrap();
        wgsl(stage, &words, &[], |_| {}, Some(layout)).map(drop)
    }

    #[test]
    fn webgpu_counts_fragment_builtins_but_not_position_against_varyings() {
        let fragment = |count, value: &str| {
            let mut glsl = String::from("#version 450\nlayout(location=0) out vec4 color;\n");
            for i in 0..count {
                writeln!(glsl, "layout(location={i}) in vec4 v{i};").unwrap();
            }
            writeln!(glsl, "void main() {{ color = {value};").unwrap();
            for i in 0..count {
                writeln!(glsl, "color += v{i};").unwrap();
            }
            glsl.push('}');
            webgpu_stage(Stage::Fragment, &glsl, &Layout::default())
        };
        fragment(16, "gl_FragCoord").unwrap();
        let facing = "gl_FrontFacing ? gl_FragCoord : -gl_FragCoord";
        fragment(15, facing).unwrap();
        let (step, message) = fragment(16, facing).unwrap_err();
        assert_eq!(step, "webgpu");
        assert!(
            message.contains("maxInterStageShaderVariables"),
            "{message}"
        );
        let samples = "vec4(gl_FrontFacing ? float(gl_SampleID) : 0.0)";
        fragment(14, samples).unwrap();
        let (step, _) = fragment(15, samples).unwrap_err();
        assert_eq!(step, "webgpu");
    }

    #[test]
    fn webgpu_vertex_reads_require_read_only_bindings_in_the_shared_layout() {
        let mut layout = Layout {
            buffers: vec![BufferSlot {
                index: 2,
                binding: 0,
                read_only: false,
            }],
            ..Layout::default()
        };
        let vertex = "#version 450
            layout(std430, set=3, binding=0) readonly buffer Positions { vec4 position; };
            void main() { gl_Position = position; }";
        let (step, message) = webgpu_stage(Stage::Vertex, vertex, &layout).unwrap_err();
        assert_eq!(step, "webgpu");
        assert!(message.contains("buffer 2"), "{message}");
        let unused = vertex.replace("gl_Position = position", "gl_Position = vec4(0.0)");
        webgpu_stage(Stage::Vertex, &unused, &layout).unwrap();
        layout.buffers[0].read_only = true;
        webgpu_stage(Stage::Vertex, vertex, &layout).unwrap();
    }

    #[test]
    fn webgpu_checks_read_write_access_after_storage_format_widening() {
        let check = |source| {
            let module = compute_for(source, &[], Backend::Spirv).unwrap();
            webgpu_images(&module.layout.images)
        };
        let error = check(
            "#version 430
            layout(local_size_x = 1) in;
            layout(rgba16f) uniform image2D history;
            void main() {
                ivec2 p = ivec2(gl_GlobalInvocationID.xy);
                imageStore(history, p, imageLoad(history, p) + vec4(1.0));
            }",
        )
        .unwrap_err();
        assert!(
            error.contains("history") && error.contains("RGBA16F"),
            "{error}"
        );
        check(
            "#version 430
            layout(local_size_x = 1) in;
            layout(rgba16f) uniform image2D previous;
            layout(rgba16f) uniform image2D target;
            layout(r8ui) uniform uimage2D counter;
            void main() {
                ivec2 p = ivec2(gl_GlobalInvocationID.xy);
                imageStore(target, p, imageLoad(previous, p));
                imageStore(counter, p, imageLoad(counter, p) + uvec4(1u));
            }",
        )
        .unwrap();
    }

    #[test]
    fn workgroup_storage_counts_only_used_arrays_with_padded_vec3_stride() {
        let module = compute_source(
            "#version 430
            layout(local_size_x = 256) in;
            shared vec3 scratch[256][9];
            shared vec4 unused[256];
            void main() { scratch[gl_LocalInvocationIndex][0] = vec3(1.0); }",
            &[],
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(module.workgroup_bytes, 36_864);
    }

    #[test]
    fn workgroup_storage_rounds_each_variable_separately() {
        let module = compute_source(
            "#version 430
            layout(local_size_x = 1) in;
            shared float a;
            shared float b;
            void main() { a = 1.0; b = a; }",
            &[],
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(module.workgroup_bytes, 32);
    }

    #[test]
    fn compute_programs_bind_images_before_buffers() {
        let source = "#version 430
            const int size = 4;
            layout(local_size_x = size * 2, local_size_y = 8) in;
            writeonly uniform image2D target;
            layout(r8ui) uniform uimage2D mask;
            layout(std430, binding = 2) buffer Exposure { float average; float history[]; } exposure;
            uniform float frameTime;
            void main() {
                ivec2 texel = ivec2(gl_GlobalInvocationID.xy);
                exposure.average = mix(exposure.average, exposure.history[0], frameTime);
                imageStore(target, texel, vec4(imageLoad(mask, texel)));
            }";
        assert_eq!(
            compute_source(source, &[]).unwrap_err().message,
            "compute rewrite: image `target` has no format"
        );
        let module = compute_source(source, &[("target", Format::Rgba16f)])
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(module.local_size, [8, 8, 1]);
        let images: Vec<_> = module
            .layout
            .images
            .iter()
            .map(|slot| (slot.binding, slot.format, slot.access))
            .collect();
        assert_eq!(
            images,
            [
                (0, Format::Rgba16f, Access::Write),
                (1, Format::R32ui, Access::Read),
            ]
        );
        assert_eq!(
            module.layout.buffers,
            [BufferSlot {
                index: 2,
                binding: 2,
                read_only: false,
            }]
        );
    }

    #[test]
    fn image_atomics_are_an_error_that_names_the_function() {
        let error = compute_source(
            "#version 430
            layout(local_size_x = 1) in;
            layout(r32ui) uniform uimage2D voxels;
            void main() { imageAtomicMax(voxels, ivec2(0), 1u); }",
            &[],
        )
        .unwrap_err();
        assert!(error.message.contains("imageAtomicMax"), "{error}");
    }

    #[test]
    fn compiler_errors_name_the_stage_the_step_and_the_source_line() {
        let error = Program {
            fragment: "#version 130\n\n#define value missing_name\nvoid main() {\n    gl_FragData[0] = value;\n}",
            ..Program::default()
        }
        .try_translate()
        .unwrap_err();
        assert_eq!(error.origin, "composite");
        assert!(error.message.starts_with("fragment glslang: "), "{error}");
        assert!(error.message.contains("line 5: "), "{error}");
        assert!(error.message.contains("missing_name"), "{error}");
    }
}
