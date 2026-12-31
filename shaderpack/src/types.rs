//! What the renderer reads from a pack.

use std::collections::BTreeMap;
use std::fmt;

/// A pack problem worth showing to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct PackError {
    /// The program or file at fault, such as `composite3` or `shaders.properties`.
    pub origin: String,
    pub message: String,
}

impl PackError {
    pub fn new(origin: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for PackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.origin, self.message)
    }
}

impl std::error::Error for PackError {}

/// A colour buffer a pack draws to and samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Target {
    /// `colortexN`, including its legacy names.
    Color(u8),
    /// `shadowcolorN`.
    Shadow(u8),
}

impl Target {
    /// Resolves a sampler or property name, legacy aliases included.
    pub fn from_name(name: &str) -> Option<Self> {
        let index = |prefix: &str, limit: u8| {
            name.strip_prefix(prefix)
                .and_then(|digits| digits.parse().ok())
                .filter(|&index| index < limit)
        };
        Some(match name {
            "gcolor" => Self::Color(0),
            "gdepth" => Self::Color(1),
            "gnormal" => Self::Color(2),
            "composite" => Self::Color(3),
            "gaux1" => Self::Color(4),
            "gaux2" => Self::Color(5),
            "gaux3" => Self::Color(6),
            "gaux4" => Self::Color(7),
            "shadowcolor" => Self::Shadow(0),
            _ => {
                if let Some(index) = index("colortex", 32) {
                    Self::Color(index)
                } else {
                    Self::Shadow(index("shadowcolor", 8)?)
                }
            }
        })
    }
}

macro_rules! formats {
    ($($name:ident = $text:literal),* $(,)?) => {
        /// An OpenGL internal format a pack can request.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
        pub enum Format { $($name),* }

        impl Format {
            pub const ALL: &[Self] = &[$(Self::$name),*];

            /// The OptiFine spelling, such as `RGBA16F`.
            pub fn name(self) -> &'static str {
                match self { $(Self::$name => $text),* }
            }
        }
    };
}

formats! {
    R8 = "R8", Rg8 = "RG8", Rgb8 = "RGB8", Rgba8 = "RGBA8",
    R8Snorm = "R8_SNORM", Rg8Snorm = "RG8_SNORM", Rgb8Snorm = "RGB8_SNORM", Rgba8Snorm = "RGBA8_SNORM",
    R8i = "R8I", Rg8i = "RG8I", Rgb8i = "RGB8I", Rgba8i = "RGBA8I",
    R8ui = "R8UI", Rg8ui = "RG8UI", Rgb8ui = "RGB8UI", Rgba8ui = "RGBA8UI",
    R16 = "R16", Rg16 = "RG16", Rgb16 = "RGB16", Rgba16 = "RGBA16",
    R16Snorm = "R16_SNORM", Rg16Snorm = "RG16_SNORM", Rgb16Snorm = "RGB16_SNORM", Rgba16Snorm = "RGBA16_SNORM",
    R16f = "R16F", Rg16f = "RG16F", Rgb16f = "RGB16F", Rgba16f = "RGBA16F",
    R16i = "R16I", Rg16i = "RG16I", Rgb16i = "RGB16I", Rgba16i = "RGBA16I",
    R16ui = "R16UI", Rg16ui = "RG16UI", Rgb16ui = "RGB16UI", Rgba16ui = "RGBA16UI",
    R32f = "R32F", Rg32f = "RG32F", Rgb32f = "RGB32F", Rgba32f = "RGBA32F",
    R32i = "R32I", Rg32i = "RG32I", Rgb32i = "RGB32I", Rgba32i = "RGBA32I",
    R32ui = "R32UI", Rg32ui = "RG32UI", Rgb32ui = "RGB32UI", Rgba32ui = "RGBA32UI",
    R3G3B2 = "R3_G3_B2", Rgb5A1 = "RGB5_A1", Rgb10A2 = "RGB10_A2",
    R11fG11fB10f = "R11F_G11F_B10F", Rgb9E5 = "RGB9_E5",
}

impl Format {
    /// Accepts any letter case, plus the unsized `RGBA`, `RGB`, `RG` and `RED`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_uppercase();
        match text.as_str() {
            "RGBA" => return Some(Self::Rgba8),
            "RGB" => return Some(Self::Rgb8),
            "RG" => return Some(Self::Rg8),
            "RED" | "R" => return Some(Self::R8),
            _ => {}
        }
        Self::ALL
            .iter()
            .copied()
            .find(|format| format.name() == text)
    }

    /// The format a storage image really has. WebGPU stores fewer formats than OpenGL, so
    /// translated modules and allocated textures both widen to this one.
    pub fn storage(self) -> Self {
        match self {
            Self::R8 | Self::R8Snorm | Self::R16 | Self::R16Snorm | Self::R16f | Self::R32f => {
                Self::R32f
            }
            Self::R8i | Self::R16i | Self::R32i => Self::R32i,
            Self::R8ui | Self::R16ui | Self::R32ui => Self::R32ui,
            Self::Rg8 | Self::Rgb8 | Self::Rgba8 | Self::R3G3B2 | Self::Rgb5A1 => Self::Rgba8,
            Self::Rg8i | Self::Rgb8i | Self::Rgba8i => Self::Rgba8i,
            Self::Rg8ui | Self::Rgb8ui | Self::Rgba8ui => Self::Rgba8ui,
            Self::Rg16i | Self::Rgb16i | Self::Rgba16i => Self::Rgba16i,
            Self::Rg16ui | Self::Rgb16ui | Self::Rgba16ui => Self::Rgba16ui,
            // Packs split 16-bit channels into bit fields, which 16-bit floats lose.
            Self::Rg16 | Self::Rg16Snorm | Self::Rg32f => Self::Rg32f,
            Self::Rgb16
            | Self::Rgba16
            | Self::Rgb16Snorm
            | Self::Rgba16Snorm
            | Self::Rgb32f
            | Self::Rgba32f => Self::Rgba32f,
            Self::Rg32i => Self::Rg32i,
            Self::Rgb32i | Self::Rgba32i => Self::Rgba32i,
            Self::Rg32ui => Self::Rg32ui,
            Self::Rgb32ui | Self::Rgba32ui => Self::Rgba32ui,
            Self::Rg8Snorm
            | Self::Rgb8Snorm
            | Self::Rgba8Snorm
            | Self::Rg16f
            | Self::Rgb16f
            | Self::Rgba16f
            | Self::Rgb10A2
            | Self::R11fG11fB10f
            | Self::Rgb9E5 => Self::Rgba16f,
        }
    }
}

/// A buffer or image extent.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Extent {
    /// Pixels. Two-dimensional resources have a depth of 1.
    Fixed([u32; 3]),
    /// Fractions of the view size.
    Relative([f32; 2]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Factor {
    Zero,
    One,
    SrcColor,
    OneMinusSrcColor,
    DstColor,
    OneMinusDstColor,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
    SrcAlphaSaturate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Blend {
    Off,
    On {
        src: Factor,
        dst: Factor,
        src_alpha: Factor,
        dst_alpha: Factor,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Compare {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct AlphaTest {
    pub compare: Compare,
    pub reference: f32,
}

/// The part of its outputs a full-screen program draws to, as fractions.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Viewport {
    pub scale: f32,
    pub offset: [f32; 2],
}

/// Settings of one colour buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct TargetSettings {
    pub format: Format,
    pub clear: bool,
    /// `None` keeps the default: fog colour for `colortex0`, white for
    /// `colortex1` and shadow colours, transparent black for the rest.
    pub clear_color: Option<[f32; 4]>,
    /// `None` is the view size, or the shadow map size for shadow colours.
    pub size: Option<Extent>,
}

impl Default for TargetSettings {
    fn default() -> Self {
        Self {
            format: Format::Rgba8,
            clear: true,
            clear_color: None,
            size: None,
        }
    }
}

/// How one program draws, from its own directives and `shaders.properties`.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct ProgramSettings {
    /// Buffer index written by each fragment output location.
    pub outputs: Vec<u8>,
    pub blend: Option<Blend>,
    pub buffer_blend: BTreeMap<Target, Blend>,
    /// `Some(None)` turns the alpha test off.
    pub alpha_test: Option<Option<AlphaTest>>,
    pub viewport: Option<Viewport>,
    pub flips: BTreeMap<Target, bool>,
    /// Buffers whose mipmaps must be rebuilt before this program runs.
    pub mipmaps: Vec<Target>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum WorkGroups {
    Fixed([u32; 3]),
    /// Invocations relative to the view size, before dividing by the local size.
    Relative([f32; 2]),
    /// Three `u32` counts at a byte offset of `bufferObject.<buffer>`.
    Indirect {
        buffer: u8,
        offset: u64,
    },
}

/// Pack-wide shadow pass settings.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct ShadowSettings {
    pub resolution: u32,
    pub distance: f32,
    /// Iris's `shadowNearPlane` and `shadowFarPlane`; `None` picks its defaults.
    pub planes: Option<[f32; 2]>,
    /// Degrees. `None` is the usual orthographic projection.
    pub fov: Option<f32>,
    pub interval: f32,
    pub sun_path_rotation: f32,
    /// Compare sampling for `shadowtex0` and `shadowtex1`.
    pub hardware_filtering: [bool; 2],
    pub depth_mipmaps: [bool; 2],
    pub color_mipmaps: [bool; 2],
    pub depth_nearest: [bool; 2],
    pub color_nearest: [bool; 2],
}

impl Default for ShadowSettings {
    fn default() -> Self {
        Self {
            resolution: 1024,
            distance: 160.0,
            planes: None,
            fov: None,
            interval: 2.0,
            sun_path_rotation: 0.0,
            hardware_filtering: [false; 2],
            depth_mipmaps: [false; 2],
            color_mipmaps: [false; 2],
            depth_nearest: [false; 2],
            color_nearest: [false; 2],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Scalar {
    Float,
    Int,
    Uint,
    Bool,
}

/// A GLSL uniform type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum UniformType {
    /// One to four components.
    Vector(Scalar, u8),
    /// Square, two to four columns.
    Matrix(u8),
}

/// One member of a program's std140 uniform block. Booleans are stored as `uint`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct UniformField {
    pub name: String,
    pub ty: UniformType,
    pub offset: u32,
    /// Element count and byte stride of an array.
    pub array: Option<(u32, u32)>,
    /// The initialiser of a scalar or vector, used when no value of this name is known.
    pub default: Option<[f32; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Dimension {
    D1,
    D2,
    D3,
    /// A 3D texture bound as a 2D array with one layer per slice, because Rune cannot
    /// emit 3D textures for Vulkan. The module blends neighbouring slices itself.
    Slices,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Sampling {
    /// A filterable float texture.
    Float,
    /// Read through a comparison sampler from a depth texture.
    Compare,
    Int,
    Uint,
}

/// A sampler in group 2: the texture at `binding`, its sampler at `binding + 1`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct TextureSlot {
    /// The name in the pack's source, such as `colortex4` or `gaux1`.
    pub name: String,
    pub binding: u32,
    pub dimension: Dimension,
    pub sampling: Sampling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Access {
    Read,
    Write,
    ReadWrite,
}

/// A storage image in group 3.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct ImageSlot {
    pub name: String,
    pub binding: u32,
    pub dimension: Dimension,
    pub format: Format,
    pub access: Access,
}

/// A storage buffer in group 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct BufferSlot {
    /// The `bufferObject` index.
    pub index: u8,
    pub binding: u32,
    pub read_only: bool,
}

/// The resources a module set binds. Group 0 binding 0 holds `uniforms`.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Layout {
    pub uniforms: Vec<UniformField>,
    /// Zero when the program reads no pack uniform; binding 0 is then absent.
    pub uniform_size: u32,
    pub textures: Vec<TextureSlot>,
    pub images: Vec<ImageSlot>,
    pub buffers: Vec<BufferSlot>,
}

/// A vertex and fragment module sharing one layout. Both entry points are `main`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct DrawModules {
    pub vertex: String,
    pub fragment: String,
    /// Bit `n` enables color writes at fragment output location `n`.
    pub written_outputs: u8,
    pub layout: Layout,
}

/// A compute module whose entry point is `main`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct ComputeModule {
    pub name: String,
    pub source: String,
    pub layout: Layout,
    pub local_size: [u32; 3],
    /// Shared storage used by `main`, including WebGPU's per-variable padding.
    #[cfg(any(target_arch = "wasm32", test))]
    pub workgroup_bytes: u32,
    pub groups: WorkGroups,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_resolve_from_legacy_and_numbered_names() {
        assert_eq!(Target::from_name("gaux4"), Some(Target::Color(7)));
        assert_eq!(Target::from_name("colortex19"), Some(Target::Color(19)));
        assert_eq!(Target::from_name("shadowcolor"), Some(Target::Shadow(0)));
        assert_eq!(Target::from_name("shadowcolor1"), Some(Target::Shadow(1)));
        assert_eq!(Target::from_name("shadowtex0"), None);
        assert_eq!(Target::from_name("colortex32"), None);
    }

    #[test]
    fn formats_parse_in_any_case() {
        assert_eq!(Format::parse("r11f_g11f_b10f"), Some(Format::R11fG11fB10f));
        assert_eq!(Format::parse("RGBA"), Some(Format::Rgba8));
        assert_eq!(Format::parse("RGBA17"), None);
    }
}
