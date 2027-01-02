//! Custom textures: the images and raw dumps `shaders.properties` binds to samplers.

use std::io::Cursor;

use image::codecs::png::PngDecoder;
use image::{DynamicImage, ImageDecoder, Limits};

use crate::source::PackSource;
use crate::types::{Dimension, Format, PackError};

/// The most bytes one decoded texture may take.
const MAX_BYTES: usize = 512 * 1024 * 1024;
/// The largest side [`noise`] generates.
const MAX_NOISE_RESOLUTION: u32 = 8192;

/// The value of a `texture.*` or `customTexture.*` property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureRequest<'a> {
    /// Relative to `shaders/`, or a game resource starting with `minecraft:`.
    pub path: &'a str,
    /// `None` for PNG files. Ignored for game resources.
    pub raw: Option<RawDescription<'a>>,
}

/// How the bytes of a raw texture are laid out, in the property's own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawDescription<'a> {
    /// `TEXTURE_1D`, `TEXTURE_2D`, `TEXTURE_3D` or `TEXTURE_RECTANGLE`.
    pub kind: &'a str,
    pub internal: &'a str,
    /// One entry per axis of `kind`.
    pub dimensions: &'a [u32],
    pub pixel_format: &'a str,
    pub pixel_type: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum TextureOrigin {
    Pixels(PackTexture),
    /// A resource pack file, without the `minecraft:` prefix.
    Resource {
        path: String,
    },
    Lightmap,
    BlockAtlas,
    BlockNormals,
    BlockSpecular,
}

/// Tightly packed little-endian texels, rows in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct PackTexture {
    /// Unused axes are 1.
    pub size: [u32; 3],
    pub dimension: Dimension,
    /// One of the formats [`load`] lists.
    pub format: Format,
    #[cfg_attr(target_arch = "wasm32", serde(with = "serde_bytes"))]
    pub pixels: Vec<u8>,
    /// Bilinear filtering instead of nearest. Never set for integer formats.
    pub linear: bool,
    /// Clamp to the edge instead of repeating.
    pub clamp: bool,
}

/// Finds or decodes a custom texture.
///
/// Pixels come back as `Rgba8`, `R8`, `Rg8`, `R16f`, `Rg16f`, `Rgba16f`, `R32f`,
/// `Rg32f`, `Rgba32f`, `Rgba16`, `Rgb10A2`, `R11fG11fB10f`, `R8ui`, `R16ui`,
/// `R32ui`, `Rgba8ui`, `Rgba16ui` or `Rgba32ui`. Other internal formats widen to
/// one of these that samples the same: absent colours read 0 and absent alpha 1.
/// Signed integer formats have no such counterpart and are an error.
///
/// A `<path>.mcmeta` file sets filtering and wrapping. Without it images are
/// nearest and repeating, raw textures linear and clamped.
///
/// Raw files may be longer than their dimensions need, never shorter.
pub fn load(source: &PackSource, request: &TextureRequest<'_>) -> Result<TextureOrigin, PackError> {
    if let Some(resource) = request.path.strip_prefix("minecraft:") {
        return Ok(match resource {
            "dynamic/lightmap_1" | "dynamic/light_map_1" => TextureOrigin::Lightmap,
            "textures/atlas/blocks.png" => TextureOrigin::BlockAtlas,
            "textures/atlas/blocks_n.png" => TextureOrigin::BlockNormals,
            "textures/atlas/blocks_s.png" => TextureOrigin::BlockSpecular,
            _ => TextureOrigin::Resource {
                path: resource.to_owned(),
            },
        });
    }

    let path = request.path.trim_start_matches('/');
    let bytes = source
        .bytes(path)
        .ok_or_else(|| PackError::new(path, "the shader pack has no such texture"))?;
    let mut texture = match &request.raw {
        Some(raw) => decode_raw(path, bytes, raw)?,
        None => decode_png(path, bytes)?,
    };
    apply_metadata(source, path, &mut texture)?;
    Ok(TextureOrigin::Pixels(texture))
}

/// The default `noisetex`: repeating, linear RGB noise with opaque alpha.
///
/// The same resolution always gives the same pixels. The resolution is clamped
/// to `1..=8192`.
pub fn noise(resolution: u32) -> PackTexture {
    let side = resolution.clamp(1, MAX_NOISE_RESOLUTION);
    let texels = side as usize * side as usize;
    let mut pixels = Vec::with_capacity(texels * 4);
    let mut state = 0u64;
    for _ in 0..texels {
        // SplitMix64.
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^= mixed >> 31;
        let [red, green, blue, ..] = mixed.to_le_bytes();
        pixels.extend_from_slice(&[red, green, blue, 255]);
    }
    PackTexture {
        size: [side, side, 1],
        dimension: Dimension::D2,
        format: Format::Rgba8,
        pixels,
        linear: true,
        clamp: false,
    }
}

fn apply_metadata(
    source: &PackSource,
    path: &str,
    texture: &mut PackTexture,
) -> Result<(), PackError> {
    let path = format!("{path}.mcmeta");
    let Some(text) = source.text(&path) else {
        return Ok(());
    };
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|error| PackError::new(&path, error.to_string()))?;
    let flag = |name: &str, default: bool| match json.get("texture").and_then(|it| it.get(name)) {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or_else(|| {
            PackError::new(
                &path,
                format!("texture.{name} must be true or false, not {value}"),
            )
        }),
    };
    let blur = flag("blur", texture.linear)?;
    texture.clamp = flag("clamp", texture.clamp)?;
    texture.linear = blur && !is_integer(texture.format);
    Ok(())
}

fn is_integer(format: Format) -> bool {
    matches!(
        format,
        Format::R8ui
            | Format::R16ui
            | Format::R32ui
            | Format::Rgba8ui
            | Format::Rgba16ui
            | Format::Rgba32ui
    )
}

fn too_large(path: &str) -> PackError {
    PackError::new(
        path,
        format!("the texture is larger than {} MB", MAX_BYTES >> 20),
    )
}

fn decode_png(path: &str, bytes: &[u8]) -> Result<PackTexture, PackError> {
    let invalid = |error: image::ImageError| PackError::new(path, error.to_string());
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_BYTES as u64);
    let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits).map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    let decoded = u64::from(width) * u64::from(height);
    let fits = |bytes: Option<u64>| bytes.is_some_and(|bytes| bytes <= MAX_BYTES as u64);
    if !fits(decoded.checked_mul(4)) || !fits(Some(decoder.total_bytes())) {
        return Err(too_large(path));
    }
    let pixels = DynamicImage::from_decoder(decoder)
        .map_err(invalid)?
        .into_rgba8()
        .into_raw();
    Ok(PackTexture {
        size: [width, height, 1],
        dimension: Dimension::D2,
        format: Format::Rgba8,
        pixels,
        linear: false,
        clamp: false,
    })
}

fn decode_raw(
    path: &str,
    bytes: &[u8],
    raw: &RawDescription<'_>,
) -> Result<PackTexture, PackError> {
    let error = |message: String| PackError::new(path, message);

    let (dimension, size) = match (raw.kind, raw.dimensions) {
        ("TEXTURE_1D", &[width]) => (Dimension::D1, [width, 1, 1]),
        ("TEXTURE_2D" | "TEXTURE_RECTANGLE", &[width, height]) => {
            (Dimension::D2, [width, height, 1])
        }
        ("TEXTURE_3D", &[width, height, depth]) => (Dimension::D3, [width, height, depth]),
        ("TEXTURE_1D" | "TEXTURE_2D" | "TEXTURE_RECTANGLE" | "TEXTURE_3D", dimensions) => {
            return Err(error(format!(
                "{} cannot have {} dimensions",
                raw.kind,
                dimensions.len()
            )));
        }
        _ => return Err(error(format!("unknown texture type {}", raw.kind))),
    };
    if size.contains(&0) {
        return Err(error("texture dimensions must not be zero".to_owned()));
    }

    let internal = Format::parse(raw.internal)
        .ok_or_else(|| error(format!("unknown texture format {}", raw.internal)))?;
    let storage = Storage::of(internal).ok_or_else(|| {
        error(format!(
            "signed integer textures ({}) are not supported",
            raw.internal
        ))
    })?;
    let layout = PixelLayout::parse(raw.pixel_format)
        .ok_or_else(|| error(format!("unknown pixel format {}", raw.pixel_format)))?;
    let pixel_type = PixelType::parse(raw.pixel_type)
        .ok_or_else(|| error(format!("unknown pixel type {}", raw.pixel_type)))?;

    let integer = matches!(storage.encoding, Encoding::Uint(_));
    let compatible = layout.integer == integer
        && !(integer && pixel_type.is_float())
        && pixel_type
            .packed_channels()
            .is_none_or(|channels| channels == layout.channels);
    if !compatible {
        return Err(error(format!(
            "{} {} data cannot fill a {} texture",
            raw.pixel_format, raw.pixel_type, raw.internal
        )));
    }

    let stride = pixel_type.pixel_bytes(layout.channels);
    let texels = size
        .iter()
        .try_fold(1usize, |total, &side| total.checked_mul(side as usize))
        .filter(|texels| {
            texels
                .checked_mul(storage.texel_bytes())
                .is_some_and(|bytes| bytes <= MAX_BYTES)
        })
        .ok_or_else(|| too_large(path))?;
    let needed = texels.checked_mul(stride).ok_or_else(|| too_large(path))?;
    let data = bytes.get(..needed).ok_or_else(|| {
        error(format!(
            "the file holds {} bytes but its dimensions need {needed}",
            bytes.len()
        ))
    })?;

    let pixels = if storage.matches(internal, layout, pixel_type) {
        data.to_vec()
    } else {
        convert(data, stride, layout, pixel_type, &storage, texels)
    };
    Ok(PackTexture {
        size,
        dimension,
        format: storage.format,
        pixels,
        linear: !integer,
        clamp: true,
    })
}

fn convert(
    data: &[u8],
    stride: usize,
    layout: PixelLayout,
    pixel_type: PixelType,
    storage: &Storage,
    texels: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(texels * storage.texel_bytes());
    match storage.encoding {
        Encoding::Uint(bytes) => {
            let max = (1i64 << (8 * bytes)) - 1;
            for pixel in data.chunks_exact(stride) {
                let mut texel = pixel_type.integers(pixel, layout.channels);
                arrange(&mut texel, layout, storage.kept, 0, 1);
                for value in &texel[..storage.width] {
                    let value = value.clamp(&0, &max).to_le_bytes();
                    out.extend_from_slice(&value[..bytes]);
                }
            }
        }
        Encoding::Real(encoding) => {
            let (low, high) = storage.range;
            for pixel in data.chunks_exact(stride) {
                let mut texel = pixel_type
                    .reals(pixel, layout.channels)
                    .map(|value| value.clamp(low, high));
                arrange(&mut texel, layout, storage.kept, 0.0, 1.0);
                encoding.write(&texel[..storage.width], &mut out);
            }
        }
    }
    out
}

/// Puts a texel in RGBA order and fills the channels that either the file or the
/// internal format lacks.
fn arrange<T: Copy>(texel: &mut [T; 4], layout: PixelLayout, kept: usize, zero: T, one: T) {
    if layout.reversed {
        texel.swap(0, 2);
    }
    let fill = [zero, zero, zero, one];
    let present = layout.channels.min(kept);
    texel[present..].copy_from_slice(&fill[present..]);
}

/// How texels of a requested internal format are stored.
struct Storage {
    format: Format,
    encoding: Encoding,
    /// Channels stored.
    width: usize,
    /// Channels the requested format has.
    kept: usize,
    /// The values the requested format can hold, where `encoding` holds more.
    range: (f32, f32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Real(RealEncoding),
    /// Unsigned integers of this many bytes.
    Uint(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RealEncoding {
    Unorm8,
    Unorm16,
    Half,
    Float,
    Unorm10A2,
    Float11,
}

impl Storage {
    /// `None` for signed integer formats.
    fn of(internal: Format) -> Option<Self> {
        use Format as F;
        use RealEncoding::{Float, Float11, Half, Unorm8, Unorm10A2, Unorm16};

        let real = |format, encoding, width, kept| (format, Encoding::Real(encoding), width, kept);
        let uint = |format, bytes, width, kept| (format, Encoding::Uint(bytes), width, kept);
        let (format, encoding, width, kept) = match internal {
            F::R8 => real(F::R8, Unorm8, 1, 1),
            F::Rg8 => real(F::Rg8, Unorm8, 2, 2),
            F::Rgb8 | F::R3G3B2 => real(F::Rgba8, Unorm8, 4, 3),
            F::Rgba8 | F::Rgb5A1 => real(F::Rgba8, Unorm8, 4, 4),
            F::R16 => real(F::Rgba16, Unorm16, 4, 1),
            F::Rg16 => real(F::Rgba16, Unorm16, 4, 2),
            F::Rgb16 => real(F::Rgba16, Unorm16, 4, 3),
            F::Rgba16 => real(F::Rgba16, Unorm16, 4, 4),
            F::R16f | F::R8Snorm => real(F::R16f, Half, 1, 1),
            F::Rg16f | F::Rg8Snorm => real(F::Rg16f, Half, 2, 2),
            F::Rgb16f | F::Rgb8Snorm | F::Rgb9E5 => real(F::Rgba16f, Half, 4, 3),
            F::Rgba16f | F::Rgba8Snorm => real(F::Rgba16f, Half, 4, 4),
            F::R32f | F::R16Snorm => real(F::R32f, Float, 1, 1),
            F::Rg32f | F::Rg16Snorm => real(F::Rg32f, Float, 2, 2),
            F::Rgb32f | F::Rgb16Snorm => real(F::Rgba32f, Float, 4, 3),
            F::Rgba32f | F::Rgba16Snorm => real(F::Rgba32f, Float, 4, 4),
            F::Rgb10A2 => real(F::Rgb10A2, Unorm10A2, 4, 4),
            F::R11fG11fB10f => real(F::R11fG11fB10f, Float11, 3, 3),
            F::R8ui => uint(F::R8ui, 1, 1, 1),
            F::Rg8ui => uint(F::Rgba8ui, 1, 4, 2),
            F::Rgb8ui => uint(F::Rgba8ui, 1, 4, 3),
            F::Rgba8ui => uint(F::Rgba8ui, 1, 4, 4),
            F::R16ui => uint(F::R16ui, 2, 1, 1),
            F::Rg16ui => uint(F::Rgba16ui, 2, 4, 2),
            F::Rgb16ui => uint(F::Rgba16ui, 2, 4, 3),
            F::Rgba16ui => uint(F::Rgba16ui, 2, 4, 4),
            F::R32ui => uint(F::R32ui, 4, 1, 1),
            F::Rg32ui => uint(F::Rgba32ui, 4, 4, 2),
            F::Rgb32ui => uint(F::Rgba32ui, 4, 4, 3),
            F::Rgba32ui => uint(F::Rgba32ui, 4, 4, 4),
            F::R8i
            | F::Rg8i
            | F::Rgb8i
            | F::Rgba8i
            | F::R16i
            | F::Rg16i
            | F::Rgb16i
            | F::Rgba16i
            | F::R32i
            | F::Rg32i
            | F::Rgb32i
            | F::Rgba32i => return None,
        };
        let range = match internal {
            F::R8Snorm
            | F::Rg8Snorm
            | F::Rgb8Snorm
            | F::Rgba8Snorm
            | F::R16Snorm
            | F::Rg16Snorm
            | F::Rgb16Snorm
            | F::Rgba16Snorm => (-1.0, 1.0),
            F::Rgb9E5 => (0.0, 65408.0),
            _ => (f32::NEG_INFINITY, f32::INFINITY),
        };
        Some(Self {
            format,
            encoding,
            width,
            kept,
            range,
        })
    }

    fn texel_bytes(&self) -> usize {
        match self.encoding {
            Encoding::Real(RealEncoding::Unorm8) => self.width,
            Encoding::Real(RealEncoding::Unorm16 | RealEncoding::Half) => self.width * 2,
            Encoding::Real(RealEncoding::Float) => self.width * 4,
            Encoding::Real(RealEncoding::Unorm10A2 | RealEncoding::Float11) => 4,
            Encoding::Uint(bytes) => self.width * bytes,
        }
    }

    /// Whether the file already holds the stored texels bit for bit.
    fn matches(&self, internal: Format, layout: PixelLayout, pixel_type: PixelType) -> bool {
        let native = match self.encoding {
            Encoding::Real(RealEncoding::Unorm8) | Encoding::Uint(1) => PixelType::UnsignedByte,
            Encoding::Real(RealEncoding::Unorm16) | Encoding::Uint(2) => PixelType::UnsignedShort,
            Encoding::Uint(_) => PixelType::UnsignedInt,
            Encoding::Real(RealEncoding::Half) => PixelType::HalfFloat,
            Encoding::Real(RealEncoding::Float) => PixelType::Float,
            Encoding::Real(RealEncoding::Unorm10A2) => UNSIGNED_INT_2_10_10_10_REV,
            Encoding::Real(RealEncoding::Float11) => PixelType::Float11,
        };
        internal == self.format
            && pixel_type == native
            && layout.channels == self.width
            && !layout.reversed
    }
}

impl RealEncoding {
    fn write(self, texel: &[f32], out: &mut Vec<u8>) {
        let unorm = |value: f32, max: f32| (value.clamp(0.0, 1.0) * max).round() as u32;
        match self {
            Self::Unorm8 => out.extend(texel.iter().map(|&value| unorm(value, 255.0) as u8)),
            Self::Unorm16 => {
                for &value in texel {
                    out.extend_from_slice(&(unorm(value, 65535.0) as u16).to_le_bytes());
                }
            }
            Self::Half => {
                for &value in texel {
                    let sign = (value.to_bits() >> 16) & 0x8000;
                    let half = sign | pack_small_float(value.abs(), 10);
                    out.extend_from_slice(&(half as u16).to_le_bytes());
                }
            }
            Self::Float => {
                for &value in texel {
                    out.extend_from_slice(&value.to_le_bytes());
                }
            }
            Self::Unorm10A2 => {
                let word = unorm(texel[0], 1023.0)
                    | unorm(texel[1], 1023.0) << 10
                    | unorm(texel[2], 1023.0) << 20
                    | unorm(texel[3], 3.0) << 30;
                out.extend_from_slice(&word.to_le_bytes());
            }
            Self::Float11 => {
                let word = pack_small_float(texel[0].max(0.0), 6)
                    | pack_small_float(texel[1].max(0.0), 6) << 11
                    | pack_small_float(texel[2].max(0.0), 5) << 22;
                out.extend_from_slice(&word.to_le_bytes());
            }
        }
    }
}

/// A pixel format such as `BGRA_INTEGER`.
#[derive(Clone, Copy)]
struct PixelLayout {
    channels: usize,
    /// Blue comes first.
    reversed: bool,
    integer: bool,
}

impl PixelLayout {
    fn parse(name: &str) -> Option<Self> {
        let (order, integer) = match name.strip_suffix("_INTEGER") {
            Some(order) => (order, true),
            None => (name, false),
        };
        let (channels, reversed) = match order {
            "RED" => (1, false),
            "RG" => (2, false),
            "RGB" => (3, false),
            "BGR" => (3, true),
            "RGBA" => (4, false),
            "BGRA" => (4, true),
            _ => return None,
        };
        Some(Self {
            channels,
            reversed,
            integer,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PixelType {
    Byte,
    UnsignedByte,
    Short,
    UnsignedShort,
    Int,
    UnsignedInt,
    HalfFloat,
    Float,
    /// Unsigned fields sharing one word of `bytes` bytes.
    Packed {
        bytes: usize,
        /// Field widths in component order; 0 marks an absent fourth component.
        bits: [u32; 4],
        /// The first component takes the lowest bits instead of the highest.
        low_first: bool,
    },
    /// `UNSIGNED_INT_10F_11F_11F_REV`.
    Float11,
    /// `UNSIGNED_INT_5_9_9_9_REV`.
    SharedExponent,
}

const UNSIGNED_INT_2_10_10_10_REV: PixelType = PixelType::Packed {
    bytes: 4,
    bits: [10, 10, 10, 2],
    low_first: true,
};

impl PixelType {
    fn parse(name: &str) -> Option<Self> {
        let packed = |bytes, bits, low_first| Self::Packed {
            bytes,
            bits,
            low_first,
        };
        Some(match name {
            "BYTE" => Self::Byte,
            "UNSIGNED_BYTE" => Self::UnsignedByte,
            "SHORT" => Self::Short,
            "UNSIGNED_SHORT" => Self::UnsignedShort,
            "INT" => Self::Int,
            "UNSIGNED_INT" => Self::UnsignedInt,
            "HALF_FLOAT" => Self::HalfFloat,
            "FLOAT" => Self::Float,
            "UNSIGNED_BYTE_3_3_2" => packed(1, [3, 3, 2, 0], false),
            "UNSIGNED_BYTE_2_3_3_REV" => packed(1, [3, 3, 2, 0], true),
            "UNSIGNED_SHORT_5_6_5" => packed(2, [5, 6, 5, 0], false),
            "UNSIGNED_SHORT_5_6_5_REV" => packed(2, [5, 6, 5, 0], true),
            "UNSIGNED_SHORT_4_4_4_4" => packed(2, [4; 4], false),
            "UNSIGNED_SHORT_4_4_4_4_REV" => packed(2, [4; 4], true),
            "UNSIGNED_SHORT_5_5_5_1" => packed(2, [5, 5, 5, 1], false),
            "UNSIGNED_SHORT_1_5_5_5_REV" => packed(2, [5, 5, 5, 1], true),
            "UNSIGNED_INT_8_8_8_8" => packed(4, [8; 4], false),
            "UNSIGNED_INT_8_8_8_8_REV" => packed(4, [8; 4], true),
            "UNSIGNED_INT_10_10_10_2" => packed(4, [10, 10, 10, 2], false),
            "UNSIGNED_INT_2_10_10_10_REV" => UNSIGNED_INT_2_10_10_10_REV,
            "UNSIGNED_INT_10F_11F_11F_REV" => Self::Float11,
            "UNSIGNED_INT_5_9_9_9_REV" => Self::SharedExponent,
            _ => return None,
        })
    }

    fn is_float(self) -> bool {
        matches!(
            self,
            Self::HalfFloat | Self::Float | Self::Float11 | Self::SharedExponent
        )
    }

    /// The component count a packed type dictates.
    fn packed_channels(self) -> Option<usize> {
        match self {
            Self::Packed { bits, .. } => Some(if bits[3] == 0 { 3 } else { 4 }),
            Self::Float11 | Self::SharedExponent => Some(3),
            _ => None,
        }
    }

    fn pixel_bytes(self, channels: usize) -> usize {
        match self {
            Self::Byte | Self::UnsignedByte => channels,
            Self::Short | Self::UnsignedShort | Self::HalfFloat => channels * 2,
            Self::Int | Self::UnsignedInt | Self::Float => channels * 4,
            Self::Packed { bytes, .. } => bytes,
            Self::Float11 | Self::SharedExponent => 4,
        }
    }

    /// The components in file order, as stored. Floats yield their bit patterns.
    fn integers(self, pixel: &[u8], channels: usize) -> [i64; 4] {
        let mut values = [0; 4];
        if let Self::Packed {
            bits, low_first, ..
        } = self
        {
            let word = read_word(pixel);
            let mut shift: u32 = if low_first { 0 } else { bits.iter().sum() };
            for (value, width) in values.iter_mut().zip(bits).take(channels) {
                if !low_first {
                    shift -= width;
                }
                *value = i64::from((word >> shift) & ((1 << width) - 1));
                if low_first {
                    shift += width;
                }
            }
            return values;
        }
        let size = pixel.len() / channels;
        for (value, bytes) in values.iter_mut().zip(pixel.chunks_exact(size)) {
            let word = read_word(bytes);
            *value = match self {
                Self::Byte => i64::from(word as u8 as i8),
                Self::Short => i64::from(word as u16 as i16),
                Self::Int => i64::from(word as i32),
                _ => i64::from(word),
            };
        }
        values
    }

    /// The components in file order, with integers normalized.
    fn reals(self, pixel: &[u8], channels: usize) -> [f32; 4] {
        let max = match self {
            Self::Float11 => {
                let word = read_word(pixel);
                return [
                    unpack_small_float(word & 0x7ff, 6),
                    unpack_small_float((word >> 11) & 0x7ff, 6),
                    unpack_small_float(word >> 22, 5),
                    0.0,
                ];
            }
            Self::SharedExponent => {
                let word = read_word(pixel);
                // 2^(exponent - 15 - 9)
                let scale = f32::from_bits(((word >> 27) + 103) << 23);
                return [word, word >> 9, word >> 18, 0]
                    .map(|mantissa| (mantissa & 0x1ff) as f32 * scale);
            }
            Self::HalfFloat => {
                return self.integers(pixel, channels).map(|bits| {
                    let bits = bits as u32;
                    let magnitude = unpack_small_float(bits & 0x7fff, 10);
                    if bits & 0x8000 == 0 {
                        magnitude
                    } else {
                        -magnitude
                    }
                });
            }
            Self::Float => {
                return self
                    .integers(pixel, channels)
                    .map(|bits| f32::from_bits(bits as u32));
            }
            Self::Byte => [i64::from(i8::MAX); 4],
            Self::UnsignedByte => [i64::from(u8::MAX); 4],
            Self::Short => [i64::from(i16::MAX); 4],
            Self::UnsignedShort => [i64::from(u16::MAX); 4],
            Self::Int => [i64::from(i32::MAX); 4],
            Self::UnsignedInt => [i64::from(u32::MAX); 4],
            Self::Packed { bits, .. } => bits.map(|width| ((1i64 << width) - 1).max(1)),
        };
        let values = self.integers(pixel, channels);
        std::array::from_fn(|index| (values[index] as f64 / max[index] as f64).max(-1.0) as f32)
    }
}

/// Reads up to four little-endian bytes.
fn read_word(bytes: &[u8]) -> u32 {
    let mut word = [0; 4];
    word[..bytes.len()].copy_from_slice(bytes);
    u32::from_le_bytes(word)
}

/// Decodes an unsigned float with a 5-bit exponent above `mantissa_bits`.
fn unpack_small_float(bits: u32, mantissa_bits: u32) -> f32 {
    let mantissa = bits & ((1 << mantissa_bits) - 1);
    match bits >> mantissa_bits {
        0 => mantissa as f32 / (1u32 << (14 + mantissa_bits)) as f32,
        31 if mantissa == 0 => f32::INFINITY,
        31 => f32::NAN,
        exponent => f32::from_bits((exponent + 112) << 23 | mantissa << (23 - mantissa_bits)),
    }
}

/// Encodes a non-negative value for [`unpack_small_float`], rounding to nearest
/// even. Finite values too large for the format become its largest finite value.
fn pack_small_float(value: f32, mantissa_bits: u32) -> u32 {
    const REBIAS: u32 = 112 << 23;
    let infinity = 31 << mantissa_bits;
    if value.is_nan() {
        return infinity | 1 << (mantissa_bits - 1);
    }
    if value.is_infinite() {
        return infinity;
    }
    let bits = value.to_bits();
    if bits < REBIAS + (1 << 23) {
        let scale = (1u32 << (14 + mantissa_bits)) as f32;
        return (value * scale).round_ties_even() as u32;
    }
    let shift = 23 - mantissa_bits;
    let rebased = bits - REBIAS;
    let odd = (rebased >> shift) & 1;
    let rounded = (rebased + (1 << (shift - 1)) - 1 + odd) >> shift;
    rounded.min(infinity - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(files: &[(&str, &[u8])]) -> PackSource {
        PackSource::from_files(
            "test",
            files
                .iter()
                .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec())),
        )
    }

    fn raw<'a>(
        kind: &'a str,
        internal: &'a str,
        dimensions: &'a [u32],
        pixel_format: &'a str,
        pixel_type: &'a str,
    ) -> RawDescription<'a> {
        RawDescription {
            kind,
            internal,
            dimensions,
            pixel_format,
            pixel_type,
        }
    }

    fn load_raw(bytes: &[u8], raw: RawDescription<'_>) -> Result<PackTexture, PackError> {
        let request = TextureRequest {
            path: "lut.dat",
            raw: Some(raw),
        };
        match load(&source(&[("lut.dat", bytes)]), &request)? {
            TextureOrigin::Pixels(texture) => Ok(texture),
            origin => panic!("expected pixels, got {origin:?}"),
        }
    }

    fn le16(values: &[u16]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn png_keeps_row_order_and_reads_mcmeta() {
        let rows = [255, 0, 0, 255, 0, 0, 255, 128];
        let mut png = Vec::new();
        image::RgbaImage::from_raw(1, 2, rows.to_vec())
            .unwrap()
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let request = TextureRequest {
            path: "textures/a.png",
            raw: None,
        };
        let expected = PackTexture {
            size: [1, 2, 1],
            dimension: Dimension::D2,
            format: Format::Rgba8,
            pixels: rows.to_vec(),
            linear: false,
            clamp: false,
        };

        let plain = source(&[("textures/a.png", &png)]);
        assert_eq!(
            load(&plain, &request),
            Ok(TextureOrigin::Pixels(expected.clone()))
        );

        let configured = source(&[
            ("textures/a.png", &png),
            (
                "textures/a.png.mcmeta",
                br#"{"texture": {"blur": true, "clamp": true}}"#,
            ),
        ]);
        assert_eq!(
            load(&configured, &request),
            Ok(TextureOrigin::Pixels(PackTexture {
                linear: true,
                clamp: true,
                ..expected
            }))
        );
    }

    #[test]
    fn mcmeta_overrides_the_raw_defaults_one_by_one() {
        let request = TextureRequest {
            path: "lut.dat",
            raw: Some(raw("TEXTURE_1D", "R8", &[1], "RED", "UNSIGNED_BYTE")),
        };
        let files = source(&[
            ("lut.dat", &[7]),
            ("lut.dat.mcmeta", br#"{"texture": {"clamp": false}}"#),
        ]);
        let Ok(TextureOrigin::Pixels(texture)) = load(&files, &request) else {
            panic!("the texture should load");
        };
        assert!(texture.linear);
        assert!(!texture.clamp);
    }

    #[test]
    fn rgb_half_float_table_gains_opaque_alpha() {
        // 1, -2, the smallest subnormal; 65504, 0.5, 0.
        let bytes = le16(&[0x3c00, 0xc000, 0x0001, 0x7bff, 0x3800, 0]);
        let texture = load_raw(
            &bytes,
            raw("TEXTURE_3D", "RGB16F", &[1, 1, 2], "RGB", "HALF_FLOAT"),
        )
        .unwrap();
        assert_eq!(texture.format, Format::Rgba16f);
        assert_eq!(texture.dimension, Dimension::D3);
        assert_eq!(texture.size, [1, 1, 2]);
        assert_eq!(
            texture.pixels,
            le16(&[0x3c00, 0xc000, 0x0001, 0x3c00, 0x7bff, 0x3800, 0, 0x3c00])
        );
    }

    #[test]
    fn bgra_is_reordered() {
        let texture = load_raw(
            &[1, 2, 3, 4],
            raw("TEXTURE_2D", "RGBA8", &[1, 1], "BGRA", "UNSIGNED_BYTE"),
        )
        .unwrap();
        assert_eq!(texture.pixels, [3, 2, 1, 4]);
    }

    #[test]
    fn packed_10_10_10_2_fields_follow_the_rev_suffix() {
        let expected: Vec<u8> = [1.0f32, 0.0, 341.0 / 1023.0, 1.0 / 3.0]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let reversed = 1023u32 | 341 << 20 | 1 << 30;
        let forward = 1023u32 << 22 | 341 << 2 | 1;
        for (word, pixel_type) in [
            (reversed, "UNSIGNED_INT_2_10_10_10_REV"),
            (forward, "UNSIGNED_INT_10_10_10_2"),
        ] {
            let texture = load_raw(
                &word.to_le_bytes(),
                raw("TEXTURE_1D", "RGBA32F", &[1], "RGBA", pixel_type),
            )
            .unwrap();
            assert_eq!(texture.pixels, expected, "{pixel_type}");
        }

        let texture = load_raw(
            &forward.to_le_bytes(),
            raw(
                "TEXTURE_1D",
                "RGB10_A2",
                &[1],
                "RGBA",
                "UNSIGNED_INT_10_10_10_2",
            ),
        )
        .unwrap();
        assert_eq!(texture.pixels, reversed.to_le_bytes());
    }

    #[test]
    fn channels_the_internal_format_lacks_are_dropped() {
        let texture = load_raw(
            &le16(&[1, 2, 3, 4]),
            raw("TEXTURE_1D", "RG16", &[1], "RGBA", "UNSIGNED_SHORT"),
        )
        .unwrap();
        assert_eq!(texture.format, Format::Rgba16);
        assert_eq!(texture.pixels, le16(&[1, 2, 0, 65535]));
    }

    #[test]
    fn integer_textures_clamp_and_are_never_filtered() {
        let bytes = le16(&[(-5i16) as u16, 300, 7]);
        let texture = load_raw(
            &bytes,
            raw("TEXTURE_1D", "RGB8UI", &[1], "RGB_INTEGER", "SHORT"),
        )
        .unwrap();
        assert_eq!(texture.format, Format::Rgba8ui);
        assert_eq!(texture.pixels, [0, 255, 7, 1]);
        assert!(!texture.linear);
    }

    #[test]
    fn normalized_data_cannot_fill_an_integer_texture() {
        let error = load_raw(
            &[1],
            raw("TEXTURE_1D", "R8UI", &[1], "RED", "UNSIGNED_BYTE"),
        )
        .unwrap_err();
        assert!(error.message.contains("R8UI"), "{error}");
    }

    #[test]
    fn small_floats_round_to_nearest_even_and_saturate() {
        let ulp = 1.0 / 1024.0;
        assert_eq!(pack_small_float(1.0 + 0.5 * ulp, 10), 0x3c00);
        assert_eq!(pack_small_float(1.0 + 1.5 * ulp, 10), 0x3c02);
        assert_eq!(pack_small_float(1e9, 10), 0x7bff);
        // Rounds up from the subnormals into the smallest normal.
        assert_eq!(pack_small_float(f32::from_bits(0x387f_ffff), 10), 0x0400);
    }

    #[test]
    fn short_file_names_both_lengths() {
        let error = load_raw(
            &[0; 11],
            raw("TEXTURE_2D", "RGB8", &[2, 2], "RGB", "UNSIGNED_BYTE"),
        )
        .unwrap_err();
        assert_eq!(error.origin, "lut.dat");
        assert!(error.message.contains("11"), "{error}");
        assert!(error.message.contains("12"), "{error}");
    }

    #[test]
    fn oversized_dimensions_are_rejected() {
        for dimensions in [[u32::MAX; 3], [1024, 1024, 513]] {
            let error = load_raw(
                &[],
                raw("TEXTURE_3D", "R8", &dimensions, "RED", "UNSIGNED_BYTE"),
            )
            .unwrap_err();
            assert!(error.message.contains("512 MB"), "{error}");
        }
    }

    #[test]
    fn minecraft_paths_name_game_textures() {
        let files = source(&[]);
        let resource = |path: &str| TextureOrigin::Resource {
            path: path.to_owned(),
        };
        for (path, expected) in [
            ("minecraft:dynamic/lightmap_1", TextureOrigin::Lightmap),
            ("minecraft:dynamic/light_map_1", TextureOrigin::Lightmap),
            (
                "minecraft:textures/atlas/blocks.png",
                TextureOrigin::BlockAtlas,
            ),
            (
                "minecraft:textures/atlas/blocks_n.png",
                TextureOrigin::BlockNormals,
            ),
            (
                "minecraft:textures/atlas/blocks_s.png",
                TextureOrigin::BlockSpecular,
            ),
            (
                "minecraft:textures/environment/clouds.png",
                resource("textures/environment/clouds.png"),
            ),
        ] {
            let request = TextureRequest { path, raw: None };
            assert_eq!(load(&files, &request), Ok(expected), "{path}");
        }
    }
}
