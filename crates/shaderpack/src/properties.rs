//! Typed view of `shaders.properties`.

use std::collections::BTreeMap;
use std::collections::hash_map::Entry;
use std::str::FromStr;

use rustc_hash::FxHashMap;

use crate::conditional::Macros;
use crate::source::World;
use crate::textures::{RawDescription, TextureRequest};
use crate::types::{
    AlphaTest, Blend, Compare, Dimension, Extent, Factor, Format, PackError, ProgramSettings,
    Target, Viewport, WorkGroups,
};

const ORIGIN: &str = "shaders.properties";
const MAX_IMAGES: usize = 16;
const MAX_BUFFER_INDEX: u8 = 8;
const BLANK: [char; 3] = [' ', '\t', '\x0c'];

/// Everything a pack configures outside its shader sources, options aside.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Properties {
    pub flags: Flags,
    /// Extents of `colortexN` buffers that differ from the view size.
    pub sizes: BTreeMap<Target, Extent>,
    /// `texture.<stage>.<name>` lines in file order; see [`Self::textures_for`].
    pub textures: Vec<CustomTexture>,
    /// Replaces the generated `noisetex`.
    pub noise: Option<TextureSource>,
    /// `customTexture.<name>`, by sampler name.
    pub named_textures: BTreeMap<String, TextureSource>,
    pub images: Vec<CustomImage>,
    pub buffers: BTreeMap<u8, BufferObject>,
    pub required_features: Vec<String>,
    pub optional_features: Vec<String>,
    /// Custom uniforms and variables in file order.
    pub custom: Vec<CustomDefinition>,
    blend: PerProgram<Blend>,
    buffer_blend: PerProgram<BTreeMap<Target, Blend>>,
    alpha_test: PerProgram<Option<AlphaTest>>,
    viewport: PerProgram<Viewport>,
    flips: PerProgram<BTreeMap<Target, bool>>,
    conditions: PerProgram<Condition>,
    indirect: PerProgram<WorkGroups>,
}

/// Switches for what the game draws and how.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Flags {
    pub sun: bool,
    pub moon: bool,
    pub stars: bool,
    pub sky: bool,
    /// `None` leaves the choice to the user.
    pub clouds: Option<Clouds>,
    pub vignette: bool,
    pub underwater_overlay: bool,
    /// Shade vertex colours by face direction.
    pub old_lighting: bool,
    /// Ambient occlusion goes to the alpha of the vertex colour, not its RGB.
    pub separate_ao: bool,
    pub shadow_terrain: bool,
    pub shadow_translucent: bool,
    pub shadow_entities: bool,
    pub shadow_block_entities: bool,
    /// `None` draws the shadow pass when a program reads its buffers.
    pub shadow_enabled: Option<bool>,
    /// `None` when the pack does not choose.
    pub shadow_culling: Option<ShadowCulling>,
    pub back_faces: BackFaces,
    pub frustum_culling: bool,
    pub occlusion_culling: bool,
    /// `None` is `Mixed` without deferred programs and `After` with them.
    pub particles: Option<ParticleOrder>,
    pub rain_depth: bool,
    pub beacon_beam_depth: bool,
    pub supports_color_correction: bool,
    /// Skip the terrain and entity passes, but not shadows or full-screen programs.
    pub skip_all_rendering: bool,
    pub voxelize_light_blocks: bool,
    pub allow_concurrent_compute: bool,
}

impl Default for Flags {
    fn default() -> Self {
        Self {
            sun: true,
            moon: true,
            stars: true,
            sky: true,
            clouds: None,
            vignette: true,
            underwater_overlay: true,
            old_lighting: false,
            separate_ao: false,
            shadow_terrain: true,
            shadow_translucent: true,
            shadow_entities: true,
            shadow_block_entities: true,
            shadow_enabled: None,
            shadow_culling: None,
            back_faces: BackFaces::default(),
            frustum_culling: true,
            occlusion_culling: true,
            particles: None,
            rain_depth: false,
            beacon_beam_depth: false,
            supports_color_correction: false,
            skip_all_rendering: false,
            voxelize_light_blocks: false,
            allow_concurrent_compute: false,
        }
    }
}

/// Render layers whose back faces are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct BackFaces {
    pub solid: bool,
    pub cutout: bool,
    pub cutout_mipped: bool,
    pub translucent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Clouds {
    Fast,
    Fancy,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum ShadowCulling {
    On,
    Off,
    /// Culls only beyond `voxelDistance`.
    Reversed,
}

/// When particles are drawn relative to the deferred programs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum ParticleOrder {
    Before,
    /// Opaque particles before, translucent ones after.
    Mixed,
    After,
}

/// The programs a `texture.<stage>.<name>` line applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Stage {
    Setup,
    Begin,
    Shadowcomp,
    Prepare,
    /// Scene programs, `shadow` included.
    Gbuffers,
    Deferred,
    /// `composite` programs and `final`.
    Composite,
}

impl Stage {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "setup" => Self::Setup,
            "begin" => Self::Begin,
            "shadowcomp" => Self::Shadowcomp,
            "prepare" => Self::Prepare,
            "gbuffers" => Self::Gbuffers,
            "deferred" => Self::Deferred,
            "composite" => Self::Composite,
            _ => return None,
        })
    }

    /// The stage of a program such as `deferred4_a`.
    pub fn of_program(program: &str) -> Option<Self> {
        let family = program.find(|c: char| !c.is_ascii_alphabetic());
        match &program[..family.unwrap_or(program.len())] {
            "shadow" => Some(Self::Gbuffers),
            "final" => Some(Self::Composite),
            family => Self::from_name(family),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomTexture {
    pub stage: Stage,
    /// The sampler as the pack spells it, so possibly a legacy alias.
    /// Several textures may share one when their dimensions differ.
    pub name: String,
    pub source: TextureSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureSource {
    pub path: String,
    pub raw: Option<RawTexture>,
}

/// Owned counterpart of [`RawDescription`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTexture {
    pub kind: String,
    pub internal: String,
    pub dimensions: Vec<u32>,
    pub pixel_format: String,
    pub pixel_type: String,
}

impl TextureSource {
    pub fn request(&self) -> TextureRequest<'_> {
        TextureRequest {
            path: &self.path,
            raw: self.raw.as_ref().map(|raw| RawDescription {
                kind: &raw.kind,
                internal: &raw.internal,
                dimensions: &raw.dimensions,
                pixel_format: &raw.pixel_format,
                pixel_type: &raw.pixel_type,
            }),
        }
    }

    fn parse(tokens: &[&str]) -> Result<Self, String> {
        let (path, raw) = match tokens {
            [path] => (path, None),
            [
                path,
                kind,
                internal,
                dimensions @ ..,
                pixel_format,
                pixel_type,
            ] => {
                let axes = match *kind {
                    "TEXTURE_1D" => 1,
                    "TEXTURE_2D" | "TEXTURE_RECTANGLE" => 2,
                    "TEXTURE_3D" => 3,
                    _ => return Err(format!("unknown texture type `{kind}`")),
                };
                if dimensions.len() != axes {
                    return Err(format!(
                        "{kind} needs {axes} dimensions, found {}",
                        dimensions.len()
                    ));
                }
                let raw = RawTexture {
                    kind: (*kind).to_owned(),
                    internal: (*internal).to_owned(),
                    dimensions: dimensions
                        .iter()
                        .map(|token| pixels(token))
                        .collect::<Result<_, _>>()?,
                    pixel_format: (*pixel_format).to_owned(),
                    pixel_type: (*pixel_type).to_owned(),
                };
                (path, Some(raw))
            }
            _ => {
                return Err(expected(
                    "a path, or a path, type, internal format, dimensions, pixel format and pixel type",
                    &tokens.join(" "),
                ));
            }
        };
        Ok(Self {
            path: (*path).to_owned(),
            raw,
        })
    }
}

/// An `image.<name>` line: a texture programs write as an image and read
/// through a sampler.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomImage {
    pub name: String,
    pub sampler: String,
    pub format: Format,
    pub dimension: Dimension,
    /// Clear before every frame.
    pub clear: bool,
    pub size: Extent,
}

/// A `bufferObject.<index>` line.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum BufferObject {
    Fixed {
        bytes: u64,
    },
    /// `floor(width * scale[0]) * floor(height * scale[1])` elements of
    /// `stride` bytes for a view of `width` by `height` pixels.
    Relative {
        stride: u64,
        scale: [f32; 2],
    },
    /// Starts with the contents of a file, which must not exceed `bytes`.
    File {
        bytes: u64,
        path: String,
    },
}

/// A `uniform.<type>.<name>` or `variable.<type>.<name>` line, unevaluated.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomDefinition {
    /// False for variables, which only other definitions can read.
    pub uniform: bool,
    pub ty: String,
    pub name: String,
    pub expression: String,
}

/// Values by program name: for every world, then per [`World`].
type PerProgram<T> = [BTreeMap<String, T>; 4];

const EVERY_WORLD: usize = 0;
const OVERWORLD: usize = 1;
const NETHER: usize = 2;
const END: usize = 3;

fn world_scope(world: World) -> usize {
    match world {
        World::Overworld => OVERWORLD,
        World::Nether => NETHER,
        World::End => END,
    }
}

/// Splits `world-1/composite2` into scope and program. `None` for the folders
/// of other dimensions.
fn split_scope(program: &str) -> Option<(usize, &str)> {
    match program.split_once('/') {
        None => Some((EVERY_WORLD, program)),
        Some(("world0", name)) => Some((OVERWORLD, name)),
        Some(("world-1", name)) => Some((NETHER, name)),
        Some(("world1", name)) => Some((END, name)),
        Some(_) => None,
    }
}

fn insert<T>(values: &mut PerProgram<T>, program: &str, value: T) {
    if let Some((scope, name)) = split_scope(program) {
        values[scope].insert(name.to_owned(), value);
    }
}

fn insert_buffer<T>(
    values: &mut PerProgram<BTreeMap<Target, T>>,
    program: &str,
    target: Target,
    value: T,
) {
    if let Some((scope, name)) = split_scope(program) {
        values[scope]
            .entry(name.to_owned())
            .or_default()
            .insert(target, value);
    }
}

fn lookup<'a, T>(values: &'a PerProgram<T>, program: &str, scope: usize) -> Option<&'a T> {
    values[scope]
        .get(program)
        .or_else(|| values[EVERY_WORLD].get(program))
}

fn lookup_buffers<T: Copy>(
    values: &PerProgram<BTreeMap<Target, T>>,
    program: &str,
    scope: usize,
) -> BTreeMap<Target, T> {
    [EVERY_WORLD, scope]
        .into_iter()
        .filter_map(|scope| values[scope].get(program))
        .flatten()
        .map(|(&target, &value)| (target, value))
        .collect()
}

impl Properties {
    /// Reads conditional-free text whose values are all literal.
    ///
    /// Malformed values are reported and skipped. Unknown keys, and those of
    /// dimensions other than [`World`]'s, are ignored.
    pub fn parse(text: &str) -> (Self, Vec<PackError>) {
        Self::parse_with(text, &Macros::new())
    }

    /// [`Self::parse`] for text whose values may name options, as in
    /// `size.buffer.colortex1 = SCALE SCALE`.
    ///
    /// `program.*.enabled` conditions and [`Self::custom`] expressions keep
    /// their names.
    pub fn parse_with(text: &str, macros: &Macros) -> (Self, Vec<PackError>) {
        let mut properties = Self::default();
        let mut errors = Vec::new();
        let mut legacy_particles = None;
        for (key, value) in entries(text) {
            let read = if key == "particles.before.deferred" {
                boolean(&value).map(|before| {
                    legacy_particles = Some(if before {
                        ParticleOrder::Before
                    } else {
                        ParticleOrder::After
                    });
                })
            } else {
                properties.read(&key, &value, macros)
            };
            if let Err(message) = read {
                errors.push(PackError::new(ORIGIN, format!("{key}: {message}")));
            }
        }
        properties.flags.particles = properties.flags.particles.or(legacy_particles);
        (properties, errors)
    }

    /// Whether `program.<program>.enabled` holds. `option` tells whether a
    /// boolean option is on. Programs without a condition are enabled.
    pub fn enabled(&self, program: &str, world: World, option: &dyn Fn(&str) -> bool) -> bool {
        lookup(&self.conditions, program, world_scope(world))
            .is_none_or(|condition| condition.holds(option))
    }

    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn enabling_option(&self, program: &str, world: World) -> Option<&str> {
        let condition = lookup(&self.conditions, program, world_scope(world))?;
        match condition.0.as_slice() {
            [Step::Option(name)] => Some(name),
            _ => None,
        }
    }

    /// What this file sets for a program. `outputs` and `mipmaps` stay empty:
    /// they come from the program's own directives.
    pub fn settings(&self, program: &str, world: World) -> ProgramSettings {
        let scope = world_scope(world);
        ProgramSettings {
            blend: lookup(&self.blend, program, scope).copied(),
            buffer_blend: lookup_buffers(&self.buffer_blend, program, scope),
            alpha_test: lookup(&self.alpha_test, program, scope).copied(),
            viewport: lookup(&self.viewport, program, scope).copied(),
            flips: lookup_buffers(&self.flips, program, scope),
            ..ProgramSettings::default()
        }
    }

    /// The `indirect.<program>` dispatch, which replaces the program's own work groups.
    pub fn indirect(&self, program: &str, world: World) -> Option<WorkGroups> {
        lookup(&self.indirect, program, world_scope(world)).copied()
    }

    /// The [`Self::textures`] bound while `program` runs.
    pub fn textures_for<'a>(
        &'a self,
        program: &str,
    ) -> impl Iterator<Item = &'a CustomTexture> + use<'a> {
        let stage = Stage::of_program(program);
        self.textures
            .iter()
            .filter(move |texture| Some(texture.stage) == stage)
    }

    fn read(&mut self, key: &str, value: &str, macros: &Macros) -> Result<(), String> {
        let flags = &mut self.flags;
        let flag = match key {
            "sun" => &mut flags.sun,
            "moon" => &mut flags.moon,
            "stars" => &mut flags.stars,
            "sky" => &mut flags.sky,
            "vignette" => &mut flags.vignette,
            "underwaterOverlay" => &mut flags.underwater_overlay,
            "oldLighting" => &mut flags.old_lighting,
            "separateAo" => &mut flags.separate_ao,
            "shadowTerrain" => &mut flags.shadow_terrain,
            "shadowTranslucent" => &mut flags.shadow_translucent,
            "shadowEntities" => &mut flags.shadow_entities,
            "shadowBlockEntities" => &mut flags.shadow_block_entities,
            "backFace.solid" => &mut flags.back_faces.solid,
            "backFace.cutout" => &mut flags.back_faces.cutout,
            "backFace.cutoutMipped" => &mut flags.back_faces.cutout_mipped,
            "backFace.translucent" => &mut flags.back_faces.translucent,
            "frustum.culling" => &mut flags.frustum_culling,
            "occlusion.culling" => &mut flags.occlusion_culling,
            "rain.depth" => &mut flags.rain_depth,
            "beacon.beam.depth" => &mut flags.beacon_beam_depth,
            "supportsColorCorrection" => &mut flags.supports_color_correction,
            "skipAllRendering" => &mut flags.skip_all_rendering,
            "voxelizeLightBlocks" => &mut flags.voxelize_light_blocks,
            "allowConcurrentCompute" => &mut flags.allow_concurrent_compute,
            _ => return self.read_structured(key, value, macros),
        };
        *flag = boolean(value)?;
        Ok(())
    }

    fn read_structured(&mut self, key: &str, value: &str, macros: &Macros) -> Result<(), String> {
        let flags = &mut self.flags;
        match key {
            "clouds" => {
                flags.clouds = Some(match value {
                    "fast" => Clouds::Fast,
                    "fancy" => Clouds::Fancy,
                    "off" => Clouds::Off,
                    _ => return Err(expected("fast, fancy or off", value)),
                });
                return Ok(());
            }
            "shadow.enabled" => {
                flags.shadow_enabled = Some(boolean(value)?);
                return Ok(());
            }
            "shadow.culling" => {
                flags.shadow_culling = Some(match value {
                    "true" => ShadowCulling::On,
                    "false" => ShadowCulling::Off,
                    "reversed" => ShadowCulling::Reversed,
                    _ => return Err(expected("true, false or reversed", value)),
                });
                return Ok(());
            }
            "particles.ordering" => {
                flags.particles = Some(match value {
                    "before" => ParticleOrder::Before,
                    "mixed" => ParticleOrder::Mixed,
                    "after" => ParticleOrder::After,
                    _ => return Err(expected("mixed, after or before", value)),
                });
                return Ok(());
            }
            "iris.features.required" => {
                self.required_features = value.split_whitespace().map(str::to_owned).collect();
                return Ok(());
            }
            "iris.features.optional" => {
                self.optional_features = value.split_whitespace().map(str::to_owned).collect();
                return Ok(());
            }
            _ => {}
        }

        let Some((family, name)) = key.split_once('.') else {
            return Ok(());
        };
        let tokens = || -> Vec<&str> {
            value
                .split_whitespace()
                .map(|token| match macros.get(token) {
                    Some(literal) if !literal.is_empty() => literal.as_str(),
                    _ => token,
                })
                .collect()
        };
        match family {
            "blend" => {
                let blend = blend(&tokens())?;
                match name.split_once('.') {
                    Some((program, buffer)) => {
                        insert_buffer(&mut self.buffer_blend, program, target(buffer)?, blend);
                    }
                    None => insert(&mut self.blend, name, blend),
                }
            }
            "alphaTest" => insert(&mut self.alpha_test, name, alpha_test(&tokens())?),
            "scale" => insert(&mut self.viewport, name, viewport(&tokens())?),
            "flip" => {
                let (program, buffer) = name
                    .split_once('.')
                    .ok_or("the key must be flip.<program>.<buffer>")?;
                insert_buffer(&mut self.flips, program, target(buffer)?, boolean(value)?);
            }
            "program" => {
                if let Some(program) = name.strip_suffix(".enabled") {
                    let condition = Condition::parse(value)
                        .ok_or_else(|| expected("a boolean expression", value))?;
                    insert(&mut self.conditions, program, condition);
                }
            }
            "indirect" => insert(&mut self.indirect, name, indirect(&tokens())?),
            "size" => {
                if let Some(buffer) = name.strip_prefix("buffer.") {
                    let target @ Target::Color(_) = target(buffer)? else {
                        return Err("only colortex buffers can be resized".to_owned());
                    };
                    self.sizes.insert(target, buffer_size(&tokens())?);
                }
            }
            "texture" if name == "noise" => self.noise = Some(TextureSource::parse(&tokens())?),
            "texture" => {
                if let Some((stage, name)) = name.split_once('.')
                    && let Some(stage) = Stage::from_name(stage)
                {
                    self.textures.push(CustomTexture {
                        stage,
                        name: without_suffix(name)?.to_owned(),
                        source: TextureSource::parse(&tokens())?,
                    });
                }
            }
            "customTexture" => {
                let source = TextureSource::parse(&tokens())?;
                self.named_textures.insert(name.to_owned(), source);
            }
            "image" => {
                if self.images.len() == MAX_IMAGES {
                    return Err(format!("a pack can define at most {MAX_IMAGES} images"));
                }
                self.images.push(image(name, &tokens())?);
            }
            "bufferObject" => {
                let index = buffer_index(name)?;
                self.buffers.insert(index, buffer_object(&tokens())?);
            }
            "uniform" | "variable" => {
                let (ty, name) = name
                    .split_once('.')
                    .filter(|(ty, name)| !ty.is_empty() && !name.is_empty())
                    .ok_or_else(|| format!("the key must be {family}.<type>.<name>"))?;
                if value.is_empty() {
                    return Err(expected("an expression", value));
                }
                self.custom.push(CustomDefinition {
                    uniform: family == "uniform",
                    ty: ty.to_owned(),
                    name: name.to_owned(),
                    expression: value.to_owned(),
                });
            }
            _ => {}
        }
        Ok(())
    }
}

/// Key-value pairs in Java's `.properties` syntax. A repeated key keeps its
/// first position and its last value.
pub(crate) fn entries(text: &str) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut positions: FxHashMap<String, usize> = FxHashMap::default();
    let mut lines = text.lines();
    let mut joined = String::new();
    while let Some(line) = lines.next() {
        let mut line = line.trim_start_matches(BLANK);
        if line.is_empty() || line.starts_with(['#', '!']) {
            continue;
        }
        if continues(line) {
            joined.clear();
            joined.push_str(line);
            while continues(&joined) {
                joined.pop();
                let Some(next) = lines.next() else { break };
                joined.push_str(next.trim_start_matches(BLANK));
            }
            line = &joined;
        }
        let (key, value) = split_entry(line);
        let (key, value) = (unescape(key), unescape(value));
        match positions.entry(key.clone()) {
            Entry::Occupied(position) => entries[*position.get()].1 = value,
            Entry::Vacant(position) => {
                position.insert(entries.len());
                entries.push((key, value));
            }
        }
    }
    entries
}

/// Whether a line ends with an unescaped backslash.
fn continues(line: &str) -> bool {
    let backslashes = line.bytes().rev().take_while(|&byte| byte == b'\\').count();
    backslashes % 2 == 1
}

fn split_entry(line: &str) -> (&str, &str) {
    let mut escaped = false;
    let end = line.find(|c: char| {
        let ends = !escaped && (matches!(c, '=' | ':') || BLANK.contains(&c));
        escaped = c == '\\' && !escaped;
        ends
    });
    let (key, rest) = line.split_at(end.unwrap_or(line.len()));
    let rest = rest.trim_start_matches(BLANK);
    (key, rest.strip_prefix(['=', ':']).unwrap_or(rest).trim())
}

fn unescape(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('\\') {
        plain.push_str(before);
        let mut after = after.chars();
        match after.next() {
            Some('t') => plain.push('\t'),
            Some('n') => plain.push('\n'),
            Some('r') => plain.push('\r'),
            Some('f') => plain.push('\x0c'),
            Some('u') => {
                let digits = after.as_str().get(..4);
                let code = digits.and_then(|digits| u32::from_str_radix(digits, 16).ok());
                if let Some(c) = code.and_then(char::from_u32) {
                    plain.push(c);
                    after = after.as_str()[4..].chars();
                } else {
                    plain.push('u');
                }
            }
            Some(c) => plain.push(c),
            None => {}
        }
        rest = after.as_str();
    }
    plain.push_str(rest);
    plain
}

fn expected(what: &str, found: &str) -> String {
    if found.is_empty() {
        format!("expected {what}, found nothing")
    } else {
        format!("expected {what}, found `{found}`")
    }
}

fn boolean(value: &str) -> Result<bool, String> {
    value.parse().map_err(|_| expected("true or false", value))
}

fn integer<T: FromStr>(token: &str) -> Result<T, String> {
    token.parse().map_err(|_| expected("an integer", token))
}

fn float(token: &str) -> Result<f32, String> {
    token
        .parse()
        .ok()
        .filter(|value: &f32| value.is_finite())
        .ok_or_else(|| expected("a number", token))
}

fn pixels(token: &str) -> Result<u32, String> {
    integer(token).and_then(|size| match size {
        0 => Err("a size must not be zero".to_owned()),
        _ => Ok(size),
    })
}

fn ratio(token: &str) -> Result<f32, String> {
    let value = float(token)?;
    if value > 0.0 {
        Ok(value)
    } else {
        Err(expected("a number above zero", token))
    }
}

fn target(name: &str) -> Result<Target, String> {
    Target::from_name(name).ok_or_else(|| format!("unknown buffer `{name}`"))
}

/// Drops the `.0` to `.9` that keeps `texture` keys distinct.
fn without_suffix(name: &str) -> Result<&str, String> {
    match name.split_once('.') {
        None => Ok(name),
        Some((name, suffix)) if suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit() => {
            Ok(name)
        }
        Some((_, suffix)) => Err(expected("a suffix from .0 to .9", suffix)),
    }
}

fn blend(tokens: &[&str]) -> Result<Blend, String> {
    match tokens {
        ["off"] => Ok(Blend::Off),
        [src, dst, src_alpha, dst_alpha] => Ok(Blend::On {
            src: factor(src)?,
            dst: factor(dst)?,
            src_alpha: factor(src_alpha)?,
            dst_alpha: factor(dst_alpha)?,
        }),
        _ => Err(expected("off or four blend factors", &tokens.join(" "))),
    }
}

fn factor(token: &str) -> Result<Factor, String> {
    Ok(match token {
        "ZERO" => Factor::Zero,
        "ONE" => Factor::One,
        "SRC_COLOR" => Factor::SrcColor,
        "ONE_MINUS_SRC_COLOR" => Factor::OneMinusSrcColor,
        "DST_COLOR" => Factor::DstColor,
        "ONE_MINUS_DST_COLOR" => Factor::OneMinusDstColor,
        "SRC_ALPHA" => Factor::SrcAlpha,
        "ONE_MINUS_SRC_ALPHA" => Factor::OneMinusSrcAlpha,
        "DST_ALPHA" => Factor::DstAlpha,
        "ONE_MINUS_DST_ALPHA" => Factor::OneMinusDstAlpha,
        "SRC_ALPHA_SATURATE" => Factor::SrcAlphaSaturate,
        _ => return Err(expected("a blend factor", token)),
    })
}

fn alpha_test(tokens: &[&str]) -> Result<Option<AlphaTest>, String> {
    let (function, reference) = match tokens {
        ["off"] => return Ok(None),
        [function, reference] => (*function, float(reference)?),
        _ => {
            return Err(expected(
                "off or a function and a reference value",
                &tokens.join(" "),
            ));
        }
    };
    let compare = match function.strip_prefix("GL_").unwrap_or(function) {
        "NEVER" => Compare::Never,
        "LESS" => Compare::Less,
        "EQUAL" => Compare::Equal,
        "LEQUAL" => Compare::LessEqual,
        "GREATER" => Compare::Greater,
        "NOTEQUAL" => Compare::NotEqual,
        "GEQUAL" => Compare::GreaterEqual,
        "ALWAYS" => Compare::Always,
        _ => return Err(expected("a comparison function", function)),
    };
    Ok(Some(AlphaTest { compare, reference }))
}

fn viewport(tokens: &[&str]) -> Result<Viewport, String> {
    let fraction = |token: &str| {
        float(token).and_then(|value| {
            if (0.0..=1.0).contains(&value) {
                Ok(value)
            } else {
                Err(expected("a number from 0 to 1", token))
            }
        })
    };
    match tokens {
        [scale] => Ok(Viewport {
            scale: fraction(scale)?,
            offset: [0.0; 2],
        }),
        [scale, x, y] => Ok(Viewport {
            scale: fraction(scale)?,
            offset: [fraction(x)?, fraction(y)?],
        }),
        _ => Err(expected(
            "a scale and optionally two offsets",
            &tokens.join(" "),
        )),
    }
}

fn indirect(tokens: &[&str]) -> Result<WorkGroups, String> {
    match tokens {
        [buffer, offset] => Ok(WorkGroups::Indirect {
            buffer: buffer_index(buffer)?,
            offset: integer(offset)?,
        }),
        _ => Err(expected(
            "a bufferObject index and a byte offset",
            &tokens.join(" "),
        )),
    }
}

fn buffer_index(token: &str) -> Result<u8, String> {
    token
        .parse()
        .ok()
        .filter(|&index: &u8| index <= MAX_BUFFER_INDEX)
        .ok_or_else(|| {
            expected(
                &format!("a bufferObject index from 0 to {MAX_BUFFER_INDEX}"),
                token,
            )
        })
}

fn buffer_size(tokens: &[&str]) -> Result<Extent, String> {
    match tokens {
        [width, height] if width.contains('.') || height.contains('.') => {
            Ok(Extent::Relative([ratio(width)?, ratio(height)?]))
        }
        [width, height] => Ok(Extent::Fixed([pixels(width)?, pixels(height)?, 1])),
        _ => Err(expected("a width and a height", &tokens.join(" "))),
    }
}

fn image(name: &str, tokens: &[&str]) -> Result<CustomImage, String> {
    let [
        sampler,
        _pixel_format,
        internal,
        _pixel_type,
        clear,
        relative,
        size @ ..,
    ] = tokens
    else {
        return Err(expected(
            "a sampler, pixel format, internal format, pixel type, clear flag, relative flag and size",
            &tokens.join(" "),
        ));
    };
    let (dimension, size) = match (boolean(relative)?, size) {
        (true, [x, y]) => (Dimension::D2, Extent::Relative([ratio(x)?, ratio(y)?])),
        (false, [x]) => (Dimension::D1, Extent::Fixed([pixels(x)?, 1, 1])),
        (false, [x, y]) => (Dimension::D2, Extent::Fixed([pixels(x)?, pixels(y)?, 1])),
        (false, [x, y, z]) => (
            Dimension::D3,
            Extent::Fixed([pixels(x)?, pixels(y)?, pixels(z)?]),
        ),
        (true, _) => return Err(expected("two relative sizes", &size.join(" "))),
        (false, _) => return Err(expected("one to three sizes", &size.join(" "))),
    };
    Ok(CustomImage {
        name: name.to_owned(),
        sampler: (*sampler).to_owned(),
        format: Format::parse(internal).ok_or_else(|| expected("an image format", internal))?,
        dimension,
        clear: boolean(clear)?,
        size,
    })
}

fn buffer_object(tokens: &[&str]) -> Result<BufferObject, String> {
    let bytes = |token: &str| match integer::<u64>(token)? {
        0 => Err("a size must not be zero".to_owned()),
        bytes => Ok(bytes),
    };
    match tokens {
        [size] => Ok(BufferObject::Fixed {
            bytes: bytes(size)?,
        }),
        [size, path] => Ok(BufferObject::File {
            bytes: bytes(size)?,
            path: (*path).to_owned(),
        }),
        [size, relative, x, y] => Ok(if boolean(relative)? {
            BufferObject::Relative {
                stride: bytes(size)?,
                scale: [ratio(x)?, ratio(y)?],
            }
        } else {
            BufferObject::Fixed {
                bytes: bytes(size)?,
            }
        }),
        _ => Err(expected(
            "a size, a size and a file, or a size, true and two scales",
            &tokens.join(" "),
        )),
    }
}

/// A boolean expression over options, in postfix order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Condition(Vec<Step>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Value(bool),
    Option(String),
    Not,
    And,
    Or,
}

impl Condition {
    fn parse(text: &str) -> Option<Self> {
        let mut steps = Vec::new();
        let mut pending: Vec<&str> = Vec::new();
        let mut operand_next = true;
        let mut rest = text.trim_start();
        while !rest.is_empty() {
            let length = if rest.starts_with("&&") || rest.starts_with("||") {
                2
            } else if rest.starts_with(['!', '(', ')']) {
                1
            } else {
                rest.find(|c: char| !is_name(c)).unwrap_or(rest.len())
            };
            let (token, tail) = rest.split_at(length);
            rest = tail.trim_start();
            match (token, operand_next) {
                ("!" | "(", true) => pending.push(token),
                (")", false) => loop {
                    match pending.pop()? {
                        "(" => break,
                        operator => steps.push(Step::operator(operator)),
                    }
                },
                ("&&" | "||", false) => {
                    while let Some(operator) =
                        pending.pop_if(|operator| precedence(operator) >= precedence(token))
                    {
                        steps.push(Step::operator(operator));
                    }
                    pending.push(token);
                    operand_next = true;
                }
                (name, true) if name.starts_with(is_name) => {
                    steps.push(match name {
                        "true" => Step::Value(true),
                        "false" => Step::Value(false),
                        _ => Step::Option(name.to_owned()),
                    });
                    operand_next = false;
                }
                _ => return None,
            }
        }
        while let Some(operator) = pending.pop() {
            if operator == "(" {
                return None;
            }
            steps.push(Step::operator(operator));
        }
        (!operand_next).then_some(Self(steps))
    }

    fn holds(&self, option: &dyn Fn(&str) -> bool) -> bool {
        let mut stack = Vec::new();
        for step in &self.0 {
            let value = match step {
                Step::Value(value) => *value,
                Step::Option(name) => option(name),
                Step::Not => stack.pop() == Some(false),
                Step::And | Step::Or => {
                    let right = stack.pop() == Some(true);
                    let left = stack.pop() == Some(true);
                    if *step == Step::And {
                        left && right
                    } else {
                        left || right
                    }
                }
            };
            stack.push(value);
        }
        stack.pop() == Some(true)
    }
}

impl Step {
    fn operator(token: &str) -> Self {
        match token {
            "!" => Self::Not,
            "&&" => Self::And,
            _ => Self::Or,
        }
    }
}

fn precedence(operator: &str) -> u8 {
    match operator {
        "!" => 3,
        "&&" => 2,
        "||" => 1,
        _ => 0,
    }
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(text: &str) -> Properties {
        let (properties, errors) = Properties::parse(text);
        assert!(errors.is_empty(), "{errors:?}");
        properties
    }

    #[test]
    fn blends_apply_to_programs_and_single_buffers() {
        let properties = clean(
            "blend.gbuffers_water = SRC_ALPHA ONE_MINUS_SRC_ALPHA ONE ZERO\n\
             blend.gbuffers_water.gaux1 : off\n",
        );
        let settings = properties.settings("gbuffers_water", World::Overworld);
        assert_eq!(
            settings.blend,
            Some(Blend::On {
                src: Factor::SrcAlpha,
                dst: Factor::OneMinusSrcAlpha,
                src_alpha: Factor::One,
                dst_alpha: Factor::Zero,
            })
        );
        assert_eq!(
            settings.buffer_blend,
            BTreeMap::from([(Target::Color(4), Blend::Off)])
        );
    }

    #[test]
    fn world_keys_win_only_in_their_world() {
        let properties = clean(
            "scale.world-1/composite2 = 0.25 0.5 0.75\n\
             scale.composite2 = 0.5\n\
             flip.composite2.colortex1 = true\n\
             flip.composite2.colortex3 = true\n\
             flip.world-1/composite2.colortex1 = false\n\
             alphaTest.world1/composite2 = off\n\
             alphaTest.world7/composite2 = GREATER 0.5\n",
        );
        let nether = properties.settings("composite2", World::Nether);
        assert_eq!(
            nether.viewport,
            Some(Viewport {
                scale: 0.25,
                offset: [0.5, 0.75],
            })
        );
        assert_eq!(
            nether.flips,
            BTreeMap::from([(Target::Color(1), false), (Target::Color(3), true)])
        );
        assert_eq!(nether.alpha_test, None);

        let end = properties.settings("composite2", World::End);
        assert_eq!(end.viewport.map(|viewport| viewport.scale), Some(0.5));
        assert!(end.flips[&Target::Color(1)]);
        assert_eq!(end.alpha_test, Some(None));
    }

    #[test]
    fn enabled_expressions_follow_precedence_and_world() {
        let properties = clean(
            "program.composite.enabled = A || B && !C\n\
             program.deferred.enabled = !(A || B) && true\n\
             program.world1/deferred.enabled = false\n",
        );
        let enabled = |program: &str, on: &[&str]| {
            properties.enabled(program, World::Overworld, &|name| on.contains(&name))
        };
        assert!(enabled("composite", &["A", "C"]));
        assert!(enabled("composite", &["B"]));
        assert!(!enabled("composite", &["B", "C"]));
        assert!(enabled("deferred", &["C"]));
        assert!(!enabled("deferred", &["B"]));
        assert!(enabled("final", &[]));
        assert!(!properties.enabled("deferred", World::End, &|_| false));
    }

    #[test]
    fn only_a_direct_positive_option_can_disable_a_program() {
        let properties = clean(
            "program.prepare_a.enabled = (LIGHT)\n\
             program.world0/prepare_a.enabled = SKY\n\
             program.world1/prepare_a.enabled = SKY && LIGHT\n",
        );
        let gate = |world| properties.enabling_option("prepare_a", world);
        assert_eq!(gate(World::Overworld), Some("SKY"));
        assert_eq!(gate(World::Nether), Some("LIGHT"));
        assert_eq!(gate(World::End), None);
        assert_eq!(
            properties.enabling_option("prepare", World::Overworld),
            None
        );
        for expression in ["true", "!SKY", "SKY || LIGHT", "SKY && !LIGHT"] {
            let properties = clean(&format!("program.final.enabled = {expression}"));
            assert_eq!(properties.enabling_option("final", World::End), None);
        }
    }

    #[test]
    fn broken_enabled_expressions_are_reported() {
        for expression in ["", "A &&", "(A", "A)", "A B", "A & B", "!", "()"] {
            let (_, errors) = Properties::parse(&format!("program.final.enabled={expression}"));
            assert_eq!(errors.len(), 1, "{expression}");
        }
    }

    #[test]
    fn a_decimal_point_makes_sizes_relative() {
        let properties = clean(
            "size.buffer.colortex2 = 256 128\n\
             size.buffer.gaux4 = 1.0 0.5\n",
        );
        assert_eq!(
            properties.sizes,
            BTreeMap::from([
                (Target::Color(2), Extent::Fixed([256, 128, 1])),
                (Target::Color(7), Extent::Relative([1.0, 0.5])),
            ])
        );
    }

    #[test]
    fn values_resolve_options_but_conditions_keep_them() {
        let macros = Macros::from([
            ("SCALE".to_owned(), "0.5".to_owned()),
            ("BLOOM".to_owned(), String::new()),
        ]);
        let (properties, errors) = Properties::parse_with(
            "size.buffer.colortex1 = SCALE SCALE\nprogram.composite.enabled = BLOOM\n",
            &macros,
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            properties.sizes[&Target::Color(1)],
            Extent::Relative([0.5, 0.5])
        );
        assert!(properties.enabled("composite", World::End, &|name| name == "BLOOM"));
    }

    #[test]
    fn buffer_objects_take_three_forms() {
        let (properties, errors) = Properties::parse(
            "bufferObject.0 = 1024\n\
             bufferObject.3 = 16 true 0.5 1\n\
             bufferObject.8 = 64 data/table.bin\n\
             bufferObject.9 = 64\n",
        );
        assert_eq!(
            properties.buffers,
            BTreeMap::from([
                (0, BufferObject::Fixed { bytes: 1024 }),
                (
                    3,
                    BufferObject::Relative {
                        stride: 16,
                        scale: [0.5, 1.0],
                    }
                ),
                (
                    8,
                    BufferObject::File {
                        bytes: 64,
                        path: "data/table.bin".to_owned(),
                    }
                ),
            ])
        );
        assert_eq!(errors.len(), 1);
        assert!(errors[0].message.starts_with("bufferObject.9: "));
    }

    #[test]
    fn images_read_absolute_and_relative_sizes() {
        let properties = clean(
            "image.voxels = voxelSampler red_integer r32ui unsigned_int true false 64 32 16\n\
             image.history = historySampler rgba rgba16f half_float false true 0.5 1\n",
        );
        assert_eq!(
            properties.images,
            [
                CustomImage {
                    name: "voxels".to_owned(),
                    sampler: "voxelSampler".to_owned(),
                    format: Format::R32ui,
                    dimension: Dimension::D3,
                    clear: true,
                    size: Extent::Fixed([64, 32, 16]),
                },
                CustomImage {
                    name: "history".to_owned(),
                    sampler: "historySampler".to_owned(),
                    format: Format::Rgba16f,
                    dimension: Dimension::D2,
                    clear: false,
                    size: Extent::Relative([0.5, 1.0]),
                },
            ]
        );
    }

    #[test]
    fn textures_bind_by_stage_with_raw_descriptions() {
        let properties = clean(
            "texture.composite.gaux1.2 = lut.dat TEXTURE_3D RGBA32F 4 8 16 RGBA FLOAT\n\
             texture.gbuffers.colortex4 = water.png\n",
        );
        let of = |program| -> Vec<_> { properties.textures_for(program).collect() };
        let [lut] = of("final")[..] else {
            panic!("one texture for final")
        };
        assert_eq!(lut.name, "gaux1");
        assert_eq!(
            lut.source.raw.as_ref().map(|raw| raw.dimensions.as_slice()),
            Some(&[4, 8, 16][..])
        );
        assert_eq!(of("shadow"), of("gbuffers_water"));
        assert_eq!(of("shadow").len(), 1);
        assert!(of("shadowcomp1").is_empty());
    }

    #[test]
    fn continued_lines_join_without_their_indentation() {
        let properties = clean(
            "# a comment never continues \\\n\
             uniform.float.glow = if(day == 1, \\\n\
             \t\t1.0, \\\n\
             # 0.5)\n\
             ! another comment\n\
             variable.int.next=2\n",
        );
        let definition = |uniform, ty: &str, name: &str, expression: &str| CustomDefinition {
            uniform,
            ty: ty.to_owned(),
            name: name.to_owned(),
            expression: expression.to_owned(),
        };
        assert_eq!(
            properties.custom,
            [
                definition(true, "float", "glow", "if(day == 1, 1.0, # 0.5)"),
                definition(false, "int", "next", "2"),
            ]
        );
    }

    #[test]
    fn a_malformed_value_leaves_its_neighbours() {
        let (properties, errors) = Properties::parse(
            "sun = false\n\
             moon = maybe\n\
             made.up.key = maybe\n\
             shadow.culling = reversed\n",
        );
        assert!(!properties.flags.sun);
        assert!(properties.flags.moon);
        assert_eq!(
            properties.flags.shadow_culling,
            Some(ShadowCulling::Reversed)
        );
        assert_eq!(
            errors,
            [PackError::new(
                "shaders.properties",
                "moon: expected true or false, found `maybe`"
            )]
        );
    }

    #[test]
    fn particle_ordering_beats_the_legacy_key_in_any_order() {
        let properties = clean("particles.ordering=mixed\nparticles.before.deferred=true\n");
        assert_eq!(properties.flags.particles, Some(ParticleOrder::Mixed));
        let properties = clean("particles.before.deferred=true\n");
        assert_eq!(properties.flags.particles, Some(ParticleOrder::Before));
    }
}
