//! Settings packs embed in their shader sources as constants and comments.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;

use crate::types::{Format, PackError, ShadowSettings, Target, TargetSettings, WorkGroups};

/// `RENDERTARGETS` indices end below this.
const COLOR_BUFFERS: u8 = 32;
/// How deeply expressions and vector constructors may nest.
const MAX_DEPTH: u8 = 64;
/// Documented `shadowNearPlane` and `shadowFarPlane`.
const SHADOW_PLANES: [f32; 2] = [0.05, 256.0];

/// What one fragment or compute source asks for. [`merge`] resolves the
/// settings that are shared by the whole pack.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Directives {
    /// Buffer index written by each fragment output location. `None` means
    /// buffers 0 to 7 in order, limited to the outputs the program declares.
    pub outputs: Option<Vec<u8>>,
    /// Buffers whose mipmaps must be rebuilt before this program runs.
    pub mipmaps: Vec<Target>,
    /// `None` runs one invocation per pixel of the view.
    pub work_groups: Option<WorkGroups>,
    /// Axes the source leaves out are 1. `None` without any `local_size_*`.
    pub local_size: Option<[u32; 3]>,
    settings: Vec<Setting>,
}

/// Pack-wide settings, folded from every program by [`merge`].
#[derive(Clone, Debug, PartialEq)]
pub struct PackDirectives {
    /// Only the buffers some program configures. `size` is never set: it comes
    /// from `shaders.properties`.
    pub targets: BTreeMap<Target, TargetSettings>,
    pub shadow: ShadowSettings,
    /// Shadow casters are culled beyond this multiple of the shadow distance.
    /// Zero or less culls nothing.
    pub shadow_distance_render_mul: f32,
    /// Entity counterpart of `shadow_distance_render_mul`, relative to terrain.
    pub entity_shadow_distance_mul: f32,
    /// Radius kept from `shadow.culling = reversed`. `None` when no program sets it.
    pub voxel_distance: Option<f32>,
    pub ambient_occlusion_level: f32,
    pub noise_texture_resolution: u32,
    /// Half-lives are in ticks.
    pub center_depth_halflife: f32,
    pub eye_brightness_halflife: f32,
    pub wetness_halflife: f32,
    pub dryness_halflife: f32,
}

impl Default for PackDirectives {
    fn default() -> Self {
        Self {
            targets: BTreeMap::new(),
            shadow: ShadowSettings::default(),
            shadow_distance_render_mul: -1.0,
            entity_shadow_distance_mul: 1.0,
            voxel_distance: None,
            ambient_occlusion_level: 1.0,
            noise_texture_resolution: 256,
            center_depth_halflife: 1.0,
            eye_brightness_halflife: 10.0,
            wetness_halflife: 600.0,
            dryness_halflife: 200.0,
        }
    }
}

/// Folds programs given in pipeline order. The last program to set a value wins.
pub fn merge(programs: &[&Directives]) -> PackDirectives {
    let mut pack = PackDirectives::default();
    for setting in programs.iter().flat_map(|program| &program.settings) {
        setting.apply(&mut pack);
    }
    pack
}

/// Reads the directives of a source whose inactive conditional branches are
/// already gone and whose comments are intact.
///
/// Constants count in code and in block comments, but not after `//`. The last
/// occurrence of a directive wins. Their values may use literals, `+ - * /`,
/// parentheses, and constants or `#define`s from earlier in the source.
/// A known directive with any other value is an error.
pub fn scan(origin: &str, source: &str) -> Result<Directives, PackError> {
    let mut found = Directives::default();
    let mut names = Names::default();
    let mut rest = source;
    let mut in_comment = false;
    while let Some(start) = rest.find(|c: char| matches!(c, '/' | '*') || is_word(c)) {
        rest = &rest[start..];
        if rest.starts_with("//") {
            let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
            let comment_end = if in_comment { line.find("*/") } else { None };
            rest = &rest[comment_end.unwrap_or(line.len())..];
            continue;
        }
        if in_comment {
            if let Some(after) = rest.strip_prefix("*/") {
                in_comment = false;
                rest = after;
                continue;
            }
        } else if let Some(after) = rest.strip_prefix("/*") {
            in_comment = true;
            rest = after;
            let text = &after[..after.find("*/").unwrap_or(after.len())];
            if let Some((name, value)) = text.split_once(':') {
                let (name, value) = (name.trim(), value.trim());
                found
                    .read_comment(name, value)
                    .ok_or_else(|| malformed(origin, name, value))?;
            }
            continue;
        }

        let length = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(length.max(1));
        rest = after;
        let mut parser = Parser {
            rest,
            names: &names,
            depth: 0,
        };
        match word {
            "const" => {
                let Some((ty, name)) = parser.declaration() else {
                    continue;
                };
                rest = parser.rest;
                let mut value = parser;
                if let Some(directive) = Directive::from_declaration(ty, name)
                    && (directive.read(&mut parser, &mut found).is_none() || !parser.eat(';'))
                {
                    return Err(malformed(origin, name, statement(rest)));
                }
                if let Some(value) = value.constant(ty) {
                    names.insert(name, value);
                }
            }
            "define" if !in_comment => {
                parser.rest = rest.lines().next().unwrap_or_default();
                if let Some(name) = parser.word()
                    && !parser.rest.starts_with('(')
                    && let Some(value) = parser.unary()
                    && parser.at_end()
                {
                    names.insert(name, value);
                }
            }
            "local_size_x" | "local_size_y" | "local_size_z" if !in_comment && parser.eat('=') => {
                let size = parser
                    .expression()
                    .and_then(|size| whole(size.number()?))
                    .filter(|&size| size > 0)
                    .ok_or_else(|| {
                        malformed(origin, word, statement(rest).trim_start_matches([' ', '=']))
                    })?;
                let axis = usize::from(word.as_bytes()[word.len() - 1] - b'x');
                found.local_size.get_or_insert([1; 3])[axis] = size;
            }
            _ => {}
        }
    }
    Ok(found)
}

fn malformed(origin: &str, name: &str, value: &str) -> PackError {
    PackError::new(origin, format!("{name}: cannot read `{}`", value.trim()))
}

/// The start of `text` up to the end of its statement or line, for messages.
fn statement(text: &str) -> &str {
    text.split([';', '\n']).next().unwrap_or_default()
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Setting {
    Format(Target, Format),
    Clear(Target, bool),
    ClearColor(Target, [f32; 4]),
    /// Applies to the shadow buffers whose slot is set.
    Shadow(ShadowFlag, [bool; 2], bool),
    Number(Number, f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShadowFlag {
    HardwareFiltering,
    DepthMipmaps,
    ColorMipmaps,
    DepthNearest,
    ColorNearest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Number {
    ShadowResolution,
    ShadowDistance,
    ShadowDistanceRenderMul,
    EntityShadowDistanceMul,
    ShadowNearPlane,
    ShadowFarPlane,
    ShadowFov,
    ShadowInterval,
    SunPathRotation,
    VoxelDistance,
    AmbientOcclusionLevel,
    NoiseTextureResolution,
    CenterDepthHalflife,
    EyeBrightnessHalflife,
    WetnessHalflife,
    DrynessHalflife,
}

impl Setting {
    fn number(number: Number, value: f64) -> Option<Self> {
        let accepted = match number {
            Number::ShadowResolution | Number::NoiseTextureResolution => value >= 1.0,
            _ => true,
        };
        Some(Self::Number(number, single(value).filter(|_| accepted)?))
    }

    fn apply(self, pack: &mut PackDirectives) {
        match self {
            Self::Format(target, format) => pack.targets.entry(target).or_default().format = format,
            Self::Clear(target, clear) => pack.targets.entry(target).or_default().clear = clear,
            Self::ClearColor(target, color) => {
                pack.targets.entry(target).or_default().clear_color = Some(color);
            }
            Self::Shadow(flag, slots, value) => {
                let shadow = &mut pack.shadow;
                let values = match flag {
                    ShadowFlag::HardwareFiltering => &mut shadow.hardware_filtering,
                    ShadowFlag::DepthMipmaps => &mut shadow.depth_mipmaps,
                    ShadowFlag::ColorMipmaps => &mut shadow.color_mipmaps,
                    ShadowFlag::DepthNearest => &mut shadow.depth_nearest,
                    ShadowFlag::ColorNearest => &mut shadow.color_nearest,
                };
                for (current, selected) in values.iter_mut().zip(slots) {
                    if selected {
                        *current = value;
                    }
                }
            }
            Self::Number(number, value) => {
                let shadow = &mut pack.shadow;
                match number {
                    Number::ShadowResolution => shadow.resolution = value as u32,
                    Number::ShadowDistance => shadow.distance = value,
                    Number::ShadowDistanceRenderMul => pack.shadow_distance_render_mul = value,
                    Number::EntityShadowDistanceMul => pack.entity_shadow_distance_mul = value,
                    Number::ShadowNearPlane => {
                        shadow.planes.get_or_insert(SHADOW_PLANES)[0] = value;
                    }
                    Number::ShadowFarPlane => {
                        shadow.planes.get_or_insert(SHADOW_PLANES)[1] = value;
                    }
                    Number::ShadowFov => shadow.fov = Some(value),
                    Number::ShadowInterval => shadow.interval = value,
                    Number::SunPathRotation => shadow.sun_path_rotation = value,
                    Number::VoxelDistance => pack.voxel_distance = Some(value),
                    Number::AmbientOcclusionLevel => pack.ambient_occlusion_level = value,
                    Number::NoiseTextureResolution => pack.noise_texture_resolution = value as u32,
                    Number::CenterDepthHalflife => pack.center_depth_halflife = value,
                    Number::EyeBrightnessHalflife => pack.eye_brightness_halflife = value,
                    Number::WetnessHalflife => pack.wetness_halflife = value,
                    Number::DrynessHalflife => pack.dryness_halflife = value,
                }
            }
        }
    }
}

impl Number {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "shadowMapResolution" => Self::ShadowResolution,
            "shadowDistance" => Self::ShadowDistance,
            "shadowDistanceRenderMul" => Self::ShadowDistanceRenderMul,
            "entityShadowDistanceMul" => Self::EntityShadowDistanceMul,
            "shadowNearPlane" => Self::ShadowNearPlane,
            "shadowFarPlane" => Self::ShadowFarPlane,
            "shadowMapFov" => Self::ShadowFov,
            "shadowIntervalSize" => Self::ShadowInterval,
            "sunPathRotation" => Self::SunPathRotation,
            "voxelDistance" => Self::VoxelDistance,
            "ambientOcclusionLevel" => Self::AmbientOcclusionLevel,
            "noiseTextureResolution" => Self::NoiseTextureResolution,
            "centerDepthHalflife" => Self::CenterDepthHalflife,
            "eyeBrightnessHalflife" => Self::EyeBrightnessHalflife,
            "wetnessHalflife" => Self::WetnessHalflife,
            "drynessHalflife" => Self::DrynessHalflife,
            _ => return None,
        })
    }
}

impl ShadowFlag {
    fn from_name(name: &str) -> Option<(Self, [bool; 2])> {
        const FIRST: [bool; 2] = [true, false];
        const SECOND: [bool; 2] = [false, true];
        const BOTH: [bool; 2] = [true, true];
        Some(match name {
            "shadowHardwareFiltering" => (Self::HardwareFiltering, BOTH),
            "shadowHardwareFiltering0" => (Self::HardwareFiltering, FIRST),
            "shadowHardwareFiltering1" => (Self::HardwareFiltering, SECOND),
            "generateShadowMipmap" => (Self::DepthMipmaps, BOTH),
            "shadowtexMipmap" | "shadowtex0Mipmap" => (Self::DepthMipmaps, FIRST),
            "shadowtex1Mipmap" => (Self::DepthMipmaps, SECOND),
            "generateShadowColorMipmap" => (Self::ColorMipmaps, BOTH),
            "shadowcolor0Mipmap" | "shadowColor0Mipmap" => (Self::ColorMipmaps, FIRST),
            "shadowcolor1Mipmap" | "shadowColor1Mipmap" => (Self::ColorMipmaps, SECOND),
            "shadowtexNearest" | "shadowtex0Nearest" | "shadow0MinMagNearest" => {
                (Self::DepthNearest, FIRST)
            }
            "shadowtex1Nearest" | "shadow1MinMagNearest" => (Self::DepthNearest, SECOND),
            "shadowcolor0Nearest" | "shadowColor0Nearest" | "shadowColor0MinMagNearest" => {
                (Self::ColorNearest, FIRST)
            }
            "shadowcolor1Nearest" | "shadowColor1Nearest" | "shadowColor1MinMagNearest" => {
                (Self::ColorNearest, SECOND)
            }
            _ => return None,
        })
    }
}

impl Directives {
    /// Reads a `/* NAME:value */` comment. Other comments are no failure.
    fn read_comment(&mut self, name: &str, value: &str) -> Option<()> {
        let number = match name {
            "DRAWBUFFERS" => {
                let digit = |byte: u8| byte.is_ascii_digit().then(|| byte - b'0');
                let outputs: Vec<u8> = value.bytes().map(digit).collect::<Option<_>>()?;
                if outputs.is_empty() {
                    return None;
                }
                self.outputs = Some(outputs);
                return Some(());
            }
            "RENDERTARGETS" => {
                let index = |item: &str| {
                    let index: u8 = item.trim().parse().ok()?;
                    (index < COLOR_BUFFERS).then_some(index)
                };
                self.outputs = Some(value.split(',').map(index).collect::<Option<_>>()?);
                return Some(());
            }
            "GAUX4FORMAT" => {
                let format = Format::parse(value)?;
                self.settings
                    .push(Setting::Format(Target::Color(7), format));
                return Some(());
            }
            "SHADOWRES" => Number::ShadowResolution,
            "SHADOWFOV" => Number::ShadowFov,
            "SHADOWHPL" => Number::ShadowDistance,
            "WETNESSHL" => Number::WetnessHalflife,
            "DRYNESSHL" => Number::DrynessHalflife,
            _ => return Some(()),
        };
        let setting = Setting::number(number, value.parse().ok()?)?;
        self.settings.push(setting);
        Some(())
    }
}

/// A constant whose name and type make it a directive.
enum Directive {
    Format(Target),
    Clear(Target),
    ClearColor(Target),
    Mipmaps(Target),
    Shadow(ShadowFlag, [bool; 2]),
    Number(Number),
    WorkGroups,
    WorkGroupsRender,
}

impl Directive {
    fn from_declaration(ty: &str, name: &str) -> Option<Self> {
        let target = |suffix: &str| name.strip_suffix(suffix).and_then(Target::from_name);
        match ty {
            "int" | "uint" | "float" => target("Format")
                .map(Self::Format)
                .or_else(|| Number::from_name(name).map(Self::Number)),
            "bool" => target("Clear")
                .map(Self::Clear)
                .or_else(|| target("MipmapEnabled").map(Self::Mipmaps))
                .or_else(|| {
                    ShadowFlag::from_name(name).map(|(flag, slots)| Self::Shadow(flag, slots))
                }),
            "vec4" => target("ClearColor").map(Self::ClearColor),
            "ivec3" | "uvec3" if name == "workGroups" => Some(Self::WorkGroups),
            "vec2" if name == "workGroupsRender" => Some(Self::WorkGroupsRender),
            _ => None,
        }
    }

    /// Records the value `parser` stands at. `None` when it is unreadable.
    fn read(self, parser: &mut Parser<'_, '_>, found: &mut Directives) -> Option<()> {
        let setting = match self {
            Self::Format(target) => Setting::Format(target, Format::parse(parser.word()?)?),
            Self::Clear(target) => Setting::Clear(target, parser.boolean()?),
            Self::ClearColor(target) => {
                let [r, g, b, a] = parser.vector::<4>()?.map(single);
                Setting::ClearColor(target, [r?, g?, b?, a?])
            }
            Self::Shadow(flag, slots) => Setting::Shadow(flag, slots, parser.boolean()?),
            Self::Number(number) => Setting::number(number, parser.expression()?.number()?)?,
            Self::Mipmaps(target) => {
                let enabled = parser.boolean()?;
                found.mipmaps.retain(|&other| other != target);
                if enabled {
                    found.mipmaps.push(target);
                }
                return Some(());
            }
            Self::WorkGroups => {
                let [x, y, z] = parser.vector::<3>()?.map(whole);
                found.work_groups = Some(WorkGroups::Fixed([x?, y?, z?]));
                return Some(());
            }
            Self::WorkGroupsRender => {
                let [x, y] = parser
                    .vector::<2>()?
                    .map(|scale| single(scale).filter(|&scale| scale > 0.0));
                found.work_groups = Some(WorkGroups::Relative([x?, y?]));
                return Some(());
            }
        };
        found.settings.push(setting);
        Some(())
    }
}

fn single(value: f64) -> Option<f32> {
    Some(value as f32).filter(|value| value.is_finite())
}

fn whole(value: f64) -> Option<u32> {
    let fits = value.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&value);
    fits.then_some(value as u32)
}

type Names<'a> = FxHashMap<&'a str, Value>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl Value {
    fn number(self) -> Option<f64> {
        match self {
            Self::Int(value) => Some(value as f64),
            Self::Float(value) => Some(value),
            Self::Bool(_) => None,
        }
    }

    /// Applies one of `+ - * /` with GLSL's integer rules.
    fn combine(self, operator: char, other: Self) -> Option<Self> {
        if let (Self::Int(left), Self::Int(right)) = (self, other) {
            return match operator {
                '+' => left.checked_add(right),
                '-' => left.checked_sub(right),
                '*' => left.checked_mul(right),
                _ => left.checked_div(right),
            }
            .map(Self::Int);
        }
        let (left, right) = (self.number()?, other.number()?);
        Some(Self::Float(match operator {
            '+' => left + right,
            '-' => left - right,
            '*' => left * right,
            _ => left / right,
        }))
    }
}

/// Reads tokens off the front of `rest`. Every reader skips blanks and comments
/// first, and leaves `rest` anywhere when it returns `None`.
#[derive(Clone, Copy)]
struct Parser<'a, 'n> {
    rest: &'a str,
    names: &'n Names<'a>,
    depth: u8,
}

impl<'a> Parser<'a, '_> {
    fn skip_blank(&mut self) {
        loop {
            self.rest = self.rest.trim_start();
            let end = if self.rest.starts_with("//") {
                self.rest.find('\n')
            } else if let Some(comment) = self.rest.strip_prefix("/*") {
                comment.find("*/").map(|end| end + 4)
            } else {
                return;
            };
            self.rest = &self.rest[end.unwrap_or(self.rest.len())..];
        }
    }

    fn at_end(&mut self) -> bool {
        self.skip_blank();
        self.rest.is_empty()
    }

    fn eat(&mut self, token: char) -> bool {
        self.skip_blank();
        let after = self.rest.strip_prefix(token);
        self.rest = after.unwrap_or(self.rest);
        after.is_some()
    }

    fn word(&mut self) -> Option<&'a str> {
        self.skip_blank();
        let end = self.rest.find(|c| !is_word(c)).unwrap_or(self.rest.len());
        let (word, after) = self.rest.split_at(end);
        self.rest = after;
        (!word.is_empty()).then_some(word)
    }

    /// The type and name of a `const` declaration, up to and including its `=`.
    fn declaration(&mut self) -> Option<(&'a str, &'a str)> {
        let mut ty = self.word()?;
        if matches!(ty, "lowp" | "mediump" | "highp") {
            ty = self.word()?;
        }
        let name = self.word()?;
        self.eat('=').then_some((ty, name))
    }

    /// The value of a scalar constant declared as `ty`.
    fn constant(&mut self, ty: &str) -> Option<Value> {
        if !matches!(ty, "int" | "uint" | "float" | "bool") {
            return None;
        }
        let value = self.expression()?;
        match (ty, value) {
            ("float", _) => value.number().map(Value::Float),
            ("bool", Value::Bool(_)) | ("int" | "uint", Value::Int(_)) => Some(value),
            _ => None,
        }
    }

    fn boolean(&mut self) -> Option<bool> {
        match self.expression()? {
            Value::Bool(value) => Some(value),
            _ => None,
        }
    }

    fn vector<const N: usize>(&mut self) -> Option<[f64; N]> {
        let mut components = Vec::with_capacity(N);
        self.constructor(&mut components)?;
        components.try_into().ok()
    }

    /// Appends the components of `vecN(..)`, whose arguments may be vectors.
    fn constructor(&mut self, components: &mut Vec<f64>) -> Option<()> {
        let width = vector_width(self.word()?)?;
        let start = components.len();
        self.descend()?;
        if !self.eat('(') {
            return None;
        }
        loop {
            let mut ahead = *self;
            if ahead.word().and_then(vector_width).is_some() {
                self.constructor(components)?;
            } else {
                components.push(self.expression()?.number()?);
            }
            if self.eat(')') {
                break;
            }
            if !self.eat(',') {
                return None;
            }
        }
        self.depth -= 1;
        if let [scalar] = components[start..] {
            components.resize(start + width, scalar);
        }
        (components.len() == start + width).then_some(())
    }

    fn descend(&mut self) -> Option<()> {
        self.depth += 1;
        (self.depth <= MAX_DEPTH).then_some(())
    }

    fn expression(&mut self) -> Option<Value> {
        self.chain(['+', '-'], Self::term)
    }

    fn term(&mut self) -> Option<Value> {
        self.chain(['*', '/'], Self::unary)
    }

    fn chain(
        &mut self,
        operators: [char; 2],
        operand: fn(&mut Self) -> Option<Value>,
    ) -> Option<Value> {
        let mut left = operand(self)?;
        while let Some(operator) = operators.into_iter().find(|&operator| self.eat(operator)) {
            left = left.combine(operator, operand(self)?)?;
        }
        Some(left)
    }

    fn unary(&mut self) -> Option<Value> {
        let mut negative = false;
        loop {
            if self.eat('-') {
                negative = !negative;
            } else if !self.eat('+') {
                break;
            }
        }
        let value = self.primary()?;
        if negative {
            Value::Int(-1).combine('*', value)
        } else {
            Some(value)
        }
    }

    fn primary(&mut self) -> Option<Value> {
        if self.eat('(') {
            self.descend()?;
            let value = self.expression()?;
            self.depth -= 1;
            return self.eat(')').then_some(value);
        }
        if self
            .rest
            .starts_with(|c: char| c.is_ascii_digit() || c == '.')
        {
            return self.literal();
        }
        match self.word()? {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            name => self.names.get(name).copied(),
        }
    }

    /// A decimal literal with an optional exponent and type suffix.
    fn literal(&mut self) -> Option<Value> {
        let bytes = self.rest.as_bytes();
        let digits = |from: usize| {
            let count = bytes[from..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit());
            from + count.count()
        };
        let mut end = digits(0);
        let mut float = false;
        if bytes.get(end) == Some(&b'.') {
            float = true;
            end = digits(end + 1);
        }
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            let signed = matches!(bytes.get(end + 1), Some(b'+' | b'-'));
            let start = end + 1 + usize::from(signed);
            if bytes.get(start).is_some_and(u8::is_ascii_digit) {
                float = true;
                end = digits(start);
            }
        }
        let (number, after) = self.rest.split_at(end);
        let suffix = &after[..after.find(|c| !is_word(c)).unwrap_or(after.len())];
        self.rest = &after[suffix.len()..];
        match suffix {
            "" => {}
            "f" | "F" | "lf" | "LF" => float = true,
            "u" | "U" if !float => {}
            _ => return None,
        }
        if float {
            number.parse().ok().map(Value::Float)
        } else {
            number.parse().ok().map(Value::Int)
        }
    }
}

fn vector_width(name: &str) -> Option<usize> {
    match name {
        "vec2" | "ivec2" | "uvec2" => Some(2),
        "vec3" | "ivec3" | "uvec3" => Some(3),
        "vec4" | "ivec4" | "uvec4" => Some(4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &str) -> Directives {
        scan("composite", source).expect("readable directives")
    }

    #[test]
    fn the_last_active_output_list_wins() {
        let targets_last = "/* DRAWBUFFERS:0257 */\n/* RENDERTARGETS: 0,2,11 */\n";
        assert_eq!(read(targets_last).outputs, Some(vec![0, 2, 11]));

        let buffers_last = "/* RENDERTARGETS: 0,2,11 */\n/*DRAWBUFFERS:0257*/\n\
                            // /* RENDERTARGETS: 4 */\n";
        assert_eq!(read(buffers_last).outputs, Some(vec![0, 2, 5, 7]));

        assert_eq!(read("void main() {}").outputs, None);
    }

    #[test]
    fn formats_hide_in_block_comments_but_not_behind_slashes() {
        let directives = read(
            "/*\n\
             const int colortex1Format = RGBA16F; // scene\n\
             const int gaux4Format = R11F_G11F_B10F;\n\
             //const int colortex2Format = R8;\n\
             */\n\
             // const int colortex1Format = R8;\n",
        );
        let targets = merge(&[&directives]).targets;
        let formats: Vec<_> = targets
            .iter()
            .map(|(&target, settings)| (target, settings.format))
            .collect();
        assert_eq!(
            formats,
            [
                (Target::Color(1), Format::Rgba16f),
                (Target::Color(7), Format::R11fG11fB10f),
            ]
        );
    }

    #[test]
    fn code_after_a_comment_ending_in_slashes_is_read() {
        let directives = read("/* see https://example.com //*/ const bool gaux1Clear = false;");
        assert!(!merge(&[&directives]).targets[&Target::Color(4)].clear);
    }

    #[test]
    fn clear_colours_accept_every_constructor_form() {
        let directives = read(
            "const vec4 colortex0ClearColor = vec4(0.25);\n\
             const vec4 gnormalClearColor = vec4(1, .5, 0.0f, -1e0);\n\
             const vec4 shadowcolor1ClearColor = vec4(vec3(0.0), 1.0 / 2.0);\n",
        );
        let targets = merge(&[&directives]).targets;
        let color = |target| targets[&target].clear_color;
        assert_eq!(color(Target::Color(0)), Some([0.25; 4]));
        assert_eq!(color(Target::Color(2)), Some([1.0, 0.5, 0.0, -1.0]));
        assert_eq!(color(Target::Shadow(1)), Some([0.0, 0.0, 0.0, 0.5]));
        assert!(scan("final", "const vec4 gcolorClearColor = vec4(1.0, 0.0);").is_err());
    }

    #[test]
    fn constants_evaluate_expressions_over_earlier_names() {
        let directives = read(
            "#define TILE 512 // [256 512]\n\
             #define HALF(x) x / 2\n\
             const int tiles = 7 / 2;\n\
             const int shadowMapResolution = (tiles + 1) * TILE;\n\
             const float reach = 100;\n\
             const float shadowDistance = reach / 8 - -2.5;\n\
             const float sunPathRotation = -40.0;\n",
        );
        let shadow = merge(&[&directives]).shadow;
        assert_eq!(shadow.resolution, 2048);
        assert_eq!(shadow.distance, 15.0);
        assert_eq!(shadow.sun_path_rotation, -40.0);
    }

    #[test]
    fn legacy_comments_set_shadow_values() {
        let directives =
            read("/* SHADOWRES:2048 */ /* SHADOWFOV:90.0 */ /* SHADOWHPL:80.0 */ /* Note: x */");
        let shadow = merge(&[&directives]).shadow;
        assert_eq!(shadow.resolution, 2048);
        assert_eq!(shadow.fov, Some(90.0));
        assert_eq!(shadow.distance, 80.0);
    }

    #[test]
    fn compute_sources_declare_groups_and_local_size() {
        let fixed = read(
            "const int side = 64;\n\
             layout (local_size_x = 8, local_size_z = side / 16) in;\n\
             const ivec3 workGroups = ivec3(side / 8, 4, 1);\n",
        );
        assert_eq!(fixed.local_size, Some([8, 1, 4]));
        assert_eq!(fixed.work_groups, Some(WorkGroups::Fixed([8, 4, 1])));

        let relative = read("const vec2 workGroupsRender = vec2(0.5f, 0.25);");
        assert_eq!(
            relative.work_groups,
            Some(WorkGroups::Relative([0.5, 0.25]))
        );
        assert!(scan("composite", "layout(local_size_x = 0) in;").is_err());
    }

    #[test]
    fn a_repeated_mipmap_directive_replaces_the_first() {
        let directives = read(
            "const bool colortex0MipmapEnabled = true;\n\
             const bool compositeMipmapEnabled = true;\n\
             const bool colortex0MipmapEnabled = false;\n",
        );
        assert_eq!(directives.mipmaps, [Target::Color(3)]);
    }

    #[test]
    fn later_programs_override_only_what_they_set() {
        let first = read(
            "const int colortex3Format = RGBA16F;\n\
             const bool colortex3Clear = false;\n\
             const bool shadowHardwareFiltering = true;\n\
             const float shadowFarPlane = 512.0;\n\
             const float wetnessHalflife = 70.0;\n",
        );
        let second = read(
            "const int compositeFormat = R8;\n\
             const bool shadowHardwareFiltering1 = false;\n",
        );
        let pack = merge(&[&first, &second]);
        assert_eq!(
            pack.targets,
            BTreeMap::from([(
                Target::Color(3),
                TargetSettings {
                    format: Format::R8,
                    clear: false,
                    ..TargetSettings::default()
                }
            )])
        );
        assert_eq!(pack.shadow.hardware_filtering, [true, false]);
        assert_eq!(pack.shadow.planes, Some([0.05, 512.0]));
        assert_eq!(pack.wetness_halflife, 70.0);
        assert_eq!(pack.dryness_halflife, 200.0);

        let reversed = merge(&[&second, &first]);
        assert_eq!(reversed.targets[&Target::Color(3)].format, Format::Rgba16f);
    }

    #[test]
    fn unreadable_directives_name_the_program_and_constant() {
        assert_eq!(
            scan("deferred2", "const int colortex5Format = RGBA17;"),
            Err(PackError::new(
                "deferred2",
                "colortex5Format: cannot read `RGBA17`"
            ))
        );
        assert!(scan("final", "/* RENDERTARGETS: 0,32 */").is_err());
        assert!(scan("final", "const int shadowMapResolution = 1 / 0;").is_err());
        let nested = format!("const float shadowDistance = {}1.0;", "(".repeat(100_000));
        assert!(scan("final", &nested).is_err());
    }

    #[test]
    fn other_constants_never_fail() {
        let directives = read(
            "const float shadowBias = exp2(-4.0);\n\
             const vec3 workGroups = tint;\n\
             void light(const in vec3 shadowDistance) {}\n",
        );
        assert_eq!(directives, Directives::default());
    }
}
