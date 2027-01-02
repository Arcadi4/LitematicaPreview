//! Custom uniforms and variables of `shaders.properties`.

use std::array;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::io::{self, Write};
use std::ops::Range;

use rustc_hash::FxHashMap;

use crate::types::PackError;

const ORIGIN: &str = "shaders.properties";
const MAX_DEPTH: usize = 128;

/// The value of the `biome` parameter is an index into this table.
const BIOMES: [&str; 68] = [
    "badlands",
    "bamboo_jungle",
    "basalt_deltas",
    "beach",
    "birch_forest",
    "cherry_grove",
    "cold_ocean",
    "crimson_forest",
    "dappled_forest",
    "dark_forest",
    "deep_cold_ocean",
    "deep_dark",
    "deep_frozen_ocean",
    "deep_lukewarm_ocean",
    "deep_ocean",
    "desert",
    "dripstone_caves",
    "end_barrens",
    "end_highlands",
    "end_midlands",
    "eroded_badlands",
    "flower_forest",
    "forest",
    "frozen_ocean",
    "frozen_peaks",
    "frozen_river",
    "grove",
    "ice_caves",
    "ice_spikes",
    "jagged_peaks",
    "jungle",
    "lukewarm_ocean",
    "lush_caves",
    "mangrove_swamp",
    "meadow",
    "mushroom_fields",
    "nether_wastes",
    "ocean",
    "old_growth_birch_forest",
    "old_growth_pine_taiga",
    "old_growth_spruce_taiga",
    "pale_garden",
    "plains",
    "river",
    "savanna",
    "savanna_plateau",
    "small_end_islands",
    "snowy_beach",
    "snowy_plains",
    "snowy_slopes",
    "snowy_taiga",
    "soul_sand_valley",
    "sparse_jungle",
    "stony_peaks",
    "stony_shore",
    "sulfur_caves",
    "sunflower_plains",
    "swamp",
    "taiga",
    "the_end",
    "the_void",
    "warm_ocean",
    "warped_forest",
    "windswept_forest",
    "windswept_gravelly_hills",
    "windswept_hills",
    "windswept_savanna",
    "wooded_badlands",
];

/// Matches no biome. `BIOME_*` constants of modded and removed biomes have this value.
const UNKNOWN_BIOME: i32 = -1;

const CATEGORIES: [&str; 17] = [
    "NONE",
    "TAIGA",
    "EXTREME_HILLS",
    "JUNGLE",
    "MESA",
    "PLAINS",
    "SAVANNA",
    "ICY",
    "THE_END",
    "BEACH",
    "FOREST",
    "OCEAN",
    "DESERT",
    "RIVER",
    "SWAMP",
    "MUSHROOM",
    "NETHER",
];

const PRECIPITATIONS: [&str; 3] = ["NONE", "RAIN", "SNOW"];

fn index_of(table: &[&str], name: &str) -> Option<i32> {
    table
        .iter()
        .position(|entry| entry.eq_ignore_ascii_case(name))
        .map(|index| index as i32)
}

/// The number packs compare with `BIOME_*`, for a vanilla biome such as `plains`
/// or `minecraft:plains`. Case is ignored.
pub fn biome_id(name: &str) -> Option<i32> {
    index_of(&BIOMES, name.strip_prefix("minecraft:").unwrap_or(name))
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Value {
    Bool(bool),
    Int(i32),
    Float(f32),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Vec4([f32; 4]),
}

impl Value {
    fn zero(ty: &str) -> Option<Self> {
        Some(match ty {
            "bool" => Self::Bool(false),
            "int" => Self::Int(0),
            "float" => Self::Float(0.0),
            "vec2" => Self::Vec2([0.0; 2]),
            "vec3" => Self::Vec3([0.0; 3]),
            "vec4" => Self::Vec4([0.0; 4]),
            _ => return None,
        })
    }

    /// The component count and components. A scalar fills all four.
    fn lanes(self) -> (usize, [f32; 4]) {
        match self {
            Self::Bool(value) => (1, [f32::from(u8::from(value)); 4]),
            Self::Int(value) => (1, [value as f32; 4]),
            Self::Float(value) => (1, [value; 4]),
            Self::Vec2([x, y]) => (2, [x, y, 0.0, 0.0]),
            Self::Vec3([x, y, z]) => (3, [x, y, z, 0.0]),
            Self::Vec4(value) => (4, value),
        }
    }

    /// Replaces NaN with 0, so no operand of a later operation is NaN.
    fn from_lanes(count: usize, lanes: [f32; 4]) -> Self {
        let [x, y, z, w] = lanes.map(|lane| if lane.is_nan() { 0.0 } else { lane });
        match count {
            1 => Self::Float(x),
            2 => Self::Vec2([x, y]),
            3 => Self::Vec3([x, y, z]),
            _ => Self::Vec4([x, y, z, w]),
        }
    }

    fn float(value: f32) -> Self {
        Self::from_lanes(1, [value; 4])
    }

    fn without_nan(self) -> Self {
        match self {
            Self::Bool(_) | Self::Int(_) => self,
            _ => {
                let (count, lanes) = self.lanes();
                Self::from_lanes(count, lanes)
            }
        }
    }

    fn number(self) -> f32 {
        self.lanes().1[0]
    }

    /// `None` for values that are not exact integers by type.
    fn exact(self) -> Option<i32> {
        match self {
            Self::Bool(value) => Some(i32::from(value)),
            Self::Int(value) => Some(value),
            _ => None,
        }
    }

    fn integer(self) -> i32 {
        self.exact().unwrap_or_else(|| self.number() as i32)
    }

    fn truthy(self) -> bool {
        self.number() != 0.0
    }

    fn element(self, index: usize) -> Self {
        let (count, lanes) = self.lanes();
        Self::Float(if count > 1 && index < count {
            lanes[index]
        } else {
            0.0
        })
    }

    /// Converts between scalar types. A different component count gives zero.
    fn convert_like(self, like: Self) -> Self {
        let (count, lanes) = self.lanes();
        let (expected, _) = like.lanes();
        if count != expected {
            return Self::from_lanes(expected, [0.0; 4]).convert_like(like);
        }
        match like {
            Self::Bool(_) => Self::Bool(self.truthy()),
            Self::Int(_) => Self::Int(self.integer()),
            _ => Self::from_lanes(count, lanes),
        }
    }

    fn same(self, other: Self) -> bool {
        match (self.exact(), other.exact()) {
            (Some(a), Some(b)) => a == b,
            _ => self.lanes() == other.lanes(),
        }
    }

    fn order(self, other: Self) -> Option<Ordering> {
        match (self.exact(), other.exact()) {
            (Some(a), Some(b)) => Some(a.cmp(&b)),
            _ => self.number().partial_cmp(&other.number()),
        }
    }

    /// Stays an integer when both operands are and `exact` has a result.
    fn combine(
        self,
        other: Self,
        exact: impl Fn(i32, i32) -> Option<i32>,
        float: impl Fn(f32, f32) -> f32,
    ) -> Self {
        let integer = self
            .exact()
            .zip(other.exact())
            .and_then(|(a, b)| exact(a, b));
        if let Some(value) = integer {
            return Self::Int(value);
        }
        let ((left, a), (right, b)) = (self.lanes(), other.lanes());
        if left != right && left != 1 && right != 1 {
            return Self::Float(0.0);
        }
        Self::from_lanes(
            left.max(right),
            array::from_fn(|lane| float(a[lane], b[lane])),
        )
    }

    fn map(self, exact: impl Fn(i32) -> i32, float: impl Fn(f32) -> f32) -> Self {
        if let Some(value) = self.exact() {
            return Self::Int(exact(value));
        }
        let (count, lanes) = self.lanes();
        Self::from_lanes(count, lanes.map(float))
    }

    fn min(self, other: Self) -> Self {
        self.combine(other, |a, b| Some(a.min(b)), f32::min)
    }

    fn max(self, other: Self) -> Self {
        self.combine(other, |a, b| Some(a.max(b)), f32::max)
    }
}

fn divide(a: f32, b: f32) -> f32 {
    if b == 0.0 { 0.0 } else { a / b }
}

fn remainder(a: f32, b: f32) -> f32 {
    if b == 0.0 { 0.0 } else { a % b }
}

fn floor_mod(a: f32, b: f32) -> f32 {
    if b == 0.0 {
        0.0
    } else {
        a - b * (a / b).floor()
    }
}

fn exact_floor_mod(a: i32, b: i32) -> Option<i32> {
    let rest = a.checked_rem(b)?;
    Some(if rest != 0 && (rest < 0) != (b < 0) {
        rest + b
    } else {
        rest
    })
}

fn mix(x: f32, y: f32, amount: f32) -> f32 {
    x + (y - x) * amount
}

/// What expressions remember between calls and frames.
#[derive(Debug, Default)]
struct State {
    /// One entry per `smooth` call: component count and current value.
    smooth: Vec<Option<(usize, [f32; 4])>>,
    random: u32,
    frame: u32,
    frame_seconds: f32,
}

impl State {
    /// SplitMix32.
    fn random_bits(&mut self) -> u32 {
        self.random = self.random.wrapping_add(0x9e37_79b9);
        let mut bits = self.random;
        bits = (bits ^ (bits >> 16)).wrapping_mul(0x21f0_aaad);
        bits = (bits ^ (bits >> 15)).wrapping_mul(0x735a_2d97);
        bits ^ (bits >> 15)
    }

    /// In 0..1.
    fn random_float(&mut self) -> f32 {
        (self.random_bits() >> 8) as f32 / (1 << 24) as f32
    }

    fn decay(&self, seconds: f32) -> f32 {
        if seconds > 0.0 {
            (-self.frame_seconds / seconds).exp()
        } else {
            0.0
        }
    }

    fn smooth(&mut self, site: u32, target: Value, fade_in: f32, fade_out: f32) -> Value {
        let (count, target) = target.lanes();
        let (rise, fall) = (self.decay(fade_in), self.decay(fade_out));
        let entry = &mut self.smooth[site as usize];
        let next = match *entry {
            Some((previous, current)) if previous == count => array::from_fn(|lane| {
                let decay = if target[lane] > current[lane] {
                    rise
                } else {
                    fall
                };
                let next = mix(target[lane], current[lane], decay);
                if next.is_finite() { next } else { target[lane] }
            }),
            _ => target,
        };
        *entry = Some((count, next));
        Value::from_lanes(count, next)
    }
}

/// Component count of an expression, `None` when it depends on an input.
type Shape = Option<usize>;

fn scalars(shapes: impl IntoIterator<Item = Shape>) -> Result<(), String> {
    if shapes.into_iter().flatten().any(|count| count != 1) {
        return Err("takes scalars, not vectors".to_owned());
    }
    Ok(())
}

fn equal_shapes(shapes: impl IntoIterator<Item = Shape>) -> Result<Shape, String> {
    let mut known = shapes.into_iter().flatten();
    let first = known.next();
    if known.any(|count| Some(count) != first) {
        return Err("mixes values with different component counts".to_owned());
    }
    Ok(first)
}

/// Like [`equal_shapes`], but scalars combine with any vector.
fn broadcast_shapes(shapes: &[Shape]) -> Result<Shape, String> {
    let vector = equal_shapes(shapes.iter().copied().filter(|shape| *shape != Some(1)))?;
    Ok(if vector.is_none() && !shapes.contains(&None) {
        Some(1)
    } else {
        vector
    })
}

#[derive(Clone, Copy, Debug)]
enum Function {
    Or,
    And,
    Not,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Radians,
    Degrees,
    Exp,
    Exp2,
    Exp10,
    Pow,
    Log,
    Log2,
    Log10,
    Sqrt,
    Abs,
    Sign,
    Floor,
    Ceil,
    Round,
    Frac,
    Min,
    Max,
    Clamp,
    Mix,
    Lerp,
    Edge,
    FloorMod,
    Random,
    RandomInt,
    If,
    IfBool,
    /// Carries the call's index into [`State::smooth`].
    Smooth(u32),
    Print,
    Between,
    Equals,
    In,
    Vector(usize),
}

/// Binary operators with their precedence. No entry is a prefix of a later one.
const OPERATORS: [(&str, u8, Function); 13] = [
    ("||", 1, Function::Or),
    ("&&", 2, Function::And),
    ("==", 3, Function::Equal),
    ("!=", 3, Function::NotEqual),
    ("<=", 4, Function::LessEqual),
    (">=", 4, Function::GreaterEqual),
    ("<", 4, Function::Less),
    (">", 4, Function::Greater),
    ("+", 5, Function::Add),
    ("-", 5, Function::Subtract),
    ("*", 6, Function::Multiply),
    ("/", 6, Function::Divide),
    ("%", 6, Function::Remainder),
];

impl Function {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "sin" => Self::Sin,
            "cos" => Self::Cos,
            "tan" => Self::Tan,
            "asin" => Self::Asin,
            "acos" => Self::Acos,
            "atan" => Self::Atan,
            "atan2" => Self::Atan2,
            "torad" | "radians" => Self::Radians,
            "todeg" | "degrees" => Self::Degrees,
            "exp" => Self::Exp,
            "exp2" => Self::Exp2,
            "exp10" => Self::Exp10,
            "pow" => Self::Pow,
            "log" => Self::Log,
            "log2" => Self::Log2,
            "log10" => Self::Log10,
            "sqrt" => Self::Sqrt,
            "abs" => Self::Abs,
            "sign" | "signum" => Self::Sign,
            "floor" => Self::Floor,
            "ceil" => Self::Ceil,
            "round" => Self::Round,
            "frac" => Self::Frac,
            "min" => Self::Min,
            "max" => Self::Max,
            "clamp" => Self::Clamp,
            "mix" => Self::Mix,
            "lerp" => Self::Lerp,
            "edge" => Self::Edge,
            "fmod" => Self::FloorMod,
            "random" => Self::Random,
            "randomInt" => Self::RandomInt,
            "if" => Self::If,
            "ifb" => Self::IfBool,
            "smooth" => Self::Smooth(0),
            "print" => Self::Print,
            "between" => Self::Between,
            "equals" => Self::Equals,
            "in" => Self::In,
            "vec2" => Self::Vector(2),
            "vec3" => Self::Vector(3),
            "vec4" => Self::Vector(4),
            _ => return None,
        })
    }

    /// Whether a call may have `count` arguments, not counting the id of `smooth`.
    fn accepts(self, count: usize) -> bool {
        match self {
            Self::Random | Self::RandomInt => count == 0 || count == 2,
            Self::Atan | Self::Log => count == 1 || count == 2,
            Self::Smooth(_) => (1..=3).contains(&count),
            Self::Min | Self::Max | Self::In => count >= 2,
            Self::If | Self::IfBool => count >= 3 && count % 2 == 1,
            Self::Clamp | Self::Mix | Self::Lerp | Self::Print | Self::Between | Self::Equals => {
                count == 3
            }
            Self::Vector(size) => count == size,
            Self::Atan2 | Self::Pow | Self::Edge | Self::FloorMod => count == 2,
            Self::Or
            | Self::And
            | Self::Equal
            | Self::NotEqual
            | Self::Less
            | Self::LessEqual
            | Self::Greater
            | Self::GreaterEqual
            | Self::Add
            | Self::Subtract
            | Self::Multiply
            | Self::Divide
            | Self::Remainder => count == 2,
            _ => count == 1,
        }
    }

    /// Whether equal arguments always give the same result and nothing else happens.
    fn is_pure(self) -> bool {
        !matches!(
            self,
            Self::Random | Self::RandomInt | Self::Smooth(_) | Self::Print
        )
    }

    fn shape(self, arguments: &[Shape]) -> Result<Shape, String> {
        match self {
            Self::Add
            | Self::Subtract
            | Self::Multiply
            | Self::Divide
            | Self::Remainder
            | Self::Abs
            | Self::Floor
            | Self::Ceil
            | Self::Min
            | Self::Max
            | Self::Clamp => broadcast_shapes(arguments),
            Self::Smooth(_) => {
                scalars(arguments[1..].iter().copied())?;
                Ok(arguments[0])
            }
            Self::Print => {
                scalars(arguments[..2].iter().copied())?;
                Ok(arguments[2])
            }
            Self::If => {
                let (pairs, otherwise) = arguments.as_chunks::<2>();
                scalars(pairs.iter().map(|pair| pair[0]))?;
                let otherwise = otherwise.iter().copied();
                equal_shapes(pairs.iter().map(|pair| pair[1]).chain(otherwise))
            }
            Self::Equal | Self::NotEqual | Self::In => {
                equal_shapes(arguments.iter().copied())?;
                Ok(Some(1))
            }
            Self::Vector(size) => {
                scalars(arguments.iter().copied())?;
                Ok(Some(size))
            }
            _ => {
                scalars(arguments.iter().copied())?;
                Ok(Some(1))
            }
        }
    }

    /// `arguments` must satisfy [`Self::accepts`].
    fn apply(self, arguments: &[Value], state: &mut State) -> Value {
        let value = |index: usize| arguments[index];
        let number = |index: usize| arguments[index].number();
        let order = || value(0).order(value(1));
        match self {
            Self::Or => Value::Bool(value(0).truthy() || value(1).truthy()),
            Self::And => Value::Bool(value(0).truthy() && value(1).truthy()),
            Self::Not => Value::Bool(!value(0).truthy()),
            Self::Equal => Value::Bool(value(0).same(value(1))),
            Self::NotEqual => Value::Bool(!value(0).same(value(1))),
            Self::Less => Value::Bool(order().is_some_and(Ordering::is_lt)),
            Self::LessEqual => Value::Bool(order().is_some_and(Ordering::is_le)),
            Self::Greater => Value::Bool(order().is_some_and(Ordering::is_gt)),
            Self::GreaterEqual => Value::Bool(order().is_some_and(Ordering::is_ge)),
            Self::Add => value(0).combine(value(1), i32::checked_add, |a, b| a + b),
            Self::Subtract => value(0).combine(value(1), i32::checked_sub, |a, b| a - b),
            Self::Multiply => value(0).combine(value(1), i32::checked_mul, |a, b| a * b),
            Self::Divide => value(0).combine(value(1), |_, _| None, divide),
            Self::Remainder => value(0).combine(value(1), i32::checked_rem, remainder),
            Self::Sin => Value::float(number(0).sin()),
            Self::Cos => Value::float(number(0).cos()),
            Self::Tan => Value::float(number(0).tan()),
            Self::Asin => Value::float(number(0).asin()),
            Self::Acos => Value::float(number(0).acos()),
            Self::Atan if arguments.len() == 1 => Value::float(number(0).atan()),
            Self::Atan | Self::Atan2 => Value::float(number(0).atan2(number(1))),
            Self::Radians => Value::float(number(0).to_radians()),
            Self::Degrees => Value::float(number(0).to_degrees()),
            Self::Exp => Value::float(number(0).exp()),
            Self::Exp2 => Value::float(number(0).exp2()),
            Self::Exp10 => Value::float(10f32.powf(number(0))),
            Self::Pow => Value::float(number(0).powf(number(1))),
            Self::Log if arguments.len() == 1 => Value::float(number(0).ln()),
            Self::Log => Value::float(divide(number(1).ln(), number(0).ln())),
            Self::Log2 => Value::float(number(0).log2()),
            Self::Log10 => Value::float(number(0).log10()),
            Self::Sqrt => Value::float(number(0).sqrt()),
            Self::Abs => value(0).map(i32::saturating_abs, f32::abs),
            Self::Sign => value(0).map(i32::signum, |x| if x == 0.0 { 0.0 } else { x.signum() }),
            Self::Floor => value(0).map(|x| x, f32::floor),
            Self::Ceil => value(0).map(|x| x, f32::ceil),
            Self::Round => value(0).map(|x| x, |x| (x + 0.5).floor()),
            Self::Frac => value(0).map(|_| 0, |x| x - x.floor()),
            Self::Min => arguments[1..].iter().fold(value(0), |a, b| a.min(*b)),
            Self::Max => arguments[1..].iter().fold(value(0), |a, b| a.max(*b)),
            Self::Clamp => value(0).max(value(1)).min(value(2)),
            Self::Mix => Value::float(mix(number(0), number(1), number(2))),
            Self::Lerp => Value::float(mix(number(1), number(2), number(0))),
            Self::Edge => Value::Float(if number(1) < number(0) { 0.0 } else { 1.0 }),
            Self::FloorMod => value(0).combine(value(1), exact_floor_mod, floor_mod),
            Self::Random if arguments.is_empty() => Value::Float(state.random_float()),
            Self::Random => {
                let (low, high) = (number(0), number(1));
                let picked = mix(low, high, state.random_float());
                // Rounding can land on the excluded end.
                Value::float(if picked < high { picked } else { low })
            }
            Self::RandomInt if arguments.is_empty() => Value::Int(state.random_bits() as i32),
            Self::RandomInt => {
                let (low, high) = (value(0).integer(), value(1).integer());
                let span = (i64::from(high) - i64::from(low)).max(1);
                let offset = (i64::from(state.random_bits()) * span) >> 32;
                Value::Int((i64::from(low) + offset) as i32)
            }
            Self::If => arguments
                .as_chunks::<2>()
                .0
                .iter()
                .find(|pair| pair[0].truthy())
                .map_or(arguments[arguments.len() - 1], |pair| pair[1]),
            Self::IfBool => Value::Bool(Self::If.apply(arguments, state).truthy()),
            Self::Smooth(site) => {
                let fade_in = arguments.get(1).map_or(1.0, |fade| fade.number());
                let fade_out = arguments.get(2).map_or(fade_in, |fade| fade.number());
                state.smooth(site, value(0), fade_in, fade_out)
            }
            Self::Print => {
                let interval = value(1).integer().max(1) as u32;
                if state.frame.is_multiple_of(interval) {
                    // A closed stderr must not stop rendering.
                    let _ = writeln!(
                        io::stderr(),
                        "{ORIGIN}: print {}: {:?}",
                        number(0),
                        value(2)
                    );
                }
                value(2)
            }
            Self::Between => Value::Bool(
                value(0).order(value(1)).is_some_and(Ordering::is_ge)
                    && value(0).order(value(2)).is_some_and(Ordering::is_le),
            ),
            Self::Equals => Value::Bool((number(0) - number(1)).abs() <= number(2)),
            Self::In => Value::Bool(arguments[1..].iter().any(|other| value(0).same(*other))),
            Self::Vector(size) => Value::from_lanes(
                size,
                array::from_fn(|lane| arguments.get(lane).map_or(0.0, |value| value.number())),
            ),
        }
    }
}

/// Postfix code: operands are pushed, calls replace their arguments with the result.
#[derive(Clone, Copy, Debug)]
enum Op {
    Push(Value),
    /// An earlier definition.
    Load(u32),
    Input(u32),
    Matrix {
        matrix: u32,
        element: u8,
    },
    Element(u8),
    Call(Function, u32),
}

/// Supplies built-in uniforms and expression parameters. A name it does not know reads as zero.
pub trait Inputs {
    /// `biome` must come from [`biome_id`].
    fn get(&self, name: &str) -> Option<Value>;
    /// Column-major.
    fn matrix(&self, name: &str) -> Option<[f32; 16]>;
}

/// One `uniform.<ty>.<name>` or `variable.<ty>.<name>` line.
#[derive(Clone, Copy, Debug)]
pub struct Definition<'a> {
    pub uniform: bool,
    pub ty: &'a str,
    pub name: &'a str,
    pub expression: &'a str,
}

fn intern<T>(table: &mut Vec<(Box<str>, T)>, name: &str, initial: T) -> u32 {
    let index = table
        .iter()
        .position(|(known, _)| **known == *name)
        .unwrap_or_else(|| {
            table.push((name.into(), initial));
            table.len() - 1
        });
    index as u32
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[derive(Default)]
struct Compiler<'a> {
    names: FxHashMap<&'a str, usize>,
    constants: FxHashMap<&'a str, Value>,
    /// Zeros of the declared types, one per definition.
    values: Vec<Value>,
    code: Vec<Op>,
    inputs: Vec<(Box<str>, Value)>,
    matrices: Vec<(Box<str>, [f32; 16])>,
    smooth_calls: u32,
    stack_peak: usize,

    slot: usize,
    source: &'a str,
    at: usize,
    depth: usize,
    stack: usize,
}

impl<'a> Compiler<'a> {
    /// Appends the code of definition `slot`, or nothing on error.
    fn definition(&mut self, slot: usize, source: &'a str) -> Result<Range<usize>, String> {
        self.slot = slot;
        self.source = source;
        self.at = 0;
        self.depth = 0;
        self.stack = 0;
        let start = self.code.len();
        let result = self.whole();
        if result.is_err() {
            self.code.truncate(start);
        }
        result.map(|()| start..self.code.len())
    }

    fn whole(&mut self) -> Result<(), String> {
        let shape = self.expression()?;
        self.skip_whitespace();
        if self.at < self.source.len() {
            return Err(self.unexpected());
        }
        let (expected, _) = self.values[self.slot].lanes();
        match shape {
            Some(count) if count != expected => Err(format!(
                "the expression has {count} components, its type has {expected}"
            )),
            _ => Ok(()),
        }
    }

    fn rest(&self) -> &'a str {
        &self.source[self.at..]
    }

    fn skip_whitespace(&mut self) {
        self.at = self.source.len() - self.rest().trim_start().len();
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip_whitespace();
        let found = self.rest().starts_with(token);
        if found {
            self.at += token.len();
        }
        found
    }

    fn expect(&mut self, token: &str) -> Result<(), String> {
        if self.eat(token) {
            return Ok(());
        }
        Err(format!("expected `{token}`, {}", self.unexpected()))
    }

    fn unexpected(&self) -> String {
        match self.rest().chars().next() {
            Some(found) => format!("unexpected `{found}` at column {}", self.at + 1),
            None => "unexpected end of expression".to_owned(),
        }
    }

    /// Takes the longest run of word characters, possibly empty.
    fn word(&mut self) -> &'a str {
        let rest = self.rest();
        let end = rest.bytes().position(|byte| !is_word(byte));
        let word = &rest[..end.unwrap_or(rest.len())];
        self.at += word.len();
        word
    }

    fn nested(&mut self, parse: fn(&mut Self) -> Result<Shape, String>) -> Result<Shape, String> {
        if self.depth == MAX_DEPTH {
            return Err(format!("nested deeper than {MAX_DEPTH} levels"));
        }
        self.depth += 1;
        let shape = parse(self)?;
        self.depth -= 1;
        Ok(shape)
    }

    fn expression(&mut self) -> Result<Shape, String> {
        self.binary(0)
    }

    fn binary(&mut self, lowest: u8) -> Result<Shape, String> {
        let mut left = self.unary()?;
        loop {
            self.skip_whitespace();
            let rest = self.rest();
            let operator = OPERATORS
                .iter()
                .find(|(token, precedence, _)| *precedence >= lowest && rest.starts_with(token));
            let Some(&(token, precedence, function)) = operator else {
                return Ok(left);
            };
            self.at += token.len();
            let right = self.binary(precedence + 1)?;
            left = self.call(token, function, &[left, right])?;
        }
    }

    fn unary(&mut self) -> Result<Shape, String> {
        if self.eat("-") {
            self.push(Op::Push(Value::Int(0)));
            let operand = self.nested(Self::unary)?;
            return self.call("-", Function::Subtract, &[Some(1), operand]);
        }
        if self.eat("!") {
            let operand = self.nested(Self::unary)?;
            return self.call("!", Function::Not, &[operand]);
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Shape, String> {
        if self.eat("(") {
            let shape = self.nested(Self::expression)?;
            self.expect(")")?;
            return Ok(shape);
        }
        match self.rest().bytes().next() {
            Some(b'0'..=b'9' | b'.') => self.number(),
            Some(byte) if is_word(byte) => {
                let word = self.word();
                if self.rest().starts_with('.') {
                    self.access(word)
                } else if self.eat("(") {
                    self.function(word)
                } else {
                    self.name(word)
                }
            }
            _ => Err(self.unexpected()),
        }
    }

    fn number(&mut self) -> Result<Shape, String> {
        let start = self.at;
        let bytes = self.source.as_bytes();
        let digits = |mut at: usize| {
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            at
        };
        let mut end = digits(start);
        let whole = end;
        if bytes.get(end) == Some(&b'.') {
            end = digits(end + 1);
        }
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
            let exponent = digits(end + 1 + sign);
            if exponent > end + 1 + sign {
                end = exponent;
            }
        }
        let text = &self.source[start..end];
        let integer = if end == whole {
            text.parse().ok()
        } else {
            None
        };
        let value = match integer {
            Some(value) => Value::Int(value),
            None => Value::Float(
                text.parse()
                    .map_err(|_| format!("`{text}` is not a number"))?,
            ),
        };
        self.at = end;
        if matches!(bytes.get(end), Some(b'f' | b'F')) {
            self.at += 1;
        }
        self.push(Op::Push(value));
        Ok(Some(1))
    }

    fn function(&mut self, name: &str) -> Result<Shape, String> {
        let mut function =
            Function::named(name).ok_or_else(|| format!("unknown function `{name}`"))?;
        let start = self.code.len();
        let mut first_end = start;
        let mut arguments = Vec::new();
        if !self.eat(")") {
            loop {
                arguments.push(self.nested(Self::expression)?);
                if arguments.len() == 1 {
                    first_end = self.code.len();
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        if let Function::Smooth(site) = &mut function {
            *site = self.smooth_calls;
            self.smooth_calls += 1;
            // Smoothing a constant is pointless, so a leading one is the id. State belongs
            // to the call and not to the id because packs reuse ids for unrelated values.
            let has_id = first_end == start + 1 && matches!(self.code[start], Op::Push(_));
            if has_id && arguments.len() > 1 {
                self.code.remove(start);
                self.stack -= 1;
                arguments.remove(0);
            } else if arguments.len() == 4 {
                return Err("the id of `smooth` must be a constant".to_owned());
            }
        }
        if !function.accepts(arguments.len()) {
            return Err(format!(
                "`{name}` does not take {} arguments",
                arguments.len()
            ));
        }
        self.call(name, function, &arguments)
    }

    fn name(&mut self, name: &str) -> Result<Shape, String> {
        let constant = match name {
            "pi" => Some(Value::Float(std::f32::consts::PI)),
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        };
        if let Some(value) = constant {
            self.push(Op::Push(value));
            return Ok(Some(1));
        }
        if let Some(slot) = self.earlier(name)? {
            self.push(Op::Load(slot as u32));
            return Ok(Some(self.values[slot].lanes().0));
        }
        if let Some(&value) = self.constants.get(name) {
            self.push(Op::Push(value));
            return Ok(Some(1));
        }
        let number = if let Some(biome) = name.strip_prefix("BIOME_") {
            Some(biome_id(biome).unwrap_or(UNKNOWN_BIOME))
        } else if let Some(category) = name.strip_prefix("CAT_") {
            Some(
                index_of(&CATEGORIES, category)
                    .ok_or_else(|| format!("unknown category `{name}`"))?,
            )
        } else if let Some(kind) = name.strip_prefix("PPT_") {
            Some(
                index_of(&PRECIPITATIONS, kind)
                    .ok_or_else(|| format!("unknown precipitation `{name}`"))?,
            )
        } else {
            None
        };
        if let Some(number) = number {
            self.push(Op::Push(Value::Int(number)));
            return Ok(Some(1));
        }
        let input = intern(&mut self.inputs, name, Value::Float(0.0));
        self.push(Op::Input(input));
        Ok(None)
    }

    /// The definition called `name`, unless it is not defined in the pack.
    fn earlier(&self, name: &str) -> Result<Option<usize>, String> {
        match self.names.get(name) {
            Some(&slot) if slot == self.slot => Err(format!("`{name}` refers to itself")),
            Some(&slot) if slot > self.slot => {
                Err(format!("`{name}` is used before its definition"))
            }
            slot => Ok(slot.copied()),
        }
    }

    /// Parses `.x` or `.0.1` after `name`.
    fn access(&mut self, name: &str) -> Result<Shape, String> {
        self.at += 1;
        let first = self.word();
        if self.rest().starts_with('.') {
            self.at += 1;
            let second = self.word();
            let index = |word: &str| match word {
                "0" => Ok(0),
                "1" => Ok(1),
                "2" => Ok(2),
                "3" => Ok(3),
                _ => Err(format!("`{word}` is not a matrix index")),
            };
            // The specs name these row and column. Packs depend on the first one selecting
            // the column of the GLSL matrix, as in `matrix[first][second]`.
            let element = index(first)? * 4 + index(second)?;
            if self.earlier(name)?.is_some() {
                return Err(format!("`{name}` is not a matrix"));
            }
            let matrix = intern(&mut self.matrices, name, [0.0; 16]);
            self.push(Op::Matrix { matrix, element });
            return Ok(Some(1));
        }
        let element: u8 = match first {
            "x" | "r" | "s" | "0" => 0,
            "y" | "g" | "t" | "1" => 1,
            "z" | "b" | "p" | "2" => 2,
            "w" | "a" | "q" | "3" => 3,
            _ => return Err(format!("`{name}` has no element `{first}`")),
        };
        if let Some(count) = self.name(name)?
            && (count == 1 || usize::from(element) >= count)
        {
            return Err(format!("`{name}` has no element `{first}`"));
        }
        self.code.push(Op::Element(element));
        Ok(Some(1))
    }

    fn push(&mut self, op: Op) {
        self.code.push(op);
        self.stack += 1;
        self.stack_peak = self.stack_peak.max(self.stack);
    }

    /// Applies `function` to the operands on the stack, now if all are constant.
    fn call(
        &mut self,
        name: &str,
        function: Function,
        arguments: &[Shape],
    ) -> Result<Shape, String> {
        let shape = function
            .shape(arguments)
            .map_err(|message| format!("`{name}` {message}"))?;
        let base = self.code.len() - arguments.len();
        let constants: Option<Vec<Value>> = self.code[base..]
            .iter()
            .map(|op| match op {
                Op::Push(value) => Some(*value),
                _ => None,
            })
            .collect();
        self.stack -= arguments.len();
        match constants {
            Some(constants) if function.is_pure() => {
                self.code.truncate(base);
                self.push(Op::Push(function.apply(&constants, &mut State::default())));
            }
            _ => self.push(Op::Call(function, arguments.len() as u32)),
        }
        Ok(shape)
    }
}

/// The compiled custom uniforms and variables of a pack.
#[derive(Debug, Default)]
pub struct CustomUniforms {
    /// Uniforms only, by index into `values`.
    uniforms: FxHashMap<Box<str>, u32>,
    /// Always of the declared types.
    values: Vec<Value>,
    /// The code of each definition, empty for broken ones.
    ranges: Vec<Range<usize>>,
    code: Vec<Op>,
    inputs: Vec<(Box<str>, Value)>,
    matrices: Vec<(Box<str>, [f32; 16])>,
    stack: Vec<Value>,
    state: State,
}

impl CustomUniforms {
    /// Compiles definitions given in file order.
    ///
    /// Each problem is reported with the definition's name. A broken definition evaluates to
    /// zero, as a float if its type is unknown. Repeated names keep the first definition.
    ///
    /// `constants` are further names that stand for a number.
    pub fn compile<'a>(
        definitions: impl IntoIterator<Item = Definition<'a>>,
        constants: impl IntoIterator<Item = (&'a str, Value)>,
    ) -> (Self, Vec<PackError>) {
        let mut errors = Vec::new();
        let mut report = |name: &str, message: &str| {
            errors.push(PackError::new(ORIGIN, format!("{name}: {message}")));
        };
        let mut compiler = Compiler {
            constants: constants.into_iter().collect(),
            ..Compiler::default()
        };
        let mut accepted = Vec::new();
        for definition in definitions {
            match compiler.names.entry(definition.name) {
                Entry::Occupied(_) => report(definition.name, "defined more than once"),
                Entry::Vacant(entry) => {
                    entry.insert(accepted.len());
                    accepted.push(definition);
                }
            }
        }

        let mut uniforms = FxHashMap::default();
        let mut ranges = Vec::with_capacity(accepted.len());
        for (slot, definition) in accepted.iter().enumerate() {
            if definition.uniform {
                uniforms.insert(definition.name.into(), slot as u32);
            }
            let zero = Value::zero(definition.ty);
            compiler.values.push(zero.unwrap_or(Value::Float(0.0)));
            let compiled = if zero.is_some() {
                compiler.definition(slot, definition.expression)
            } else {
                Err(format!("unknown type `{}`", definition.ty))
            };
            ranges.push(compiled.unwrap_or_else(|message| {
                report(definition.name, &message);
                0..0
            }));
        }

        let compiled = Self {
            uniforms,
            values: compiler.values,
            ranges,
            code: compiler.code,
            inputs: compiler.inputs,
            matrices: compiler.matrices,
            stack: Vec::with_capacity(compiler.stack_peak),
            state: State {
                smooth: vec![None; compiler.smooth_calls as usize],
                ..State::default()
            },
        };
        (compiled, errors)
    }

    /// Evaluates every definition. Call once per frame: `smooth` advances by `frame_seconds`.
    pub fn update(&mut self, inputs: &dyn Inputs, frame_seconds: f32) {
        for (name, value) in &mut self.inputs {
            *value = inputs
                .get(name)
                .map_or(Value::Float(0.0), Value::without_nan);
        }
        for (name, matrix) in &mut self.matrices {
            *matrix = inputs.matrix(name).unwrap_or([0.0; 16]);
        }
        self.state.frame_seconds = frame_seconds.max(0.0);
        let stack = &mut self.stack;
        for (slot, range) in self.ranges.iter().enumerate() {
            for op in &self.code[range.clone()] {
                let result = match *op {
                    Op::Push(value) => value,
                    Op::Load(slot) => self.values[slot as usize],
                    Op::Input(input) => self.inputs[input as usize].1,
                    Op::Matrix { matrix, element } => {
                        Value::float(self.matrices[matrix as usize].1[usize::from(element)])
                    }
                    Op::Element(element) => {
                        let vector = stack.pop().expect("an element follows its vector");
                        vector.element(usize::from(element))
                    }
                    Op::Call(function, count) => {
                        let base = stack.len() - count as usize;
                        let result = function.apply(&stack[base..], &mut self.state);
                        stack.truncate(base);
                        result
                    }
                };
                stack.push(result);
            }
            if let Some(result) = stack.pop() {
                self.values[slot] = result.convert_like(self.values[slot]);
            }
        }
        self.state.frame = self.state.frame.wrapping_add(1);
    }

    /// The value of a uniform, of its declared type and never NaN. Zero before the first
    /// [`Self::update`]. `None` for variables and unknown names.
    pub fn get(&self, name: &str) -> Option<Value> {
        self.uniforms
            .get(name)
            .map(|slot| self.values[*slot as usize])
    }

    /// Uniform names in no particular order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.uniforms.keys().map(|name| &**name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Host {
        values: Vec<(&'static str, Value)>,
        matrix: [f32; 16],
    }

    impl Inputs for Host {
        fn get(&self, name: &str) -> Option<Value> {
            self.values
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| *value)
        }

        fn matrix(&self, name: &str) -> Option<[f32; 16]> {
            (name == "gbufferModelView").then_some(self.matrix)
        }
    }

    fn host(values: &[(&'static str, Value)]) -> Host {
        Host {
            values: values.to_vec(),
            ..Host::default()
        }
    }

    fn uniform<'a>(ty: &'a str, name: &'a str, expression: &'a str) -> Definition<'a> {
        Definition {
            uniform: true,
            ty,
            name,
            expression,
        }
    }

    fn variable<'a>(ty: &'a str, name: &'a str, expression: &'a str) -> Definition<'a> {
        Definition {
            uniform: false,
            ..uniform(ty, name, expression)
        }
    }

    fn compile(definitions: &[Definition<'_>]) -> CustomUniforms {
        let (uniforms, errors) = CustomUniforms::compile(definitions.iter().copied(), []);
        assert_eq!(errors, []);
        uniforms
    }

    fn evaluate(ty: &str, expression: &str, inputs: &Host) -> Value {
        let mut uniforms = compile(&[uniform(ty, "result", expression)]);
        uniforms.update(inputs, 0.0);
        uniforms.get("result").unwrap()
    }

    #[track_caller]
    fn assert_float(expression: &str, inputs: &Host, expected: f32) {
        let Value::Float(actual) = evaluate("float", expression, inputs) else {
            panic!("{expression} is not a float");
        };
        assert!(
            (actual - expected).abs() < 1e-5,
            "{expression} = {actual}, expected {expected}"
        );
    }

    #[track_caller]
    fn assert_bool(expression: &str, inputs: &Host, expected: bool) {
        assert_eq!(
            evaluate("bool", expression, inputs),
            Value::Bool(expected),
            "{expression}"
        );
    }

    fn error(definitions: &[Definition<'_>]) -> String {
        let (_, errors) = CustomUniforms::compile(definitions.iter().copied(), []);
        assert_eq!(errors.len(), 1, "{errors:?}");
        errors[0].to_string()
    }

    #[test]
    fn operators_follow_precedence_and_parentheses() {
        let inputs = host(&[("two", Value::Int(2)), ("t", Value::Bool(true))]);
        assert_float("1 + two * 3", &inputs, 7.0);
        assert_float("(1 + two) * 3", &inputs, 9.0);
        assert_float("10 - two - 3", &inputs, 5.0);
        assert_float("-two * -3 + 1", &inputs, 7.0);
        assert_float("7 % 4 * two", &inputs, 6.0);
        assert_float("1 / two", &inputs, 0.5);
        assert_float("1.5e1 + .5", &inputs, 15.5);
        assert_bool("t || t && false", &inputs, true);
        assert_bool("(t || t) && false", &inputs, false);
        assert_bool("1 + two > 2 == t", &inputs, true);
        assert_bool("!t || two != 2", &inputs, false);
    }

    #[test]
    fn if_returns_the_first_match() {
        let expression = "if(x < 1, 10, x < 2, 20, x < 3, 30, 40)";
        for (x, expected) in [(0.0, 10.0), (1.5, 20.0), (2.5, 30.0), (9.0, 40.0)] {
            assert_float(expression, &host(&[("x", Value::Float(x))]), expected);
        }
    }

    #[test]
    fn set_and_range_tests() {
        let swamp = Value::Int(biome_id("minecraft:swamp").unwrap());
        let inputs = host(&[("biome", swamp), ("x", Value::Float(2.0))]);
        assert_bool("in(biome, BIOME_PLAINS, BIOME_SWAMP)", &inputs, true);
        assert_bool("in(biome, BIOME_PLAINS, BIOME_SOME_MOD)", &inputs, false);
        assert_bool("between(x, 2, 3)", &inputs, true);
        assert_bool("between(x, 1, 1.9)", &inputs, false);
        assert_bool("equals(x, 2.05, 0.1)", &inputs, true);
        assert_bool("equals(x, 2.2, 0.1)", &inputs, false);
    }

    #[test]
    fn category_and_precipitation_numbers_match_the_documentation() {
        let inputs = Host::default();
        assert_float("CAT_NONE", &inputs, 0.0);
        assert_float("CAT_THE_END", &inputs, 8.0);
        assert_float("CAT_NETHER", &inputs, 16.0);
        assert_float("PPT_SNOW", &inputs, 2.0);
    }

    #[test]
    fn functions_whose_argument_order_or_rounding_is_easy_to_confuse() {
        let inputs = host(&[("n", Value::Float(-1.25)), ("i", Value::Int(-3))]);
        assert_float("lerp(0.25, 0, 8)", &inputs, 2.0);
        assert_float("mix(0, 8, 0.25)", &inputs, 2.0);
        assert_float("edge(1, 0.5)", &inputs, 0.0);
        assert_float("log(2, 8)", &inputs, 3.0);
        assert_float("atan2(1, 0)", &inputs, std::f32::consts::FRAC_PI_2);
        assert_float("frac(n)", &inputs, 0.75);
        assert_float("n % 1", &inputs, -0.25);
        assert_float("fmod(n, 1)", &inputs, 0.75);
        assert_float("fmod(i, 16)", &inputs, 13.0);
        assert_float("signum(0.0)", &inputs, 0.0);
        assert_float("max(n, i, 0.5)", &inputs, 0.5);
        assert_float("clamp(5, 3, 1)", &inputs, 1.0);
    }

    #[test]
    fn vectors_are_built_and_taken_apart() {
        let mut uniforms = compile(&[
            uniform("vec3", "color", "vec3(sky.r, 2, sky.2) * 2"),
            uniform("float", "blue", "color.b + color.1"),
            uniform("vec2", "limited", "min(vec2(1, 5), vec2(3, 4))"),
        ]);
        uniforms.update(&host(&[("sky", Value::Vec3([0.5, 0.0, 3.0]))]), 0.0);
        assert_eq!(uniforms.get("color"), Some(Value::Vec3([1.0, 4.0, 6.0])));
        assert_eq!(uniforms.get("blue"), Some(Value::Float(10.0)));
        assert_eq!(uniforms.get("limited"), Some(Value::Vec2([1.0, 4.0])));

        assert!(error(&[uniform("float", "wide", "vec2(1, 2)")]).contains("wide"));
        assert!(error(&[uniform("vec3", "sum", "vec2(1, 2) + vec3(1, 2, 3)")]).contains("sum"));
        let short = [
            variable("vec2", "v", "vec2(1, 2)"),
            uniform("float", "z", "v.z"),
        ];
        assert!(error(&short).contains("no element `z`"));
    }

    #[test]
    fn matrix_access_selects_the_glsl_column_first() {
        let inputs = Host {
            matrix: array::from_fn(|index| index as f32),
            ..Host::default()
        };
        assert_float("gbufferModelView.3.1", &inputs, 13.0);
        assert_float("gbufferModelView.0.2 * 2", &inputs, 4.0);
        assert!(error(&[uniform("float", "m", "gbufferModelView.4.0")]).contains("m: "));
    }

    #[test]
    fn variables_feed_later_uniforms_but_are_not_exposed() {
        let mut uniforms = compile(&[
            variable("int", "whole", "x * 2"),
            uniform("float", "result", "whole + 0.5"),
        ]);
        uniforms.update(&host(&[("x", Value::Float(1.9))]), 0.0);
        assert_eq!(uniforms.get("result"), Some(Value::Float(3.5)));
        assert_eq!(uniforms.get("whole"), None);
        assert_eq!(uniforms.names().collect::<Vec<_>>(), ["result"]);
    }

    #[test]
    fn broken_definitions_are_named_and_read_as_zero() {
        let definitions = [
            uniform("float", "early", "late + 1"),
            uniform("float", "late", "early + 2"),
        ];
        let message = error(&definitions);
        assert!(
            message.contains("early: ") && message.contains("`late`"),
            "{message}"
        );
        let (mut uniforms, _) = CustomUniforms::compile(definitions, []);
        uniforms.update(&Host::default(), 0.0);
        assert_eq!(uniforms.get("early"), Some(Value::Float(0.0)));
        assert_eq!(uniforms.get("late"), Some(Value::Float(2.0)));

        for expression in [
            "loop + 1",
            "nope(1)",
            "sin(1, 2)",
            "if(1, 2)",
            "1 +",
            "(1",
            "1 2",
            "é",
        ] {
            let message = error(&[uniform("float", "loop", expression)]);
            assert!(message.contains("loop: "), "{expression}: {message}");
        }
    }

    #[test]
    fn nesting_is_bounded_but_length_is_not() {
        let nested = |depth: usize| format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
        assert_float(&nested(MAX_DEPTH), &Host::default(), 1.0);
        assert!(error(&[uniform("float", "deep", &nested(100_000))]).contains("deep: "));
        assert!(error(&[uniform("float", "deep", &"-".repeat(100_000))]).contains("deep: "));

        let long = format!("x{}", " + x".repeat(9_999));
        assert_float(&long, &host(&[("x", Value::Int(1))]), 10_000.0);
    }

    fn smoothed(uniforms: &mut CustomUniforms, target: f32, seconds: f32) -> f32 {
        uniforms.update(&host(&[("x", Value::Float(target))]), seconds);
        let Some(Value::Float(value)) = uniforms.get("result") else {
            panic!("result is not a float");
        };
        value
    }

    #[test]
    fn smooth_starts_at_its_first_value_and_fades_each_way() {
        for expression in ["smooth(7, x, 1, 4)", "smooth(x, 1, 4)"] {
            let mut uniforms = compile(&[uniform("float", "result", expression)]);
            assert_eq!(smoothed(&mut uniforms, 2.0, 0.5), 2.0);
            let risen = smoothed(&mut uniforms, 3.0, 1.0);
            assert!((risen - (3.0 - (-1f32).exp())).abs() < 1e-5, "{risen}");
            for _ in 0..100 {
                smoothed(&mut uniforms, 3.0, 1.0);
            }
            assert!((smoothed(&mut uniforms, 3.0, 1.0) - 3.0).abs() < 1e-5);
            let fallen = smoothed(&mut uniforms, 2.0, 1.0);
            assert!((fallen - (2.0 + (-0.25f32).exp())).abs() < 1e-5, "{fallen}");
        }
    }

    #[test]
    fn smooth_calls_sharing_an_id_do_not_disturb_each_other() {
        let mut uniforms = compile(&[
            uniform("float", "other", "smooth(4, 1 - x, 0)"),
            uniform("float", "result", "smooth(4, x, 0)"),
        ]);
        assert_eq!(smoothed(&mut uniforms, 1.0, 0.1), 1.0);
        assert_eq!(uniforms.get("other"), Some(Value::Float(0.0)));
    }

    #[test]
    fn smooth_recovers_from_an_infinite_target() {
        let mut uniforms = compile(&[uniform("float", "result", "smooth(x, 1)")]);
        smoothed(&mut uniforms, f32::INFINITY, 0.1);
        assert_eq!(smoothed(&mut uniforms, 1.0, 0.1), 1.0);
    }

    #[test]
    fn undefined_arithmetic_yields_zero() {
        let inputs = host(&[
            ("zero", Value::Int(0)),
            ("nan", Value::Float(f32::NAN)),
            ("v", Value::Vec2([4.0, 6.0])),
        ]);
        assert_float("5 / zero", &inputs, 0.0);
        assert_float("5 % zero", &inputs, 0.0);
        assert_float("fmod(5.5, zero)", &inputs, 0.0);
        assert_float("1 + sqrt(zero - 1)", &inputs, 1.0);
        assert_float("nan", &inputs, 0.0);
        assert_bool("nan", &inputs, false);
        assert_eq!(
            evaluate("vec2", "v / vec2(2, zero)", &inputs),
            Value::Vec2([2.0, 0.0])
        );
    }

    #[test]
    fn random_stays_in_range_and_repeats_between_runs() {
        let run = || {
            let mut uniforms = compile(&[
                uniform("float", "unit", "random()"),
                uniform("int", "pick", "randomInt(-1, 2)"),
            ]);
            let values: Vec<_> = (0..200)
                .map(|_| {
                    uniforms.update(&Host::default(), 0.0);
                    (uniforms.get("unit").unwrap(), uniforms.get("pick").unwrap())
                })
                .collect();
            values
        };
        let values = run();
        assert!(
            values
                .iter()
                .all(|(unit, _)| matches!(unit, Value::Float(x) if (0.0..1.0).contains(x)))
        );
        for pick in -1..2 {
            assert!(values.iter().any(|(_, value)| *value == Value::Int(pick)));
        }
        assert!(
            values
                .iter()
                .all(|(_, value)| matches!(value, Value::Int(-1..2)))
        );
        assert_ne!(values[0], values[1]);
        assert_eq!(values, run());
    }
}
