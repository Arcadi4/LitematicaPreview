//! What the user can change in a pack: options found in its GLSL, the profiles
//! and settings screens that arrange them, and the macros every file sees.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::conditional::{Macros, split_comments};
use crate::properties;
use crate::source::{PackSource, World, included_path};
use crate::types::PackError;

/// `const` variables that are options even without a list of allowed values.
const CONSTANTS: [&str; 35] = [
    "shadowMapResolution",
    "shadowDistance",
    "shadowDistanceRenderMul",
    "shadowIntervalSize",
    "generateShadowMipmap",
    "generateShadowColorMipmap",
    "shadowHardwareFiltering",
    "shadowHardwareFiltering0",
    "shadowHardwareFiltering1",
    "shadowtex0Mipmap",
    "shadowtexMipmap",
    "shadowtex1Mipmap",
    "shadowcolor0Mipmap",
    "shadowColor0Mipmap",
    "shadowcolor1Mipmap",
    "shadowColor1Mipmap",
    "shadowtex0Nearest",
    "shadowtexNearest",
    "shadow0MinMagNearest",
    "shadowtex1Nearest",
    "shadow1MinMagNearest",
    "shadowcolor0Nearest",
    "shadowColor0Nearest",
    "shadowColor0MinMagNearest",
    "shadowcolor1Nearest",
    "shadowColor1Nearest",
    "shadowColor1MinMagNearest",
    "wetnessHalflife",
    "drynessHalflife",
    "eyeBrightnessHalflife",
    "centerDepthHalflife",
    "sunPathRotation",
    "ambientOcclusionLevel",
    "superSamplingLevel",
    "noiseTextureResolution",
];

const LANGUAGE_FILES: [(&str, [&str; 2]); 2] = [
    ("en_us", ["lang/en_us.lang", "lang/en_US.lang"]),
    ("zh_cn", ["lang/zh_cn.lang", "lang/zh_CN.lang"]),
];

const MAX_PROFILE_DEPTH: usize = 64;

macro_rules! render_stages {
    ($($name:ident = $value:literal),* $(,)?) => {
        /// Values of the `renderStage` uniform.
        pub mod render_stage {
            $(pub const $name: i32 = $value;)*
        }

        const RENDER_STAGE_MACROS: &[(&str, i32)] =
            &[$((concat!("MC_RENDER_STAGE_", stringify!($name)), $value)),*];
    };
}

render_stages! {
    NONE = 0,
    SKY = 1,
    SUNSET = 2,
    CUSTOM_SKY = 3,
    SUN = 4,
    MOON = 5,
    STARS = 6,
    VOID = 7,
    TERRAIN_SOLID = 8,
    TERRAIN_CUTOUT_MIPPED = 9,
    TERRAIN_CUTOUT = 10,
    ENTITIES = 11,
    BLOCK_ENTITIES = 12,
    DESTROY = 13,
    OUTLINE = 14,
    DEBUG = 15,
    HAND_SOLID = 16,
    TERRAIN_TRANSLUCENT = 17,
    TRIPWIRE = 18,
    PARTICLES = 19,
    CLOUDS = 20,
    RAIN_SNOW = 21,
    WORLD_BORDER = 22,
    HAND_TRANSLUCENT = 23,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Mac,
    Linux,
    Other,
}

/// The environment a pack is told it runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    /// Two digits per version part, such as `12104` or `260400`.
    pub minecraft: u32,
    pub os: Os,
    pub iris: bool,
    /// Iris feature flags, such as `COMPUTE_SHADERS`.
    pub features: Vec<String>,
}

pub fn standard_macros(host: &Host) -> Macros {
    let mut macros = Macros::new();
    let mut define = |name: &str, value: &str| {
        macros.insert(name.to_owned(), value.to_owned());
    };
    define("MC_VERSION", &host.minecraft.to_string());
    define("MC_GL_VERSION", "460");
    define("MC_GLSL_VERSION", "460");
    define(
        match host.os {
            Os::Windows => "MC_OS_WINDOWS",
            Os::Mac => "MC_OS_MAC",
            Os::Linux => "MC_OS_LINUX",
            Os::Other => "MC_OS_OTHER",
        },
        "",
    );
    define("MC_GL_VENDOR_OTHER", "");
    define("MC_GL_RENDERER_OTHER", "");
    define("MC_NORMAL_MAP", "");
    define("MC_SPECULAR_MAP", "");
    define("MC_RENDER_QUALITY", "1.0");
    define("MC_SHADOW_QUALITY", "1.0");
    define("MC_HAND_DEPTH", "0.125");
    for (name, value) in RENDER_STAGE_MACROS {
        define(name, &value.to_string());
    }
    if host.iris {
        define("IS_IRIS", "");
        define("IRIS_VERSION", "11204");
        define("IRIS_TAG_SUPPORT", "2");
        define("MAX_COLOR_BUFFERS", "16");
        for feature in &host.features {
            define(&format!("IRIS_FEATURE_{feature}"), "");
        }
    }
    macros
}

/// Option name to chosen value, only for options that differ from their
/// default. Booleans are `true` or `false`.
pub type Values = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum OptionKind {
    Bool {
        default: bool,
    },
    Value {
        default: String,
        /// In the pack's order. Holds the default and every value a profile sets.
        allowed: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct OptionEntry {
    pub name: String,
    pub kind: OptionKind,
    /// The tooltip from the source. A `option.<name>.comment` label replaces it.
    pub comment: String,
    in_rest: bool,
}

impl OptionEntry {
    pub fn default_value(&self) -> &str {
        match &self.kind {
            OptionKind::Bool { default } => bool_text(*default),
            OptionKind::Value { default, .. } => default,
        }
    }

    /// The value in effect: the chosen one, or the default when the choice is
    /// absent or no longer allowed.
    pub fn value<'a>(&'a self, values: &'a Values) -> &'a str {
        values
            .get(&self.name)
            .map(String::as_str)
            .filter(|value| self.allows(value))
            .unwrap_or_else(|| self.default_value())
    }

    fn allows(&self, value: &str) -> bool {
        match &self.kind {
            OptionKind::Bool { .. } => matches!(value, "true" | "false"),
            OptionKind::Value { allowed, .. } => allowed.iter().any(|entry| entry == value),
        }
    }
}

fn bool_text(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// Options switched together.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Profile {
    pub name: String,
    /// Every option the profile sets, inherited ones and defaults included.
    pub values: Values,
    /// Program names, optionally with a dimension: `world-1/composite2`.
    pub disabled_programs: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum ScreenItem {
    Option(String),
    /// A link to another key of [`Options::screens`].
    Screen(String),
    /// The profile selector.
    Profile,
    /// A blank cell. Also stands in for options and screens the pack lacks, so
    /// that the grid keeps its shape.
    Empty,
    /// Expands to [`Options::rest`].
    Rest,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Screen {
    /// `None` leaves the choice to the UI: two, or more for long screens.
    pub columns: Option<u32>,
    pub items: Vec<ScreenItem>,
}

#[derive(Clone, Debug, Default)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Options {
    entries: Vec<OptionEntry>,
    index: FxHashMap<String, usize>,
    profiles: Vec<Profile>,
    screens: BTreeMap<String, Screen>,
    sliders: Vec<String>,
    labels: FxHashMap<Cow<'static, str>, FxHashMap<String, String>>,
}

impl Options {
    /// Finds the options of every program. `properties` is `shaders.properties`
    /// before option macros apply; its conditional lines read as comments.
    ///
    /// Fails when a profile includes itself.
    pub fn discover(source: &PackSource, properties: &str) -> Result<Self, PackError> {
        let entries = Discovery::run(source).finish();
        let mut options = Self {
            index: entries
                .iter()
                .enumerate()
                .map(|(index, entry)| (entry.name.clone(), index))
                .collect(),
            entries,
            labels: LANGUAGE_FILES
                .into_iter()
                .filter_map(|(language, paths)| {
                    let text = paths.iter().find_map(|path| source.text(path))?;
                    Some((
                        language.into(),
                        properties::entries(&text).into_iter().collect(),
                    ))
                })
                .collect(),
            ..Self::default()
        };
        let properties = properties::entries(properties);
        options.load_profiles(&properties)?;
        options.load_screens(&properties);
        Ok(options)
    }

    /// In the order the pack's programs define them.
    pub fn entries(&self) -> &[OptionEntry] {
        &self.entries
    }

    pub fn entry(&self, name: &str) -> Option<&OptionEntry> {
        self.index.get(name).map(|&index| &self.entries[index])
    }

    /// In the pack's order.
    pub fn profiles(&self) -> &[Profile] {
        &self.profiles
    }

    /// Keyed by name. The main screen is `""` and always exists; it lists
    /// everything when the pack does not define it.
    pub fn screens(&self) -> &BTreeMap<String, Screen> {
        &self.screens
    }

    /// Options no screen places, without `const` variables that offer no choice.
    pub fn rest(&self) -> impl Iterator<Item = &OptionEntry> {
        self.entries.iter().filter(|entry| entry.in_rest)
    }

    /// Value options to show as sliders.
    pub fn sliders(&self) -> &[String] {
        &self.sliders
    }

    /// The English text for a language key: `option.<name>`,
    /// `value.<name>.<value>`, `prefix.<name>`, `suffix.<name>`,
    /// `screen.<name>`, `profile.<name>`, or any of their `.comment` tooltips.
    pub fn label(&self, key: &str) -> Option<&str> {
        self.labels.get("en_us")?.get(key).map(String::as_str)
    }

    /// Looks up a key by lowercase pack locale (e.g. `zh_cn`). Missing keys
    /// and unavailable languages fall back to the pack's English text.
    pub fn label_in(&self, language: &str, key: &str) -> Option<&str> {
        self.labels
            .get(language)
            .and_then(|labels| labels.get(key))
            .map(String::as_str)
            .or_else(|| self.label(key))
    }

    /// The profile whose options all have the values it sets. The one setting
    /// the most options wins, then the first defined.
    ///
    /// OptiFine documents this detection by value. So profiles that set the
    /// same values cannot be told apart, and one that sets none is never found.
    pub fn current_profile(&self, values: &Values) -> Option<&str> {
        self.matching_profile(values)
            .map(|profile| profile.name.as_str())
    }

    /// Programs [`Self::current_profile`] turns off, named as in
    /// [`Profile::disabled_programs`].
    pub fn disabled_programs(&self, values: &Values) -> impl Iterator<Item = &str> {
        self.matching_profile(values)
            .into_iter()
            .flat_map(|profile| profile.disabled_programs.iter().map(String::as_str))
    }

    fn matching_profile(&self, values: &Values) -> Option<&Profile> {
        // `max_by_key` keeps the last of equals; reversed, that is the first defined.
        self.profiles
            .iter()
            .rev()
            .filter(|profile| !profile.values.is_empty())
            .filter(|profile| {
                profile.values.iter().all(|(name, wanted)| {
                    self.entry(name)
                        .is_some_and(|entry| entry.value(values) == wanted)
                })
            })
            .max_by_key(|profile| profile.values.len())
    }

    /// Writes the chosen values into GLSL. Every other byte stays as it is.
    pub fn apply(&self, text: &str, values: &Values) -> String {
        let changed: FxHashMap<&str, &str> = values
            .keys()
            .filter_map(|name| {
                let entry = self.entry(name)?;
                let value = entry.value(values);
                (value != entry.default_value()).then_some((entry.name.as_str(), value))
            })
            .collect();
        if changed.is_empty() {
            return text.to_owned();
        }
        let mut output = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let Some((option, value)) = OptionLine::parse(line).and_then(|option| {
                let value = *changed.get(option.name)?;
                Some((option, value))
            }) else {
                output.push_str(line);
                continue;
            };
            let (head, tail) = line.split_at(option.start);
            output.push_str(head);
            match (option.syntax, value) {
                (Syntax::Switch { on: true }, "false") => {
                    output.push_str("//");
                    output.push_str(tail);
                }
                (Syntax::Switch { on: false }, "true") => output.push_str(&tail["//".len()..]),
                (Syntax::Switch { .. }, _) => output.push_str(tail),
                (Syntax::Define | Syntax::Const { .. }, value) => {
                    output.push_str(value);
                    output.push_str(&tail[option.value.len()..]);
                }
            }
        }
        output
    }

    /// The macros `.properties` files see: enabled booleans, defined as empty,
    /// and every value option.
    pub fn macros(&self, values: &Values) -> Macros {
        self.entries
            .iter()
            .filter_map(|entry| {
                let value = match (&entry.kind, entry.value(values)) {
                    (OptionKind::Bool { .. }, "true") => "",
                    (OptionKind::Bool { .. }, _) => return None,
                    (OptionKind::Value { .. }, value) => value,
                };
                Some((entry.name.clone(), value.to_owned()))
            })
            .collect()
    }

    fn load_profiles(&mut self, properties: &[(String, String)]) -> Result<(), PackError> {
        let mut resolver = ProfileResolver {
            definitions: properties
                .iter()
                .filter_map(|(key, value)| Some((key.strip_prefix("profile.")?, value.as_str())))
                .collect(),
            ..ProfileResolver::default()
        };
        let names = || {
            properties
                .iter()
                .filter_map(|(key, _)| key.strip_prefix("profile."))
        };
        for name in names() {
            resolver.resolve(name, self)?;
        }
        self.profiles = names()
            .filter_map(|name| resolver.resolved.remove(name))
            .collect();
        Ok(())
    }

    fn load_screens(&mut self, properties: &[(String, String)]) {
        let mut contents: BTreeMap<&str, &str> = BTreeMap::from([("", "*")]);
        let mut columns: FxHashMap<&str, u32> = FxHashMap::default();
        for (key, value) in properties {
            if key == "sliders" {
                self.sliders = value
                    .split_whitespace()
                    .filter(|name| {
                        self.entry(name)
                            .is_some_and(|entry| matches!(entry.kind, OptionKind::Value { .. }))
                    })
                    .map(str::to_owned)
                    .collect();
                continue;
            }
            let Some(suffix) = key.strip_prefix("screen") else {
                continue;
            };
            if let Some(screen) = suffix.strip_suffix(".columns") {
                let count = value.trim().parse::<u32>().ok();
                if let Some(count) = count.filter(|&count| count > 0) {
                    columns.insert(screen.strip_prefix('.').unwrap_or(screen), count);
                }
            } else if suffix.is_empty() {
                contents.insert("", value);
            } else if let Some(name) = suffix.strip_prefix('.') {
                contents.insert(name, value);
            }
        }
        self.screens = contents
            .iter()
            .map(|(&name, text)| {
                let items = text
                    .split_whitespace()
                    .map(|token| self.screen_item(token, &contents))
                    .collect();
                let columns = columns.get(name).copied();
                (name.to_owned(), Screen { columns, items })
            })
            .collect();
    }

    fn screen_item(&mut self, token: &str, screens: &BTreeMap<&str, &str>) -> ScreenItem {
        match token {
            "<profile>" => return ScreenItem::Profile,
            "<empty>" => return ScreenItem::Empty,
            "*" => return ScreenItem::Rest,
            _ => {}
        }
        if let Some(name) = token
            .strip_prefix('[')
            .and_then(|token| token.strip_suffix(']'))
        {
            return if !name.is_empty() && screens.contains_key(name) {
                ScreenItem::Screen(name.to_owned())
            } else {
                ScreenItem::Empty
            };
        }
        match self.index.get(token) {
            Some(&index) => {
                self.entries[index].in_rest = false;
                ScreenItem::Option(token.to_owned())
            }
            None => ScreenItem::Empty,
        }
    }
}

#[derive(Default)]
struct ProfileResolver<'a> {
    definitions: FxHashMap<&'a str, &'a str>,
    resolved: FxHashMap<&'a str, Profile>,
    open: Vec<&'a str>,
}

impl<'a> ProfileResolver<'a> {
    /// Names the pack does not define are skipped, as they are in screens.
    fn resolve(&mut self, name: &'a str, options: &mut Options) -> Result<(), PackError> {
        let Some(&definition) = self.definitions.get(name) else {
            return Ok(());
        };
        if self.resolved.contains_key(name) {
            return Ok(());
        }
        if self.open.contains(&name) {
            return Err(PackError::new(
                "shaders.properties",
                format!("profile `{name}` includes itself"),
            ));
        }
        if self.open.len() == MAX_PROFILE_DEPTH {
            return Err(PackError::new(
                "shaders.properties",
                format!("profile `{name}` is nested too deeply"),
            ));
        }
        self.open.push(name);
        let mut profile = Profile {
            name: name.to_owned(),
            values: Values::new(),
            disabled_programs: BTreeSet::new(),
        };
        for token in definition.split_whitespace() {
            if let Some(parent) = token.strip_prefix("profile.") {
                self.resolve(parent, options)?;
                if let Some(parent) = self.resolved.get(parent) {
                    profile.values.extend(parent.values.clone());
                    profile
                        .disabled_programs
                        .extend(parent.disabled_programs.iter().cloned());
                }
            } else if let Some(program) = token.strip_prefix("!program.") {
                profile.disabled_programs.insert(program.to_owned());
            } else {
                let setting = Setting::parse(token);
                if let Some(value) = setting.admit(options) {
                    profile
                        .values
                        .insert(setting.name.to_owned(), value.to_owned());
                }
            }
        }
        self.open.pop();
        self.resolved.insert(name, profile);
        Ok(())
    }
}

/// One `NAME`, `!NAME`, `NAME:value` or `NAME=value` of a profile.
struct Setting<'a> {
    name: &'a str,
    value: &'a str,
    /// Written without a value, which only booleans accept.
    switch: bool,
}

impl<'a> Setting<'a> {
    fn parse(token: &'a str) -> Self {
        if let Some((name, value)) = token.split_once([':', '=']) {
            return Self {
                name,
                value,
                switch: false,
            };
        }
        let (name, on) = match token.strip_prefix('!') {
            Some(name) => (name, false),
            None => (token, true),
        };
        Self {
            name,
            value: bool_text(on),
            switch: true,
        }
    }

    /// Makes the value selectable and returns it, or `None` when the option
    /// does not exist or cannot hold it.
    fn admit(&self, options: &mut Options) -> Option<&'a str> {
        let index = *options.index.get(self.name)?;
        let entry = &mut options.entries[index];
        if !entry.allows(self.value) {
            let OptionKind::Value { allowed, .. } = &mut entry.kind else {
                return None;
            };
            if self.switch || self.value.is_empty() || !split_literal(self.value).1.is_empty() {
                return None;
            }
            allowed.push(self.value.to_owned());
        }
        entry.in_rest = true;
        Some(self.value)
    }
}

#[derive(Default)]
struct Discovery {
    found: Vec<Found>,
    index: FxHashMap<String, usize>,
    /// Names some conditional checks for being defined.
    tested: FxHashSet<String>,
    include_guards: FxHashSet<String>,
}

struct Found {
    entry: OptionEntry,
    ambiguous: bool,
    /// Booleans made with `#define` only count when some conditional tests them.
    needs_test: bool,
}

impl Discovery {
    fn run(source: &PackSource) -> Self {
        let mut discovery = Self::default();
        let mut seen = FxHashSet::default();
        let mut queue = Vec::new();
        let mut enqueue = |queue: &mut Vec<String>, path: String| {
            if !seen.contains(&path) {
                seen.insert(path.clone());
                queue.push(path);
            }
        };
        for world in [World::Overworld, World::Nether, World::End] {
            for files in source.programs(world).into_values() {
                let stages = [files.vertex, files.geometry, files.fragment];
                let compute = files.compute.into_iter().map(|(_, path)| path);
                for path in stages.into_iter().flatten().chain(compute) {
                    enqueue(&mut queue, path);
                }
            }
        }
        let mut next = 0;
        while let Some(path) = queue.get(next).cloned() {
            next += 1;
            // Expanding the program reports a missing include.
            let Some(text) = source.text(&path) else {
                continue;
            };
            discovery.scan(&text);
            let mut in_comment = false;
            for line in text.lines() {
                let commented = in_comment;
                split_comments(line, &mut in_comment, |_| {});
                if !commented && let Some(target) = included_path(&path, line) {
                    enqueue(&mut queue, target);
                }
            }
        }
        discovery
    }

    fn scan(&mut self, text: &str) {
        let mut guard = None;
        for line in text.lines() {
            if let Some((word, rest)) = directive(line) {
                match word {
                    "ifdef" | "ifndef" => {
                        if let Some((name, _)) = split_identifier(rest) {
                            remember(&mut self.tested, name);
                        }
                    }
                    "if" | "elif" => {
                        let mut condition = rest;
                        while let Some((_, tail)) = condition.split_once("defined") {
                            condition = tail;
                            if let Some((name, tail)) = split_defined(tail) {
                                remember(&mut self.tested, name);
                                condition = tail;
                            }
                        }
                    }
                    "define" => {
                        if let Some(name) = guard
                            && OptionLine::parse(line).is_some_and(|option| {
                                option.name == name && option.syntax == Syntax::Switch { on: true }
                            })
                        {
                            remember(&mut self.include_guards, name);
                        }
                    }
                    _ => {}
                }
                guard = guarded_name(word, rest);
            } else {
                let code = line.trim_start();
                if !code.is_empty() && !code.starts_with("//") {
                    guard = None;
                }
            }
            if let Some(option) = OptionLine::parse(line) {
                self.add(&option);
            }
        }
    }

    fn add(&mut self, option: &OptionLine<'_>) {
        let listed = match option.syntax {
            Syntax::Switch { .. } | Syntax::Define => true,
            Syntax::Const { .. } => !allowed_list(option.comment).trim().is_empty(),
        };
        let needs_test = matches!(option.syntax, Syntax::Switch { .. });
        let Some(&index) = self.index.get(option.name) else {
            self.index.insert(option.name.to_owned(), self.found.len());
            self.found.push(Found {
                entry: OptionEntry {
                    name: option.name.to_owned(),
                    kind: option.kind(),
                    comment: option.tooltip().into_owned(),
                    in_rest: listed,
                },
                ambiguous: false,
                needs_test,
            });
            return;
        };
        let found = &mut self.found[index];
        let is_bool = matches!(found.entry.kind, OptionKind::Bool { .. });
        if is_bool != option.is_bool() || found.entry.default_value() != option.default_value() {
            found.ambiguous = true;
            return;
        }
        found.needs_test &= needs_test;
        if listed && !found.entry.in_rest {
            found.entry.kind = option.kind();
            found.entry.in_rest = true;
        }
        if found.entry.comment.is_empty() {
            found.entry.comment = option.tooltip().into_owned();
        }
    }

    fn finish(self) -> Vec<OptionEntry> {
        let Self {
            found,
            tested,
            include_guards,
            ..
        } = self;
        found
            .into_iter()
            .filter(|found| {
                let name = &found.entry.name;
                !found.ambiguous
                    && !include_guards.contains(name)
                    && (!found.needs_test || tested.contains(name))
            })
            .map(|found| found.entry)
            .collect()
    }
}

fn remember(names: &mut FxHashSet<String>, name: &str) {
    if !names.contains(name) {
        names.insert(name.to_owned());
    }
}

/// The name an include guard starting with this directive would define.
fn guarded_name<'a>(word: &str, rest: &'a str) -> Option<&'a str> {
    let (name, tail) = match word {
        "ifndef" => split_identifier(rest)?,
        "if" => split_defined(
            rest.strip_prefix('!')?
                .trim_start()
                .strip_prefix("defined")?,
        )?,
        _ => return None,
    };
    trailing_comment(tail).map(|_| name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Syntax {
    /// `#define NAME`, or `//#define NAME` when off.
    Switch { on: bool },
    /// `#define NAME value // [allowed values]`
    Define,
    /// `const type NAME = value;`
    Const { boolean: bool },
}

/// A line that declares an option, whatever file it is in.
struct OptionLine<'a> {
    name: &'a str,
    syntax: Syntax,
    /// Empty for a switch.
    value: &'a str,
    /// Byte offset of the value, or of the first character of a switch.
    start: usize,
    comment: &'a str,
}

impl<'a> OptionLine<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let line = line.trim_end();
        let code = line.trim_start();
        if let Some(declaration) = strip_word(code, "const") {
            return Self::parse_const(line, declaration);
        }
        let (on, define) = match code.strip_prefix("//") {
            Some(define) => (false, define.trim_start()),
            None => (true, code),
        };
        let define = strip_word(define.strip_prefix('#')?.trim_start(), "define")?;
        let (name, rest) = split_identifier(define)?;
        if let Some(comment) = trailing_comment(rest) {
            return Some(Self {
                name,
                syntax: Syntax::Switch { on },
                value: "",
                start: line.len() - code.len(),
                comment,
            });
        }
        if !on || !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let rest = rest.trim_start();
        let (value, tail) = split_literal(rest);
        let comment = trailing_comment(tail)?;
        if value.is_empty() || allowed_list(comment).trim().is_empty() {
            return None;
        }
        Some(Self {
            name,
            syntax: Syntax::Define,
            value,
            start: line.len() - rest.len(),
            comment,
        })
    }

    fn parse_const(line: &'a str, declaration: &'a str) -> Option<Self> {
        let (kind, rest) = split_identifier(declaration)?;
        let boolean = match kind {
            "bool" => true,
            "int" | "float" => false,
            _ => return None,
        };
        let (name, rest) = split_identifier(rest.trim_start())?;
        if !CONSTANTS.contains(&name) {
            return None;
        }
        let rest = rest.trim_start().strip_prefix('=')?.trim_start();
        let (value, tail) = split_literal(rest);
        let valid = if boolean {
            matches!(value, "true" | "false")
        } else {
            is_number(value)
        };
        if !valid {
            return None;
        }
        Some(Self {
            name,
            syntax: Syntax::Const { boolean },
            value,
            start: line.len() - rest.len(),
            comment: trailing_comment(tail.trim_start().strip_prefix(';')?)?,
        })
    }

    fn is_bool(&self) -> bool {
        matches!(
            self.syntax,
            Syntax::Switch { .. } | Syntax::Const { boolean: true }
        )
    }

    fn default_value(&self) -> &'a str {
        match self.syntax {
            Syntax::Switch { on } => bool_text(on),
            Syntax::Define | Syntax::Const { .. } => self.value,
        }
    }

    fn kind(&self) -> OptionKind {
        let default = self.default_value();
        if self.is_bool() {
            return OptionKind::Bool {
                default: default == "true",
            };
        }
        let mut allowed: Vec<String> = allowed_list(self.comment)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if !allowed.iter().any(|value| value == default) {
            allowed.insert(0, default.to_owned());
        }
        OptionKind::Value {
            default: default.to_owned(),
            allowed,
        }
    }

    /// The comment without its list of allowed values.
    fn tooltip(&self) -> Cow<'a, str> {
        let list = allowed_list(self.comment);
        if matches!(self.syntax, Syntax::Switch { .. }) || list.trim().is_empty() {
            return Cow::Borrowed(self.comment.trim());
        }
        let (before, rest) = self.comment.split_once('[').unwrap_or((self.comment, ""));
        let after = rest.split_once(']').map_or("", |(_, after)| after).trim();
        match before.trim() {
            "" => Cow::Borrowed(after),
            before if after.is_empty() => Cow::Borrowed(before),
            before => Cow::Owned(format!("{before} {after}")),
        }
    }
}

/// The text between the brackets of `[a b c]`, empty without a list.
fn allowed_list(comment: &str) -> &str {
    comment
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .map_or("", |(list, _)| list)
}

/// Splits `#word rest`.
fn directive(line: &str) -> Option<(&str, &str)> {
    let text = line.trim_start().strip_prefix('#')?.trim_start();
    let end = text
        .find(|character: char| !character.is_ascii_alphabetic())
        .unwrap_or(text.len());
    let (word, rest) = text.split_at(end);
    Some((word, rest.trim_start()))
}

/// Strips a leading keyword and the whitespace that must follow it.
fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(word)?;
    let trimmed = rest.trim_start();
    (trimmed.len() < rest.len()).then_some(trimmed)
}

fn split_identifier(text: &str) -> Option<(&str, &str)> {
    let end = text
        .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .unwrap_or(text.len());
    let (name, rest) = text.split_at(end);
    let first = name.chars().next()?;
    (!first.is_ascii_digit()).then_some((name, rest))
}

/// Splits what follows the `defined` operator into its operand and the rest.
fn split_defined(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    match text.strip_prefix('(') {
        Some(text) => {
            let (name, rest) = split_identifier(text.trim_start())?;
            Some((name, rest.trim_start().strip_prefix(')')?))
        }
        None => split_identifier(text),
    }
}

/// Splits off a number or name; the first part is empty when there is none.
fn split_literal(text: &str) -> (&str, &str) {
    let end = text
        .find(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '+' | '-'))
        })
        .unwrap_or(text.len());
    text.split_at(end)
}

fn is_number(text: &str) -> bool {
    let digits = text.strip_suffix(['f', 'F']).unwrap_or(text);
    digits.ends_with(|character: char| character.is_ascii_digit() || character == '.')
        && digits.parse::<f64>().is_ok()
}

/// The text of a `//` comment ending the line, empty when the line just ends.
/// `None` when anything else follows.
fn trailing_comment(text: &str) -> Option<&str> {
    let text = text.trim_start();
    if text.is_empty() {
        return Some(text);
    }
    text.strip_prefix("//")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discover(files: &[(&str, &str)], properties: &str) -> Result<Options, PackError> {
        let files = files
            .iter()
            .map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec()));
        Options::discover(&PackSource::from_files("test", files), properties)
    }

    fn options(fragment: &str, properties: &str) -> Options {
        discover(
            &[("final.vsh", "void main() {}\n"), ("final.fsh", fragment)],
            properties,
        )
        .unwrap()
    }

    fn values(pairs: &[(&str, &str)]) -> Values {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn names(options: &Options) -> Vec<&str> {
        options
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect()
    }

    #[test]
    fn booleans_need_a_conditional_that_tests_them() {
        let options = discover(
            &[
                ("final.vsh", "void main() {}\n"),
                ("final.fsh", "#include \"/lib/settings.glsl\"\n#ifdef BLOOM\n#endif\n"),
                (
                    "lib/settings.glsl",
                    "#define BLOOM // Glow around lights\n  // # define FOG\n#define UNTESTED\n\
                     #define FUNCTION(x) x\n#if FOO > 1 && !defined(FOG)\n#endif\n#ifdef FUNCTION\n#endif\n",
                ),
                ("lib/unused.glsl", "#define DEAD\n#ifdef DEAD\n#endif\n"),
            ],
            "",
        )
        .unwrap();
        assert_eq!(names(&options), ["BLOOM", "FOG"]);
        assert_eq!(
            options.entries()[0].kind,
            OptionKind::Bool { default: true }
        );
        assert_eq!(options.entries()[0].comment, "Glow around lights");
        assert_eq!(
            options.entries()[1].kind,
            OptionKind::Bool { default: false }
        );
    }

    #[test]
    fn include_guards_are_not_options() {
        let options = options(
            "#ifndef LIB_A\n// guard\n#define LIB_A\n#endif\n\
             #if !defined (LIB_B)\n#define LIB_B\n#endif\n\
             #ifndef STEPS\n#define STEPS 4 // [2 4 8]\n#endif\n",
            "",
        );
        assert_eq!(names(&options), ["STEPS"]);
    }

    #[test]
    fn value_lists_gain_a_missing_default() {
        let options = options(
            "#define STEPS 6 // Ray steps [4 8] per pixel\n#define PI 3.14 // no list\n\
             const float shadowDistance = 96.0; //[64.0 96.0]\nconst int sampleCount = 4; // [4 8]\n",
            "",
        );
        assert_eq!(names(&options), ["STEPS", "shadowDistance"]);
        let steps = &options.entries()[0];
        assert_eq!(steps.comment, "Ray steps per pixel");
        assert_eq!(
            steps.kind,
            OptionKind::Value {
                default: "6".into(),
                allowed: vec!["6".into(), "4".into(), "8".into()],
            }
        );
        assert_eq!(
            options.entries()[1].kind,
            OptionKind::Value {
                default: "96.0".into(),
                allowed: vec!["64.0".into(), "96.0".into()],
            }
        );
    }

    #[test]
    fn conflicting_defaults_exclude_an_option() {
        let options = discover(
            &[
                (
                    "final.vsh",
                    "#define STEPS 4 // [4 8]\n#define SAME 1 // [1 2]\n",
                ),
                (
                    "final.fsh",
                    "#define STEPS 8 // [4 8]\n#define SAME 1 // [1 2]\n\
                     #define GLOW\n//#define GLOW\n#ifdef GLOW\n#endif\n",
                ),
            ],
            "",
        )
        .unwrap();
        assert_eq!(names(&options), ["SAME"]);
    }

    #[test]
    fn apply_rewrites_only_option_lines() {
        let source = "#version 330\r\n  #define BLOOM // glow\n//#define FOG\n\
                      #define STEPS  4  // [4 8]\n#undef STEPS\n#define STEPS 1\n\
                      const float sunPathRotation = -25.0 ; // [-25.0 0.0]\n\
                      const bool shadowtex0Nearest = true;\n\
                      #ifdef BLOOM\n#ifdef FOG\nint BLOOM_STEPS = STEPS;\n#endif\n#endif";
        let original = options(source, "");
        let chosen = values(&[
            ("BLOOM", "false"),
            ("FOG", "true"),
            ("STEPS", "8"),
            ("sunPathRotation", "0.0"),
            ("shadowtex0Nearest", "false"),
        ]);
        let changed = original.apply(source, &chosen);
        assert_eq!(
            changed,
            "#version 330\r\n  //#define BLOOM // glow\n#define FOG\n\
             #define STEPS  8  // [4 8]\n#undef STEPS\n#define STEPS 1\n\
             const float sunPathRotation = 0.0 ; // [-25.0 0.0]\n\
             const bool shadowtex0Nearest = false;\n\
             #ifdef BLOOM\n#ifdef FOG\nint BLOOM_STEPS = STEPS;\n#endif\n#endif"
        );

        let back = values(&[
            ("BLOOM", "true"),
            ("FOG", "false"),
            ("STEPS", "4"),
            ("sunPathRotation", "-25.0"),
            ("shadowtex0Nearest", "true"),
        ]);
        assert_eq!(options(&changed, "").apply(&changed, &back), source);
    }

    #[test]
    fn values_the_pack_no_longer_allows_fall_back_to_the_default() {
        let source = "#define STEPS 4 // [4 8]\n#define BLOOM\n#ifdef BLOOM\n#endif\n";
        let options = options(source, "");
        let stale = values(&[("STEPS", "16"), ("BLOOM", "maybe"), ("GONE", "1")]);
        assert_eq!(options.apply(source, &stale), source);
        assert_eq!(
            options.macros(&stale),
            Macros::from([
                ("BLOOM".into(), String::new()),
                ("STEPS".into(), "4".into())
            ])
        );
    }

    #[test]
    fn macros_leave_out_disabled_booleans() {
        let options = options(
            "#define STEPS 4 // [4 8]\n#define BLOOM\n//#define FOG\n#if defined BLOOM || defined FOG\n#endif\n",
            "",
        );
        assert_eq!(
            options.macros(&values(&[("BLOOM", "false"), ("STEPS", "8")])),
            Macros::from([("STEPS".into(), "8".into())])
        );
    }

    const PROFILE_SOURCE: &str = "#define BLOOM\n//#define FOG\n#define STEPS 4 // [2 4 8]\n\
         const int shadowMapResolution = 1024;\n#ifdef BLOOM\n#endif\n#ifdef FOG\n#endif\n";

    #[test]
    fn profiles_inherit_and_are_detected() {
        let options = options(
            PROFILE_SOURCE,
            "profile.HIGH = profile.LOW BLOOM STEPS=8 shadowMapResolution:4096 MISSING=1 !program.world1/final\n\
             profile.LOW = !BLOOM FOG:false STEPS:2 \\\n    !program.composite1\n",
        );
        let [high, low] = options.profiles() else {
            panic!("two profiles expected");
        };
        assert_eq!((high.name.as_str(), low.name.as_str()), ("HIGH", "LOW"));
        assert_eq!(
            high.values,
            values(&[
                ("BLOOM", "true"),
                ("FOG", "false"),
                ("STEPS", "8"),
                ("shadowMapResolution", "4096"),
            ])
        );

        let chosen = values(&[("STEPS", "8"), ("shadowMapResolution", "4096")]);
        assert_eq!(options.current_profile(&chosen), Some("HIGH"));
        assert_eq!(
            options.disabled_programs(&chosen).collect::<Vec<_>>(),
            ["composite1", "world1/final"]
        );
        assert_eq!(
            options.current_profile(&values(&[("BLOOM", "false"), ("STEPS", "2")])),
            Some("LOW")
        );
        assert_eq!(options.current_profile(&Values::new()), None);
        assert_eq!(options.disabled_programs(&Values::new()).count(), 0);
        assert!(
            options
                .apply(PROFILE_SOURCE, &chosen)
                .contains("shadowMapResolution = 4096;")
        );
        let bare = self::options(PROFILE_SOURCE, "profile.BARE = !program.composite1\n");
        assert_eq!(bare.current_profile(&Values::new()), None);
        assert_eq!(bare.disabled_programs(&Values::new()).count(), 0);
    }

    #[test]
    fn the_most_specific_matching_profile_wins() {
        let options = options(
            PROFILE_SOURCE,
            "profile.BASE = BLOOM\nprofile.FULL = profile.BASE STEPS=4\nprofile.TWIN = BLOOM STEPS=4\n",
        );
        assert_eq!(options.current_profile(&Values::new()), Some("FULL"));
    }

    #[test]
    fn cyclic_profiles_are_an_error() {
        let files = [("final.vsh", ""), ("final.fsh", PROFILE_SOURCE)];
        let error = discover(
            &files,
            "profile.A = profile.B\nprofile.B = BLOOM profile.A\n",
        )
        .expect_err("the cycle must be reported");
        assert_eq!(error.origin, "shaders.properties");
    }

    #[test]
    fn screens_link_and_collect_the_rest() {
        let options = options(
            PROFILE_SOURCE,
            "screen = <profile> <empty> [LIGHT] [NOWHERE] TYPO *\nscreen.columns = 3\n\
             screen.LIGHT = STEPS\nscreen.LIGHT.columns = 1\nsliders = STEPS BLOOM TYPO\n",
        );
        assert_eq!(
            options.screens()[""],
            Screen {
                columns: Some(3),
                items: vec![
                    ScreenItem::Profile,
                    ScreenItem::Empty,
                    ScreenItem::Screen("LIGHT".into()),
                    ScreenItem::Empty,
                    ScreenItem::Empty,
                    ScreenItem::Rest,
                ],
            }
        );
        assert_eq!(
            options.screens()["LIGHT"],
            Screen {
                columns: Some(1),
                items: vec![ScreenItem::Option("STEPS".into())],
            }
        );
        let rest: Vec<_> = options.rest().map(|entry| entry.name.as_str()).collect();
        assert_eq!(rest, ["BLOOM", "FOG"]);
        assert_eq!(options.sliders(), ["STEPS"]);
    }

    #[test]
    fn a_pack_without_screens_lists_everything() {
        let options = options(PROFILE_SOURCE, "");
        assert_eq!(options.screens()[""].items, [ScreenItem::Rest]);
        assert_eq!(options.rest().count(), 3);
    }

    #[test]
    fn switching_languages_falls_back_to_english_per_key() {
        for path in ["lang/zh_cn.lang", "lang/zh_CN.lang"] {
            let options = discover(
                &[
                    (
                        "lang/en_us.lang",
                        "option.FOG=Fog\noption.FOG.comment=Distance fog",
                    ),
                    (path, "option.FOG=雾\nvalue.FOG.1=浓雾"),
                ],
                "",
            )
            .unwrap();
            assert_eq!(options.label_in("zh_cn", "option.FOG"), Some("雾"));
            assert_eq!(
                options.label_in("zh_cn", "option.FOG.comment"),
                Some("Distance fog")
            );
            assert_eq!(options.label_in("zh_cn", "value.FOG.1"), Some("浓雾"));
            assert_eq!(options.label_in("en_us", "option.FOG"), Some("Fog"));
            assert_eq!(options.label_in("en_us", "value.FOG.1"), None);
            assert_eq!(options.label_in("fr_fr", "option.FOG"), Some("Fog"));
        }
    }

    #[test]
    fn labels_follow_properties_syntax() {
        let options = discover(
            &[(
                "lang/en_US.lang",
                "# comment\noption.STEPS   = Ray steps: more\noption.STEPS.comment=One.\\nTwo\n\
                 value.STEPS.0.5=\\u00a7aHalf\nsuffix.STEPS = \\ px\nscreen.LIGHT=Light\\\n    ing\n\
                 profile.LOW=Low\n",
            )],
            "",
        )
        .unwrap();
        assert_eq!(options.label("option.STEPS"), Some("Ray steps: more"));
        assert_eq!(options.label("option.STEPS.comment"), Some("One.\nTwo"));
        assert_eq!(options.label("value.STEPS.0.5"), Some("§aHalf"));
        assert_eq!(options.label("suffix.STEPS"), Some(" px"));
        assert_eq!(options.label("screen.LIGHT"), Some("Lighting"));
        assert_eq!(options.label("profile.LOW"), Some("Low"));
        assert_eq!(options.label("option.OTHER"), None);
    }
}
