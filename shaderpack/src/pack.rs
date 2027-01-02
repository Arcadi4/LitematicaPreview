//! Turns the files of a pack into everything the renderer needs to run it.

use std::collections::{BTreeMap, BTreeSet};
use std::iter;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::conditional::{self, Macros};
use crate::directives::{self, Directives};
use crate::expr::{CustomUniforms, Definition, Value};
use crate::glsl;
use crate::ids::IdMap;
use crate::options::{Host, OptionKind, Options, Values, standard_macros};
use crate::properties::{
    BufferObject, CustomDefinition, CustomImage, Flags, Properties, Stage, TextureSource,
};
use crate::source::{PackSource, ProgramFiles, World};
use crate::textures::{self, TextureOrigin};
use crate::translate::{self, Backend, ComputeSource, DrawSource, ProgramKind};
use crate::types::{
    AlphaTest, Compare, ComputeModule, Dimension, DrawModules, Format, Layout, PackError,
    ProgramSettings, Sampling, ShadowSettings, Target, TargetSettings, TextureSlot, WorkGroups,
};

const SHADERS_PROPERTIES: &str = "shaders.properties";
/// Highest number after a full-screen program's name, as in `composite99`.
const MAX_SUFFIX: u8 = 99;
/// Colour buffers one program can write.
const MAX_OUTPUTS: usize = 8;
const COLOR_BUFFERS: u8 = 32;
const SHADOW_BUFFERS: u8 = 8;

pub struct Request<'a> {
    pub path: &'a Path,
    pub values: &'a Values,
    pub host: &'a Host,
    pub world: World,
    pub backend: Backend,
}

/// A loaded pack for one [`World`] and one set of option values.
#[derive(Debug)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Pack {
    pub name: String,
    /// The dimension whose programs these are.
    pub world: World,
    /// Every buffer that a program reads, writes or flips, or that the pack configures.
    pub targets: BTreeMap<Target, TargetSettings>,
    pub shadow: ShadowSettings,
    pub constants: PackConstants,
    pub flags: Flags,
    /// The program of each slot after fallback. Slots nothing can draw are
    /// absent, and so are all shadow slots when the pack needs no shadow pass.
    #[cfg_attr(target_arch = "wasm32", serde(with = "shared::scene"))]
    pub scene: BTreeMap<SceneSlot, Arc<DrawProgram>>,
    /// Compute shaders only.
    pub setup: Vec<FullProgram>,
    pub begin: Vec<FullProgram>,
    pub shadowcomp: Vec<FullProgram>,
    pub prepare: Vec<FullProgram>,
    pub deferred: Vec<FullProgram>,
    pub composite: Vec<FullProgram>,
    /// `final`. Without it the picture is `colortex0`.
    pub last: Option<FullProgram>,
    pub blocks: IdMap,
    pub items: IdMap,
    pub entities: IdMap,
    /// What replaces the usual meaning of a sampler; see [`Self::texture`].
    #[cfg_attr(target_arch = "wasm32", serde(with = "shared::textures"))]
    pub textures: Vec<BoundTexture>,
    /// The custom images some program uses, by image or by sampler name.
    pub images: Vec<CustomImage>,
    /// The `bufferObject`s some program uses. A program may bind an index that
    /// the pack never defined and that is therefore absent.
    pub buffers: BTreeMap<u8, StorageBuffer>,
    /// Programs that failed and settings that were ignored.
    pub errors: Vec<PackError>,
    custom: Vec<CustomDefinition>,
    /// The options custom uniforms may use.
    numbers: Vec<(String, Value)>,
}

impl Pack {
    /// The pack's custom uniforms, before their first update.
    pub fn custom_uniforms(&self) -> CustomUniforms {
        compile_uniforms(&self.custom, &self.numbers).0
    }

    /// What `program` samples through `slot` in place of the buffer or game
    /// texture of that name. Always set for a `noisetex`.
    pub fn texture(&self, program: &str, slot: &TextureSlot) -> Option<&Arc<TextureOrigin>> {
        let stage = Stage::of_program(program)?;
        self.textures
            .iter()
            .find(|bound| bound.serves(stage, slot))
            .map(|bound| &bound.texture)
    }
}

/// Pack-wide constants outside [`ShadowSettings`], with the meaning that
/// [`PackDirectives`](directives::PackDirectives) gives them.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct PackConstants {
    pub shadow_distance_render_mul: f32,
    pub entity_shadow_distance_mul: f32,
    pub voxel_distance: Option<f32>,
    pub ambient_occlusion_level: f32,
    pub noise_texture_resolution: u32,
    pub center_depth_halflife: f32,
    pub eye_brightness_halflife: f32,
    pub wetness_halflife: f32,
    pub dryness_halflife: f32,
}

/// Geometry that packs can give a program of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum SceneSlot {
    SkyBasic,
    SkyTextured,
    TerrainSolid,
    TerrainCutout,
    /// All translucent terrain.
    Water,
    Block,
    BlockTranslucent,
    Entities,
    EntitiesTranslucent,
    ShadowSolid,
    ShadowCutout,
    ShadowWater,
    ShadowEntities,
    ShadowBlock,
}

impl SceneSlot {
    pub const ALL: [Self; 14] = [
        Self::SkyBasic,
        Self::SkyTextured,
        Self::TerrainSolid,
        Self::TerrainCutout,
        Self::Water,
        Self::Block,
        Self::BlockTranslucent,
        Self::Entities,
        Self::EntitiesTranslucent,
        Self::ShadowSolid,
        Self::ShadowCutout,
        Self::ShadowWater,
        Self::ShadowEntities,
        Self::ShadowBlock,
    ];

    pub fn is_shadow(self) -> bool {
        matches!(
            self,
            Self::ShadowSolid
                | Self::ShadowCutout
                | Self::ShadowWater
                | Self::ShadowEntities
                | Self::ShadowBlock
        )
    }

    /// The programs that can draw this slot, best first.
    fn chain(self) -> impl Iterator<Item = &'static str> {
        let program = match self {
            Self::SkyBasic => "gbuffers_skybasic",
            Self::SkyTextured => "gbuffers_skytextured",
            Self::TerrainSolid => "gbuffers_terrain_solid",
            Self::TerrainCutout => "gbuffers_terrain_cutout",
            Self::Water => "gbuffers_water",
            Self::Block => "gbuffers_block",
            Self::BlockTranslucent => "gbuffers_block_translucent",
            Self::Entities => "gbuffers_entities",
            Self::EntitiesTranslucent => "gbuffers_entities_translucent",
            Self::ShadowSolid => "shadow_solid",
            Self::ShadowCutout => "shadow_cutout",
            Self::ShadowWater => "shadow_water",
            Self::ShadowEntities => "shadow_entities",
            Self::ShadowBlock => "shadow_block",
        };
        iter::successors(Some(program), |program| fallback(program))
    }

    /// The test in effect unless `alphaTest.<program>` sets another.
    fn alpha_test(self) -> Option<AlphaTest> {
        let is_tested = match self {
            Self::SkyBasic
            | Self::SkyTextured
            | Self::TerrainSolid
            | Self::Water
            | Self::ShadowSolid
            | Self::ShadowWater => false,
            Self::TerrainCutout
            | Self::Block
            | Self::BlockTranslucent
            | Self::Entities
            | Self::EntitiesTranslucent
            | Self::ShadowCutout
            | Self::ShadowEntities
            | Self::ShadowBlock => true,
        };
        is_tested.then_some(AlphaTest {
            compare: Compare::Greater,
            reference: 0.1,
        })
    }
}

/// "When not defined use" from OptiFine's shaders.txt, plus Iris's own programs.
fn fallback(program: &str) -> Option<&'static str> {
    Some(match program {
        "gbuffers_textured" | "gbuffers_skybasic" => "gbuffers_basic",
        "gbuffers_textured_lit" | "gbuffers_skytextured" => "gbuffers_textured",
        "gbuffers_terrain" | "gbuffers_entities" => "gbuffers_textured_lit",
        "gbuffers_terrain_solid"
        | "gbuffers_terrain_cutout"
        | "gbuffers_water"
        | "gbuffers_block" => "gbuffers_terrain",
        "gbuffers_block_translucent" => "gbuffers_block",
        "gbuffers_entities_translucent" => "gbuffers_entities",
        "shadow_solid" | "shadow_cutout" | "shadow_water" | "shadow_entities" | "shadow_block" => {
            "shadow"
        }
        _ => return None,
    })
}

/// A program that draws geometry. Its `alpha_test` setting is always set, to
/// the test its modules contain.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct DrawProgram {
    pub name: String,
    pub modules: DrawModules,
    pub settings: ProgramSettings,
}

/// A program that covers the view.
///
/// Its compute shaders run first, in order. When a stage fails to compile the
/// others stay. With neither stage it is one of OptiFine's virtual programs,
/// `deferred_pre` or `composite_pre`, and only its flips apply.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct FullProgram {
    pub name: String,
    pub compute: Vec<ComputeModule>,
    pub draw: Option<DrawModules>,
    pub settings: ProgramSettings,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct BoundTexture {
    /// The programs it applies to.
    pub stage: Stage,
    /// As those programs spell it.
    pub sampler: String,
    /// Of the sampler. A [`Dimension::Slices`] sampler gets a `D3` texture.
    pub dimension: Dimension,
    /// Shared between samplers that read the same file.
    pub texture: Arc<TextureOrigin>,
}

impl BoundTexture {
    fn serves(&self, stage: Stage, slot: &TextureSlot) -> bool {
        self.stage == stage && self.sampler == slot.name && self.dimension == slot.dimension
    }
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct StorageBuffer {
    pub object: BufferObject,
    /// The first bytes of the buffer. The rest starts as zero.
    #[cfg_attr(target_arch = "wasm32", serde(with = "serde_bytes"))]
    pub contents: Vec<u8>,
}

// The renderer identifies shared GPU resources by Arc identity, which serde's
// Arc implementation alone does not preserve across the worker boundary.
#[cfg(target_arch = "wasm32")]
mod shared {
    use std::collections::hash_map::Entry;

    use rustc_hash::FxHashMap;
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{Arc, BTreeMap, BoundTexture, DrawProgram, SceneSlot};

    #[derive(Serialize, Deserialize)]
    enum Shared<T> {
        First(T),
        Again(usize),
    }

    fn encode<'a, K: Serialize, T: Serialize + 'a, S: Serializer>(
        entries: impl ExactSizeIterator<Item = (K, &'a Arc<T>)>,
        out: S,
    ) -> Result<S::Ok, S::Error> {
        let mut indices = FxHashMap::default();
        out.collect_seq(entries.map(|(key, value)| {
            let next = indices.len();
            let shared = match indices.entry(Arc::as_ptr(value)) {
                Entry::Vacant(entry) => {
                    entry.insert(next);
                    Shared::First(value.as_ref())
                }
                Entry::Occupied(entry) => Shared::Again(*entry.get()),
            };
            (key, shared)
        }))
    }

    fn decode<'de, D, K, T, B, C>(input: D, bind: impl Fn(K, Arc<T>) -> B) -> Result<C, D::Error>
    where
        D: Deserializer<'de>,
        K: Deserialize<'de>,
        T: Deserialize<'de>,
        C: FromIterator<B>,
    {
        let entries = Vec::<(K, Shared<Arc<T>>)>::deserialize(input)?;
        let mut values = Vec::new();
        entries
            .into_iter()
            .map(|(key, shared)| {
                let value = match shared {
                    Shared::First(value) => {
                        values.push(Arc::clone(&value));
                        value
                    }
                    Shared::Again(index) => values
                        .get(index)
                        .cloned()
                        .ok_or_else(|| D::Error::custom("invalid shared resource index"))?,
                };
                Ok(bind(key, value))
            })
            .collect()
    }

    pub(super) mod scene {
        use super::*;

        type Scene = BTreeMap<SceneSlot, Arc<DrawProgram>>;

        pub fn serialize<S: Serializer>(scene: &Scene, out: S) -> Result<S::Ok, S::Error> {
            encode(scene.iter(), out)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Scene, D::Error> {
            decode(input, |slot, program| (slot, program))
        }
    }

    pub(super) mod textures {
        use super::*;

        pub fn serialize<S: Serializer>(
            textures: &[BoundTexture],
            out: S,
        ) -> Result<S::Ok, S::Error> {
            let entries = textures.iter().map(|bound| {
                let key = (&bound.stage, &bound.sampler, bound.dimension);
                (key, &bound.texture)
            });
            encode(entries, out)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            input: D,
        ) -> Result<Vec<BoundTexture>, D::Error> {
            decode(input, |(stage, sampler, dimension), texture| BoundTexture {
                stage,
                sampler,
                dimension,
                texture,
            })
        }
    }
}

/// Reads what the user can configure, without compiling anything.
pub fn inspect(path: &Path, host: &Host) -> Result<Options, PackError> {
    inspect_source(&PackSource::open(path)?, host)
}

/// [`inspect`] for files that are already in memory.
pub fn inspect_source(source: &PackSource, host: &Host) -> Result<Options, PackError> {
    discover(source, &standard_macros(host))
}

/// Compiles everything the app can draw with a pack.
///
/// Programs that fail are listed in [`Pack::errors`]. The whole pack fails only
/// when
/// - its files or `shaders.properties` cannot be read,
/// - it requires an Iris feature that the host does not list,
/// - none of its programs can draw terrain, or
/// - `cancelled` returns true, which every worker asks before each program.
pub fn load(
    request: &Request<'_>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Pack, PackError> {
    load_source(&PackSource::open(request.path)?, request, cancelled)
}

/// [`load`] for files that are already in memory. Ignores `request.path`.
pub fn load_source(
    source: &PackSource,
    request: &Request<'_>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Pack, PackError> {
    let standard = standard_macros(request.host);
    let options = discover(source, &standard)?;
    let pack = compile(
        source,
        request,
        cancelled,
        &standard,
        &options,
        &disabled_programs(&options, request),
        #[cfg(any(target_arch = "wasm32", test))]
        None,
    )?;
    Ok(pack.expect("without a device limit there is no retry"))
}

#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct DevicePack {
    pub pack: Pack,
    pub options: Options,
    /// Switches temporarily turned off to fit the device.
    pub disabled: Vec<String>,
}

/// Compiles for the device without overriding explicit choices or changing
/// which programs the requested profile excludes.
#[cfg(any(target_arch = "wasm32", test))]
pub fn load_for_device(
    source: &PackSource,
    request: &Request<'_>,
    max_workgroup_bytes: u32,
) -> Result<DevicePack, PackError> {
    let standard = standard_macros(request.host);
    let options = discover(source, &standard)?;
    let excluded = disabled_programs(&options, request);
    let mut limit = WorkgroupLimit {
        bytes: max_workgroup_bytes,
        disabled: BTreeSet::new(),
        oversized: Vec::new(),
    };
    let load = |request: &Request<'_>, limit: &mut WorkgroupLimit| {
        compile(
            source,
            request,
            &|| false,
            &standard,
            &options,
            &excluded,
            Some(limit),
        )
    };
    let pack = if let Some(pack) = load(request, &mut limit)? {
        pack
    } else {
        let mut values = request.values.clone();
        for name in &limit.disabled {
            values.insert(name.clone(), "false".to_owned());
        }
        let retry = Request {
            values: &values,
            ..*request
        };
        load(&retry, &mut limit)?.expect("only the first attempt can request a retry")
    };
    Ok(DevicePack {
        pack,
        options,
        disabled: limit.disabled.into_iter().collect(),
    })
}

#[cfg(any(target_arch = "wasm32", test))]
struct WorkgroupLimit {
    bytes: u32,
    disabled: BTreeSet<String>,
    oversized: Vec<(String, u32)>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl WorkgroupLimit {
    fn error(&self, program: &str, bytes: u32, advice: &str) -> PackError {
        PackError::new(
            program,
            format!(
                "needs {bytes} bytes of workgroup storage, but the device allows {} bytes. {advice}",
                self.bytes
            ),
        )
    }

    /// Returns true if changing the options requires a new set of programs.
    fn check(
        &mut self,
        context: &Context<'_>,
        outcomes: &[(Job, Outcome)],
    ) -> Result<bool, PackError> {
        let retry = !self.oversized.is_empty();
        for (program, bytes) in &self.oversized {
            if context.enabled(program) {
                return Err(self.error(
                    program,
                    *bytes,
                    "The pack still enables this program with its option off. Try another pack.",
                ));
            }
        }
        for (_, outcome) in outcomes {
            let Ok(Module::Compute(module)) = outcome else {
                continue;
            };
            let bytes = module.workgroup_bytes;
            if bytes <= self.bytes {
                continue;
            }
            let program = &module.name;
            let gate = context
                .properties
                .enabling_option(program, context.request.world)
                .and_then(|name| context.options.entry(name));
            let Some(option) = gate.filter(|entry| matches!(entry.kind, OptionKind::Bool { .. }))
            else {
                return Err(self.error(program, bytes, "Try another pack."));
            };
            if retry || context.request.values.contains_key(&option.name) {
                let advice = format!("{} is enabled. Try another pack.", option.name);
                return Err(self.error(program, bytes, &advice));
            }
            self.disabled.insert(option.name.clone());
            self.oversized.push((program.clone(), bytes));
        }
        Ok(!retry && !self.disabled.is_empty())
    }
}

/// `None` requests a retry with the oversized programs disabled.
fn compile(
    source: &PackSource,
    request: &Request<'_>,
    cancelled: &(dyn Fn() -> bool + Sync),
    standard: &Macros,
    options: &Options,
    disabled: &BTreeSet<&str>,
    #[cfg(any(target_arch = "wasm32", test))] limit: Option<&mut WorkgroupLimit>,
) -> Result<Option<Pack>, PackError> {
    let mut macros = standard.clone();
    macros.extend(options.macros(request.values));
    let text = properties_text(source, SHADERS_PROPERTIES, &macros)?;
    let (properties, mut errors) = Properties::parse_with(&text, &macros);
    require_features(source, &properties, request.host)?;
    let programs = source.programs(request.world);
    let context = Context {
        source,
        request,
        options,
        properties: &properties,
        standard,
        disabled,
    };
    let mut planner = Planner {
        context: &context,
        programs: &programs,
        units: Vec::new(),
        scene: BTreeMap::new(),
        errors: Vec::new(),
    };
    // Directives of later programs win, so this is the order programs run in.
    let setup = planner.family("setup");
    let begin = planner.family("begin");
    if properties.flags.shadow_enabled != Some(false) {
        planner.scene(true);
    }
    let shadowcomp = planner.family("shadowcomp");
    let prepare = planner.family("prepare");
    planner.scene(false);
    let deferred = planner.family("deferred");
    let composite = planner.family("composite");
    let last = planner.pass("final");
    let Planner {
        units,
        scene: scene_units,
        errors: unsupported,
        ..
    } = planner;

    // Even compute programs need the image formats declared in draw shaders.
    let units = run(units.len(), cancelled, |index| context.read(&units[index]))
        .ok_or_else(|| context.stopped())?;
    let found: Vec<&Directives> = units
        .iter()
        .filter_map(|unit| unit.code.as_ref().ok())
        .flat_map(Code::stages)
        .map(|shader| &shader.directives)
        .collect();
    let mut merged = directives::merge(&found);

    let buffer_images = buffer_images();
    let mut image_formats: BTreeMap<String, Format> = buffer_images
        .iter()
        .map(|(name, &target)| (name.clone(), target_format(&merged.targets, target)))
        .collect();
    let custom_images = properties.images.iter();
    image_formats.extend(custom_images.map(|image| (image.name.clone(), image.format)));
    let mut scene_macros = standard.clone();
    if properties.flags.separate_ao {
        scene_macros.insert("LP_SEPARATE_AO".to_owned(), String::new());
    }
    let textures = Mutex::new(TextureLoader {
        source,
        properties: &properties,
        noise_resolution: merged.noise_texture_resolution,
        noise: None,
        decoded: Vec::new(),
        errors: Vec::new(),
    });
    let clamps = |program: &str, sampler: &str| {
        let mut textures = textures.lock().unwrap_or_else(PoisonError::into_inner);
        textures.clamps(program, sampler)
    };
    let compiler = Compiler {
        context: &context,
        units: &units,
        scene: &scene_units,
        scene_macros,
        hardware_shadows: merged.shadow.hardware_filtering,
        image_formats,
        targets: &merged.targets,
        clamps: &clamps,
        shadow: &merged.shadow,
    };
    let Some(outcomes) = compiler.run(
        cancelled,
        #[cfg(any(target_arch = "wasm32", test))]
        limit,
    )?
    else {
        return Ok(None);
    };

    let numbers = numbers(options, request.values);
    errors.extend(compile_uniforms(&properties.custom, &numbers).1);

    let mut ids = |path: &str| {
        let (map, problems) = match properties_text(source, path, &macros) {
            Ok(text) => IdMap::parse(path, &text),
            Err(error) => (IdMap::default(), vec![error]),
        };
        errors.extend(problems);
        map
    };
    let blocks = ids("block.properties");
    let items = ids("item.properties");
    let entities = ids("entity.properties");

    errors.extend(unsupported);
    let scene = compiler.scene(&outcomes, &mut errors);
    if !scene.contains_key(&SceneSlot::TerrainSolid)
        && !scene.contains_key(&SceneSlot::TerrainCutout)
    {
        let failure = [SceneSlot::TerrainSolid, SceneSlot::TerrainCutout]
            .into_iter()
            .flat_map(|slot| compiler.jobs(slot))
            .find_map(|job| outcome(&outcomes, job)?.as_ref().err());
        return Err(failure.cloned().unwrap_or_else(|| {
            PackError::new(source.name(), "has no program that can draw terrain")
        }));
    }

    // Report failures in pass order even when compute programs ran first.
    let mut modules: Vec<Option<Outcome>> = units.iter().map(|_| None).collect();
    for (job, outcome) in outcomes {
        if !is_scene(units[job.unit].name) {
            modules[job.unit] = Some(outcome);
        }
    }
    let mut assemble = |pass: Pass| pass.assemble(&context, &units, &mut modules, &mut errors);
    let mut assemble_all = |passes: Vec<Pass>| -> Vec<FullProgram> {
        passes.into_iter().filter_map(&mut assemble).collect()
    };
    let setup = assemble_all(setup);
    let begin = assemble_all(begin);
    let shadowcomp = assemble_all(shadowcomp);
    let prepare = assemble_all(prepare);
    let deferred = assemble_all(deferred);
    let composite = assemble_all(composite);
    let last = last.and_then(assemble);

    let mut uses = Uses::default();
    for program in scene.values() {
        uses.add(&program.name, &program.settings, &program.modules.layout);
    }
    let passes = [&setup, &begin, &shadowcomp, &prepare, &deferred, &composite];
    for program in passes.into_iter().flatten().chain(&last) {
        uses.settings.push((&program.name, &program.settings));
        for module in &program.compute {
            uses.layouts.push((&module.name, &module.layout));
            if let WorkGroups::Indirect { buffer, .. } = module.groups {
                uses.indirect.insert(buffer);
            }
        }
        if let Some(modules) = &program.draw {
            uses.layouts.push((&program.name, &modules.layout));
        }
    }

    if uses.textures().any(|(_, slot)| slot.name == "gdepth") {
        // Merged first, so any format that the pack sets still wins.
        let precise = directives::scan("gdepth", "const int gdepthFormat = RGBA32F;")?;
        let found: Vec<&Directives> = iter::once(&precise).chain(found).collect();
        merged.targets = directives::merge(&found).targets;
    }
    let mut targets = merged.targets;
    for target in uses.targets(&buffer_images) {
        targets.entry(target).or_default();
    }
    if last.is_none() {
        targets.entry(Target::Color(0)).or_default();
    }
    for (&target, &size) in &properties.sizes {
        targets.entry(target).or_default().size = Some(size);
    }

    let mut textures = textures
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    let bound = textures.bind(uses.textures());
    errors.extend(textures.errors);
    let images = uses.images(&properties.images);
    let buffers = uses.buffers(source, &properties.buffers, &mut errors);

    Ok(Some(Pack {
        name: source.name().to_owned(),
        world: request.world,
        targets,
        shadow: merged.shadow,
        constants: PackConstants {
            shadow_distance_render_mul: merged.shadow_distance_render_mul,
            entity_shadow_distance_mul: merged.entity_shadow_distance_mul,
            voxel_distance: merged.voxel_distance,
            ambient_occlusion_level: merged.ambient_occlusion_level,
            noise_texture_resolution: merged.noise_texture_resolution,
            center_depth_halflife: merged.center_depth_halflife,
            eye_brightness_halflife: merged.eye_brightness_halflife,
            wetness_halflife: merged.wetness_halflife,
            dryness_halflife: merged.dryness_halflife,
        },
        scene,
        setup,
        begin,
        shadowcomp,
        prepare,
        deferred,
        composite,
        last,
        blocks,
        items,
        entities,
        textures: bound,
        images,
        buffers,
        errors,
        flags: properties.flags,
        custom: properties.custom,
        numbers,
    }))
}

/// A `.properties` file without inactive branches, empty when the pack lacks it.
fn properties_text(source: &PackSource, path: &str, macros: &Macros) -> Result<String, PackError> {
    match source.text(path) {
        Some(text) => conditional::filter(path, &text, macros),
        None => Ok(String::new()),
    }
}

fn discover(source: &PackSource, standard: &Macros) -> Result<Options, PackError> {
    Options::discover(
        source,
        &properties_text(source, SHADERS_PROPERTIES, standard)?,
    )
}

fn require_features(
    source: &PackSource,
    properties: &Properties,
    host: &Host,
) -> Result<(), PackError> {
    let missing: Vec<&str> = properties
        .required_features
        .iter()
        .filter(|feature| !host.features.contains(feature))
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(PackError::new(
        source.name(),
        format!(
            "needs Iris features that are not supported here: {}",
            missing.join(", ")
        ),
    ))
}

/// The options whose value is a number.
fn numbers(options: &Options, values: &Values) -> Vec<(String, Value)> {
    let number = |text: &str| {
        if let Ok(value) = text.parse() {
            return Some(Value::Int(value));
        }
        let value: f32 = text.trim_end_matches(['f', 'F']).parse().ok()?;
        value.is_finite().then_some(Value::Float(value))
    };
    options
        .entries()
        .iter()
        .filter(|entry| matches!(entry.kind, OptionKind::Value { .. }))
        .filter_map(|entry| Some((entry.name.clone(), number(entry.value(values))?)))
        .collect()
}

fn compile_uniforms(
    definitions: &[CustomDefinition],
    numbers: &[(String, Value)],
) -> (CustomUniforms, Vec<PackError>) {
    let definitions = definitions.iter().map(|definition| Definition {
        uniform: definition.uniform,
        ty: &definition.ty,
        name: &definition.name,
        expression: &definition.expression,
    });
    let numbers = numbers.iter().map(|(name, value)| (name.as_str(), *value));
    CustomUniforms::compile(definitions, numbers)
}

/// The programs that the current profile turns off in the requested world.
fn disabled_programs<'a>(options: &'a Options, request: &Request<'a>) -> BTreeSet<&'a str> {
    let world = match request.world {
        World::Overworld => "world0",
        World::Nether => "world-1",
        World::End => "world1",
    };
    options
        .disabled_programs(request.values)
        .filter_map(|program| match program.split_once('/') {
            Some((folder, program)) => (folder == world).then_some(program),
            None => Some(program),
        })
        .collect()
}

fn is_scene(program: &str) -> bool {
    Stage::of_program(program) == Some(Stage::Gbuffers)
}

/// `gcolor` names texture unit zero: the draw texture in geometry, a colour buffer in post-processing.
pub fn sampler_name<'a>(program: &str, name: &'a str) -> &'a str {
    if name == "gcolor" && is_scene(program) {
        "gtexture"
    } else {
        name
    }
}

fn reads_shadow(layout: &Layout) -> bool {
    let is_sampled = layout.textures.iter().any(|slot| {
        matches!(slot.name.as_str(), "shadow" | "watershadow")
            || slot.name.starts_with("shadowtex")
            || matches!(Target::from_name(&slot.name), Some(Target::Shadow(_)))
    });
    is_sampled
        || layout
            .images
            .iter()
            .any(|slot| slot.name.starts_with("shadowcolorimg"))
}

/// Every colour buffer by the name of its storage image.
fn buffer_images() -> BTreeMap<String, Target> {
    let colors = (0..COLOR_BUFFERS).map(|index| (format!("colorimg{index}"), Target::Color(index)));
    let shadows =
        (0..SHADOW_BUFFERS).map(|index| (format!("shadowcolorimg{index}"), Target::Shadow(index)));
    colors.chain(shadows).collect()
}

fn target_format(targets: &BTreeMap<Target, TargetSettings>, target: Target) -> Format {
    targets.get(&target).copied().unwrap_or_default().format
}

/// The buffers a program's outputs name. `None` for `final`, which draws to the screen.
fn output_kind(program: &str) -> Option<fn(u8) -> Target> {
    if program == "final" {
        None
    } else if program.starts_with("shadow") {
        Some(Target::Shadow)
    } else {
        Some(Target::Color)
    }
}

/// Buffer index by output location; `final` has the screen in place of buffer 0.
fn outputs(name: &str, fragment: &Shader, macros: &Macros) -> Result<Vec<u8>, PackError> {
    let Some(kind) = output_kind(name) else {
        return Ok(vec![0]);
    };
    let mut outputs = match &fragment.directives.outputs {
        Some(outputs) => outputs.clone(),
        None => {
            let declared = translate::declared_outputs(name, &fragment.text, macros)?;
            declared
                .last()
                .map_or_else(Vec::new, |&last| (0..=last).collect())
        }
    };
    outputs.truncate(MAX_OUTPUTS);
    let limit = match kind(0) {
        Target::Color(_) => COLOR_BUFFERS,
        Target::Shadow(_) => SHADOW_BUFFERS,
    };
    for (location, &buffer) in outputs.iter().enumerate() {
        if buffer >= limit {
            return Err(PackError::new(
                name,
                format!("writes buffer {buffer}, but there are only {limit}"),
            ));
        }
        if outputs[..location].contains(&buffer) {
            return Err(PackError::new(
                name,
                format!("writes buffer {buffer} twice"),
            ));
        }
    }
    Ok(outputs)
}

/// Returns results in input order, or `None` if cancelled. WASM runs on the calling worker.
fn run<T: Send>(
    count: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    work: impl Fn(usize) -> T + Sync,
) -> Option<Vec<T>> {
    use std::{num::NonZero, panic, thread};

    // Shader compilers recurse over nested code, so workers get as much stack as a main thread.
    const STACK_BYTES: usize = 8 << 20;

    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        while !cancelled() {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= count {
                break;
            }
            done.push((index, work(index)));
        }
        done
    };
    let mut done: Vec<(usize, T)> = if cfg!(target_arch = "wasm32") {
        worker()
    } else {
        let threads = thread::available_parallelism()
            .map_or(1, NonZero::get)
            .min(count);
        thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    thread::Builder::new()
                        .stack_size(STACK_BYTES)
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
        })
    };
    if done.len() < count {
        return None;
    }
    done.sort_unstable_by_key(|(index, _)| *index);
    Some(done.into_iter().map(|(_, result)| result).collect())
}

/// The files of one program: paths at first, then [`Shader`]s.
enum Code<T> {
    Draw { vertex: T, fragment: T },
    Compute(T),
}

impl<T> Code<T> {
    fn stages(&self) -> impl Iterator<Item = &T> {
        let (first, second) = match self {
            Self::Draw { vertex, fragment } => (vertex, Some(fragment)),
            Self::Compute(shader) => (shader, None),
        };
        iter::once(first).chain(second)
    }
}

/// GLSL with its includes and the chosen options, without inactive branches.
struct Shader {
    text: String,
    directives: Directives,
}

/// A program to translate, or why it cannot be.
struct Unit<'a, T> {
    name: &'a str,
    code: Result<Code<T>, PackError>,
}

/// What stays the same for every program.
struct Context<'a> {
    source: &'a PackSource,
    request: &'a Request<'a>,
    options: &'a Options,
    properties: &'a Properties,
    /// What GLSL starts with besides `__VERSION__`: options are lines of its own text.
    standard: &'a Macros,
    disabled: &'a BTreeSet<&'a str>,
}

impl Context<'_> {
    fn stopped(&self) -> PackError {
        PackError::new(self.source.name(), "loading was cancelled")
    }

    /// Disabled programs count as undefined.
    fn enabled(&self, program: &str) -> bool {
        let is_on = |option: &str| {
            self.options
                .entry(option)
                .is_some_and(|entry| entry.value(self.request.values) == "true")
        };
        !self.disabled.contains(program)
            && self.properties.enabled(program, self.request.world, &is_on)
    }

    fn settings(&self, program: &str) -> ProgramSettings {
        self.properties.settings(program, self.request.world)
    }

    fn read<'u>(&self, unit: &Unit<'u, &str>) -> Unit<'u, Shader> {
        let code = match &unit.code {
            Ok(Code::Draw { vertex, fragment }) => self.shader(vertex).and_then(|vertex| {
                let fragment = self.shader(fragment)?;
                Ok(Code::Draw { vertex, fragment })
            }),
            Ok(Code::Compute(path)) => self.shader(path).map(Code::Compute),
            Err(error) => Err(error.clone()),
        };
        Unit {
            name: unit.name,
            code,
        }
    }

    fn shader(&self, path: &str) -> Result<Shader, PackError> {
        let text = self.source.expand(path)?;
        let text = self.options.apply(&text, self.request.values);
        let mut macros = self.standard.clone();
        macros.insert("__VERSION__".to_owned(), glsl::version(&text).to_owned());
        let text = conditional::filter(path, &text, &macros)?;
        let directives = directives::scan(path, &text)?;
        Ok(Shader { text, directives })
    }
}

/// A full-screen program and the indices of its units, compute shaders first.
struct Pass {
    name: String,
    units: Vec<usize>,
}

impl Pass {
    /// Takes the modules of this pass. `None` when all of them failed.
    fn assemble(
        self,
        context: &Context<'_>,
        units: &[Unit<'_, Shader>],
        modules: &mut [Option<Outcome>],
        errors: &mut Vec<PackError>,
    ) -> Option<FullProgram> {
        let is_virtual = self.units.is_empty();
        let mut settings = context.settings(&self.name);
        let mut compute = Vec::new();
        let mut draw = None;
        let mut mipmaps = Vec::new();
        for index in self.units {
            match modules[index].take() {
                Some(Ok(Module::Compute(module))) => {
                    if let Ok(Code::Compute(shader)) = &units[index].code {
                        mipmaps.extend_from_slice(&shader.directives.mipmaps);
                    }
                    compute.push(module);
                }
                Some(Ok(Module::Screen(program))) => {
                    draw = Some(program.modules);
                    settings = program.settings;
                }
                Some(Err(error)) => errors.push(error),
                Some(Ok(Module::Scene(_))) | None => {}
            }
        }
        for target in mipmaps {
            if !settings.mipmaps.contains(&target) {
                settings.mipmaps.push(target);
            }
        }
        (is_virtual || draw.is_some() || !compute.is_empty()).then_some(FullProgram {
            name: self.name,
            compute,
            draw,
            settings,
        })
    }
}

/// Picks the programs the app can run and lists them as units.
struct Planner<'a> {
    context: &'a Context<'a>,
    programs: &'a BTreeMap<String, ProgramFiles>,
    units: Vec<Unit<'a, &'a str>>,
    /// Units that draw geometry, by program.
    scene: BTreeMap<&'static str, usize>,
    errors: Vec<PackError>,
}

impl<'a> Planner<'a> {
    fn add(&mut self, name: &'a str, code: Result<Code<&'a str>, PackError>) -> usize {
        self.units.push(Unit { name, code });
        self.units.len() - 1
    }

    /// `family`, then `family1` and up, as far as the pack defines them.
    fn family(&mut self, family: &str) -> Vec<Pass> {
        let mut passes = Vec::new();
        let before = format!("{family}_pre");
        if !self.context.settings(&before).flips.is_empty() {
            passes.push(Pass {
                name: before,
                units: Vec::new(),
            });
        }
        passes.extend(self.pass(family));
        for suffix in 1..=MAX_SUFFIX {
            passes.extend(self.pass(&format!("{family}{suffix}")));
        }
        passes
    }

    fn pass(&mut self, name: &str) -> Option<Pass> {
        let (name, files) = self.programs.get_key_value(name)?;
        let mut units = Vec::new();
        for (name, path) in &files.compute {
            if self.context.enabled(name) {
                units.push(self.add(name, Ok(Code::Compute(path.as_str()))));
            }
        }
        if Stage::of_program(name) != Some(Stage::Setup)
            && self.context.enabled(name)
            && let Some(code) = draw_code(name, files)
        {
            units.push(self.add(name, code));
        }
        (!units.is_empty()).then(|| Pass {
            name: name.clone(),
            units,
        })
    }

    /// Adds every program that some shadow slot, or some other slot, can use.
    fn scene(&mut self, shadow: bool) {
        let slots = SceneSlot::ALL.into_iter();
        let programs = slots
            .filter(|slot| slot.is_shadow() == shadow)
            .flat_map(SceneSlot::chain);
        for program in programs {
            if self.scene.contains_key(program) || !self.context.enabled(program) {
                continue;
            }
            let Some(files) = self.programs.get(program) else {
                continue;
            };
            let Some(code) = draw_code(program, files) else {
                continue;
            };
            let unit = self.add(program, code);
            self.scene.insert(program, unit);
            for (name, _) in &files.compute {
                if self.context.enabled(name) {
                    self.errors.push(PackError::new(
                        name,
                        "compute shaders of scene programs are not supported",
                    ));
                }
            }
        }
    }
}

/// `None` when the program has no vertex and no fragment shader.
fn draw_code<'a>(name: &str, files: &'a ProgramFiles) -> Option<Result<Code<&'a str>, PackError>> {
    let problem = match (&files.vertex, &files.fragment) {
        (None, None) => return None,
        _ if files.geometry.is_some() => "geometry shaders are not supported",
        _ if files.tessellation => "tessellation shaders are not supported",
        (Some(vertex), Some(fragment)) => {
            return Some(Ok(Code::Draw {
                vertex: vertex.as_str(),
                fragment: fragment.as_str(),
            }));
        }
        (None, Some(_)) => "has no vertex shader",
        (Some(_), None) => "has no fragment shader",
    };
    Some(Err(PackError::new(name, problem)))
}

/// One translation. Slots whose alpha tests differ need their own.
#[derive(Clone, Copy, PartialEq)]
struct Job {
    unit: usize,
    /// `None` for full-screen programs.
    alpha_test: Option<AlphaTest>,
}

enum Module {
    Scene(Arc<DrawProgram>),
    Screen(DrawProgram),
    Compute(ComputeModule),
}

impl Module {
    fn layout(&self) -> &Layout {
        match self {
            Self::Scene(program) => &program.modules.layout,
            Self::Screen(program) => &program.modules.layout,
            Self::Compute(module) => &module.layout,
        }
    }
}

type Outcome = Result<Module, PackError>;

fn outcome(outcomes: &[(Job, Outcome)], job: Job) -> Option<&Outcome> {
    outcomes
        .iter()
        .find(|(done, _)| *done == job)
        .map(|(_, outcome)| outcome)
}

struct Compiler<'a> {
    context: &'a Context<'a>,
    units: &'a [Unit<'a, Shader>],
    scene: &'a BTreeMap<&'static str, usize>,
    scene_macros: Macros,
    hardware_shadows: [bool; 2],
    image_formats: BTreeMap<String, Format>,
    targets: &'a BTreeMap<Target, TargetSettings>,
    /// Whether the volume a program samples under a name clamps to its edges.
    clamps: &'a (dyn Fn(&str, &str) -> bool + Sync),
    shadow: &'a ShadowSettings,
}

impl Compiler<'_> {
    /// Translates all full-screen programs, and scene programs until every slot
    /// has one that works or none left to try. `None` requests a device retry.
    fn run(
        &self,
        cancelled: &(dyn Fn() -> bool + Sync),
        #[cfg(any(target_arch = "wasm32", test))] limit: Option<&mut WorkgroupLimit>,
    ) -> Result<Option<Vec<(Job, Outcome)>>, PackError> {
        let batch = |jobs: &mut Vec<Job>, outcomes: &mut Vec<_>| -> Result<(), PackError> {
            let results = run(jobs.len(), cancelled, |index| self.translate(jobs[index]))
                .ok_or_else(|| self.context.stopped())?;
            outcomes.extend(jobs.drain(..).zip(results));
            Ok(())
        };
        let mut outcomes: Vec<(Job, Outcome)> = Vec::new();
        let mut jobs: Vec<Job> = (0..self.units.len())
            .filter(|&unit| !is_scene(self.units[unit].name))
            .map(|unit| Job {
                unit,
                alpha_test: None,
            })
            .collect();
        // Only a device limit can change the options. Otherwise keep one parallel batch.
        #[cfg(any(target_arch = "wasm32", test))]
        if let Some(limit) = limit {
            let mut compute = jobs
                .extract_if(.., |job| {
                    matches!(self.units[job.unit].code, Ok(Code::Compute(_)))
                })
                .collect();
            batch(&mut compute, &mut outcomes)?;
            if limit.check(self.context, &outcomes)? {
                return Ok(None);
            }
        }
        loop {
            for slot in SceneSlot::ALL {
                if let Some(job) = self.next_job(slot, &outcomes)
                    && !jobs.contains(&job)
                {
                    jobs.push(job);
                }
            }
            if jobs.is_empty() {
                return Ok(Some(outcomes));
            }
            batch(&mut jobs, &mut outcomes)?;
        }
    }

    /// The first working program of every slot. Reports those that failed before
    /// it, except in shadow slots of a pack that needs no shadow pass.
    fn scene(
        &self,
        outcomes: &[(Job, Outcome)],
        errors: &mut Vec<PackError>,
    ) -> BTreeMap<SceneSlot, Arc<DrawProgram>> {
        let flags = &self.context.properties.flags;
        let has_shadows = flags.shadow_enabled.unwrap_or_else(|| {
            outcomes.iter().any(|(job, outcome)| {
                let name = self.units[job.unit].name;
                let is_caster = is_scene(name) && name.starts_with("shadow");
                !is_caster
                    && outcome
                        .as_ref()
                        .is_ok_and(|module| reads_shadow(module.layout()))
            })
        });
        let mut scene = BTreeMap::new();
        for slot in SceneSlot::ALL {
            if slot.is_shadow() && !has_shadows {
                continue;
            }
            for job in self.jobs(slot) {
                match outcome(outcomes, job) {
                    Some(Ok(Module::Scene(program))) => {
                        scene.insert(slot, Arc::clone(program));
                        break;
                    }
                    Some(Err(error)) if !errors.contains(error) => errors.push(error.clone()),
                    _ => {}
                }
            }
        }
        scene
    }

    /// What can draw `slot`, best first.
    fn jobs(&self, slot: SceneSlot) -> impl Iterator<Item = Job> {
        slot.chain().filter_map(move |program| {
            let &unit = self.scene.get(program)?;
            let chosen = self.context.settings(program).alpha_test;
            Some(Job {
                unit,
                alpha_test: chosen.unwrap_or_else(|| slot.alpha_test()),
            })
        })
    }

    /// The first job of `slot` that did not fail, unless it is done.
    fn next_job(&self, slot: SceneSlot, outcomes: &[(Job, Outcome)]) -> Option<Job> {
        self.jobs(slot)
            .map(|job| (job, outcome(outcomes, job)))
            .find(|(_, outcome)| !matches!(outcome, Some(Err(_))))
            .filter(|(_, outcome)| outcome.is_none())
            .map(|(job, _)| job)
    }

    fn translate(&self, job: Job) -> Outcome {
        let Unit { name, code } = &self.units[job.unit];
        let Request { world, backend, .. } = *self.context.request;
        let clamps = |sampler: &str| (self.clamps)(name, sampler);
        match code.as_ref().map_err(PackError::clone)? {
            Code::Compute(shader) => {
                let source = ComputeSource {
                    name,
                    source: &shader.text,
                    groups: self
                        .context
                        .properties
                        .indirect(name, world)
                        .or(shader.directives.work_groups)
                        .unwrap_or(WorkGroups::Relative([1.0; 2])),
                    macros: self.context.standard,
                    images: &self.image_formats,
                    clamps: &clamps,
                };
                translate::compute(&source, backend).map(Module::Compute)
            }
            Code::Draw { vertex, fragment } => {
                let (kind, macros) = if is_scene(name) {
                    (ProgramKind::Scene, &self.scene_macros)
                } else {
                    (ProgramKind::FullScreen, self.context.standard)
                };
                let mut settings = self.context.settings(name);
                settings.outputs = outputs(name, fragment, macros)?;
                settings.mipmaps.clone_from(&fragment.directives.mipmaps);
                let formats: Vec<Format> = output_kind(name).map_or_else(Vec::new, |kind| {
                    let buffers = settings.outputs.iter();
                    buffers
                        .map(|&index| target_format(self.targets, kind(index)))
                        .collect()
                });
                let mipmapped = |sampler: &str| match Target::from_name(sampler_name(name, sampler))
                {
                    Some(Target::Shadow(index)) => {
                        self.shadow.color_mipmaps.get(usize::from(index)) == Some(&true)
                    }
                    Some(target) => settings.mipmaps.contains(&target),
                    None => sampler.contains("shadow") && self.shadow.depth_mipmaps.contains(&true),
                };
                let source = DrawSource {
                    name,
                    vertex: &vertex.text,
                    fragment: &fragment.text,
                    kind,
                    outputs: &settings.outputs,
                    formats: &formats,
                    alpha_test: job.alpha_test,
                    hardware_shadows: self.hardware_shadows,
                    macros,
                    images: &self.image_formats,
                    clamps: &clamps,
                    mipmapped: &mipmapped,
                };
                let modules = translate::draw(&source, backend)?;
                let mut program = DrawProgram {
                    name: (*name).to_owned(),
                    modules,
                    settings,
                };
                Ok(if is_scene(name) {
                    program.settings.alpha_test = Some(job.alpha_test);
                    Module::Scene(Arc::new(program))
                } else {
                    Module::Screen(program)
                })
            }
        }
    }
}

/// What the programs that will run touch. Names are those of the programs.
#[derive(Default)]
struct Uses<'a> {
    settings: Vec<(&'a str, &'a ProgramSettings)>,
    layouts: Vec<(&'a str, &'a Layout)>,
    /// `bufferObject`s that hold work group counts.
    indirect: BTreeSet<u8>,
}

impl<'a> Uses<'a> {
    fn add(&mut self, name: &'a str, settings: &'a ProgramSettings, layout: &'a Layout) {
        self.settings.push((name, settings));
        self.layouts.push((name, layout));
    }

    fn textures(&self) -> impl Iterator<Item = (&'a str, &'a TextureSlot)> {
        self.layouts
            .iter()
            .flat_map(|&(name, layout)| layout.textures.iter().map(move |slot| (name, slot)))
    }

    /// May repeat a buffer.
    fn targets(&self, buffer_images: &BTreeMap<String, Target>) -> impl Iterator<Item = Target> {
        let configured = self.settings.iter().flat_map(|&(name, settings)| {
            let written = output_kind(name).into_iter();
            written
                .flat_map(move |kind| settings.outputs.iter().map(move |&index| kind(index)))
                .chain(settings.flips.keys().copied())
                .chain(settings.mipmaps.iter().copied())
        });
        let sampled = self
            .textures()
            .filter_map(|(name, slot)| Target::from_name(sampler_name(name, &slot.name)));
        let stored = self
            .layouts
            .iter()
            .flat_map(|(_, layout)| &layout.images)
            .filter_map(move |slot| buffer_images.get(&slot.name).copied());
        configured.chain(sampled).chain(stored)
    }

    fn images(&self, images: &[CustomImage]) -> Vec<CustomImage> {
        let layouts = || self.layouts.iter().map(|(_, layout)| layout);
        let is_used = |image: &&CustomImage| {
            layouts().any(|layout| {
                layout.images.iter().any(|slot| slot.name == image.name)
                    || layout
                        .textures
                        .iter()
                        .any(|slot| slot.name == image.sampler)
            })
        };
        images.iter().filter(is_used).cloned().collect()
    }

    fn buffers(
        &self,
        source: &PackSource,
        objects: &BTreeMap<u8, BufferObject>,
        errors: &mut Vec<PackError>,
    ) -> BTreeMap<u8, StorageBuffer> {
        let is_used = |index: u8| {
            self.indirect.contains(&index)
                || self
                    .layouts
                    .iter()
                    .any(|(_, layout)| layout.buffers.iter().any(|slot| slot.index == index))
        };
        let mut buffers = BTreeMap::new();
        for (&index, object) in objects {
            if !is_used(index) {
                continue;
            }
            let contents = initial_contents(source, object).unwrap_or_else(|message| {
                errors.push(PackError::new(
                    SHADERS_PROPERTIES,
                    format!("bufferObject.{index}: {message}"),
                ));
                Vec::new()
            });
            let object = object.clone();
            buffers.insert(index, StorageBuffer { object, contents });
        }
        buffers
    }
}

fn initial_contents(source: &PackSource, object: &BufferObject) -> Result<Vec<u8>, String> {
    let BufferObject::File { bytes, path } = object else {
        return Ok(Vec::new());
    };
    let contents = source
        .bytes(path.trim_start_matches('/'))
        .ok_or_else(|| format!("the pack has no file `{path}`"))?;
    if contents.len() as u64 > *bytes {
        return Err(format!(
            "`{path}` is larger than the buffer's {bytes} bytes"
        ));
    }
    Ok(contents.to_vec())
}

/// Whether two sampler names stand for one of OptiFine's texture units.
fn same_unit(left: &str, right: &str) -> bool {
    match (Target::from_name(left), Target::from_name(right)) {
        (Some(left), Some(right)) => left == right,
        _ => current_name(left) == current_name(right),
    }
}

/// Replaces the legacy names of samplers that are no colour buffers.
fn current_name(sampler: &str) -> &str {
    match sampler {
        "texture" | "tex" => "gtexture",
        "gdepthtex" => "depthtex0",
        "watershadow" => "shadowtex0",
        _ => sampler,
    }
}

/// Decodes each custom texture that some program samples once.
struct TextureLoader<'a> {
    source: &'a PackSource,
    properties: &'a Properties,
    noise_resolution: u32,
    /// The generated `noisetex`.
    noise: Option<Arc<TextureOrigin>>,
    /// `None` for textures that failed.
    decoded: Vec<(&'a TextureSource, Option<Arc<TextureOrigin>>)>,
    errors: Vec<PackError>,
}

impl<'a> TextureLoader<'a> {
    fn bind<'u>(
        &mut self,
        uses: impl Iterator<Item = (&'u str, &'u TextureSlot)>,
    ) -> Vec<BoundTexture> {
        let mut bound: Vec<BoundTexture> = Vec::new();
        for (program, slot) in uses {
            let Some(stage) = Stage::of_program(program) else {
                continue;
            };
            if bound.iter().any(|bound| bound.serves(stage, slot)) {
                continue;
            }
            if let Some(texture) = self.replacement(program, slot) {
                bound.push(BoundTexture {
                    stage,
                    sampler: slot.name.clone(),
                    dimension: slot.dimension,
                    texture,
                });
            }
        }
        bound
    }

    /// `texture.<stage>.<name>`, then `customTexture.<name>`, then noise.
    fn replacement(&mut self, program: &str, slot: &TextureSlot) -> Option<Arc<TextureOrigin>> {
        let properties = self.properties;
        let is_volume = matches!(slot.dimension, Dimension::D3 | Dimension::Slices);
        let is_noise = slot.name == "noisetex" && !is_volume;
        let staged = properties
            .textures_for(program)
            .filter(|texture| {
                same_unit(
                    sampler_name(program, &texture.name),
                    sampler_name(program, &slot.name),
                )
            })
            .map(|texture| &texture.source);
        let named = properties.named_textures.get(&slot.name);
        let noise = properties.noise.as_ref().filter(|_| is_noise);
        let custom = staged.chain(named).chain(noise).find(|source| {
            let raw = source.raw.as_ref();
            raw.is_some_and(|raw| raw.kind == "TEXTURE_3D") == is_volume
        });
        if let Some(texture) = custom.and_then(|source| self.load(source)) {
            return Some(texture);
        }
        let resolution = self.noise_resolution;
        is_noise.then(|| {
            let noise = self.noise.get_or_insert_with(|| {
                Arc::new(TextureOrigin::Pixels(textures::noise(resolution)))
            });
            Arc::clone(noise)
        })
    }

    /// Whether the volume that `program` samples as `sampler` clamps to its edges.
    fn clamps(&mut self, program: &str, sampler: &str) -> bool {
        let slot = TextureSlot {
            name: sampler.to_owned(),
            binding: 0,
            dimension: Dimension::Slices,
            sampling: Sampling::Float,
        };
        let texture = self.replacement(program, &slot);
        matches!(texture.as_deref(), Some(TextureOrigin::Pixels(texture)) if texture.clamp)
    }

    fn load(&mut self, texture: &'a TextureSource) -> Option<Arc<TextureOrigin>> {
        if let Some((_, decoded)) = self.decoded.iter().find(|(known, _)| *known == texture) {
            return decoded.clone();
        }
        let decoded = match textures::load(self.source, &texture.request()) {
            Ok(origin) => Some(Arc::new(origin)),
            Err(error) => {
                self.errors.push(error);
                None
            }
        };
        self.decoded.push((texture, decoded.clone()));
        decoded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::Inputs;
    use crate::options::Os;

    const VERTEX: &str = "\
#version 120
varying vec2 uv;
void main() {
    gl_Position = ftransform();
    uv = gl_MultiTexCoord0.xy;
}
";
    const BROKEN: &str = "\
#version 120
void main() {
    gl_FragData[0] = vec4(undeclared);
}
";

    /// A pack of valid programs that each copy one sampler. `files` come on top
    /// and replace files of the same name.
    fn pack(programs: &[(&str, &str)], files: &[(&str, &str)]) -> PackSource {
        let programs = programs.iter().flat_map(|(name, sampler)| {
            let fragment = format!(
                "#version 120\nuniform sampler2D {sampler};\nvarying vec2 uv;\n\
                 void main() {{\n    gl_FragData[0] = texture2D({sampler}, uv);\n}}\n"
            );
            [
                (format!("{name}.vsh"), VERTEX.as_bytes().to_vec()),
                (format!("{name}.fsh"), fragment.into_bytes()),
            ]
        });
        let files = files
            .iter()
            .map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec()));
        PackSource::from_files("test", programs.chain(files))
    }

    fn load_with(source: &PackSource, values: &[(&str, &str)]) -> Result<Pack, PackError> {
        load_until(source, values, &|| false)
    }

    fn load_until(
        source: &PackSource,
        values: &[(&str, &str)],
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Pack, PackError> {
        let values: Values = values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        load_source(source, &request(&host(), &values), cancelled)
    }

    fn host() -> Host {
        Host {
            minecraft: 12104,
            os: Os::Linux,
            iris: true,
            features: vec!["CUSTOM_IMAGES".to_owned()],
        }
    }

    fn request<'a>(host: &'a Host, values: &'a Values) -> Request<'a> {
        Request {
            path: Path::new(""),
            values,
            host,
            world: World::Overworld,
            backend: Backend::native(),
        }
    }

    fn names(programs: &[FullProgram]) -> Vec<&str> {
        programs
            .iter()
            .map(|program| program.name.as_str())
            .collect()
    }

    fn reports(pack: &Pack, program: &str) -> bool {
        pack.errors
            .iter()
            .any(|error| error.to_string().contains(program))
    }

    #[test]
    fn slots_fall_back_and_share_programs_with_equal_alpha_tests() {
        let source = pack(
            &[
                ("gbuffers_terrain", "texture"),
                ("gbuffers_water", "texture"),
            ],
            &[("gbuffers_water.gsh", "")],
        );
        let pack = load_with(&source, &[]).unwrap();
        let solid = &pack.scene[&SceneSlot::TerrainSolid];
        let cutout = &pack.scene[&SceneSlot::TerrainCutout];

        assert_eq!(solid.name, "gbuffers_terrain");
        assert!(Arc::ptr_eq(solid, &pack.scene[&SceneSlot::Water]));
        assert!(Arc::ptr_eq(cutout, &pack.scene[&SceneSlot::Block]));
        assert!(!Arc::ptr_eq(solid, cutout));
        assert_eq!(solid.settings.alpha_test, Some(None));
        assert!(matches!(cutout.settings.alpha_test, Some(Some(_))));
        // Entities fall back to `gbuffers_textured_lit`, never to terrain.
        assert!(!pack.scene.contains_key(&SceneSlot::Entities));
        let [error] = pack.errors.as_slice() else {
            panic!("unexpected errors: {:?}", pack.errors);
        };
        assert_eq!(error.origin, "gbuffers_water");
        assert!(error.message.contains("geometry"), "{error}");
    }

    #[test]
    fn an_explicit_alpha_test_lets_every_slot_share_one_program() {
        let source = pack(
            &[("gbuffers_terrain", "texture")],
            &[(
                "shaders.properties",
                "alphaTest.gbuffers_terrain=GREATER 0.5\n",
            )],
        );
        let pack = load_with(&source, &[]).unwrap();
        let solid = &pack.scene[&SceneSlot::TerrainSolid];
        assert!(Arc::ptr_eq(solid, &pack.scene[&SceneSlot::TerrainCutout]));
        let test = solid.settings.alpha_test.unwrap().unwrap();
        assert_eq!(test.reference, 0.5);
    }

    #[test]
    fn custom_uniforms_use_the_chosen_options() {
        struct Nothing;
        impl Inputs for Nothing {
            fn get(&self, _: &str) -> Option<Value> {
                None
            }
            fn matrix(&self, _: &str) -> Option<[f32; 16]> {
                None
            }
        }

        let source = pack(
            &[("gbuffers_terrain", "texture")],
            &[
                (
                    "final.fsh",
                    "#version 120\n#define WAVE_SPEED 0.5 // [0.5 3.0f]\n#define WAVES 2 // [2 8]\n\
                     void main() {\n    gl_FragColor = vec4(WAVE_SPEED * WAVES);\n}\n",
                ),
                ("final.vsh", VERTEX),
                (
                    "shaders.properties",
                    "uniform.float.speed=WAVE_SPEED * WAVES\n",
                ),
            ],
        );
        let speed = |values: &[(&str, &str)]| {
            let mut uniforms = load_with(&source, values).unwrap().custom_uniforms();
            uniforms.update(&Nothing, 0.0);
            uniforms.get("speed")
        };
        assert_eq!(speed(&[]), Some(Value::Float(1.0)));
        let chosen = [("WAVE_SPEED", "3.0f"), ("WAVES", "8")];
        assert_eq!(speed(&chosen), Some(Value::Float(24.0)));
    }

    #[test]
    fn disabled_programs_count_as_undefined() {
        let source = pack(
            &[
                ("gbuffers_terrain", "texture"),
                ("gbuffers_water", "texture"),
                ("composite", "colortex0"),
                ("composite1", "colortex0"),
            ],
            &[
                (
                    "final.fsh",
                    "#version 120\n#define FANCY_WATER\n#ifdef FANCY_WATER\n#endif\n\
                     void main() {\n    gl_FragColor = vec4(1.0);\n}\n",
                ),
                ("final.vsh", VERTEX),
                (
                    "shaders.properties",
                    "program.gbuffers_water.enabled=FANCY_WATER\n\
                     program.world-1/gbuffers_terrain.enabled=false\n\
                     profile.LOW=!FANCY_WATER !program.composite !program.world1/composite1\n",
                ),
            ],
        );
        let water = |pack: &Pack| pack.scene[&SceneSlot::Water].name.clone();

        let fancy = load_with(&source, &[]).unwrap();
        assert_eq!(water(&fancy), "gbuffers_water");
        assert_eq!(names(&fancy.composite), ["composite", "composite1"]);

        let low = load_with(&source, &[("FANCY_WATER", "false")]).unwrap();
        assert_eq!(water(&low), "gbuffers_terrain");
        assert_eq!(names(&low.composite), ["composite1"]);
    }

    const COMPUTE: &str = "#version 430
#define GLOW
#ifdef GLOW
#endif
#define BEAMS
layout(local_size_x = 4) in;
#ifdef BEAMS
shared vec4 samples[4];
writeonly uniform image2D colorimg0;
void main() {
    uint i = gl_LocalInvocationIndex;
    samples[i] = vec4(gl_GlobalInvocationID, 1.0);
    barrier();
    imageStore(colorimg0, ivec2(gl_GlobalInvocationID.xy), samples[3u - i]);
}
#else
void main() {}
#endif
";

    fn compute_pack(properties: &str) -> PackSource {
        pack(
            &[("gbuffers_terrain", "texture"), ("prepare2", "colortex0")],
            &[
                ("prepare2_a.csh", COMPUTE),
                ("final.csh", COMPUTE),
                ("shaders.properties", properties),
                ("block.properties", "#ifndef GLOW\nblock.7=stone\n#endif\n"),
            ],
        )
    }

    #[test]
    fn workgroup_fallback_applies_all_required_switches_before_drawing() {
        let source =
            compute_pack("program.world0/prepare2_a.enabled=GLOW\nprogram.final.enabled=BEAMS\n");
        let host = host();
        let values = Values::new();
        let request = request(&host, &values);
        let DevicePack {
            pack: full,
            disabled,
            ..
        } = load_for_device(&source, &request, 64).unwrap();
        assert!(full.errors.is_empty(), "{:?}", full.errors);
        assert!(disabled.is_empty());
        assert_eq!(full.prepare[0].compute[0].name, "prepare2_a");
        assert!(full.last.is_some());
        assert_eq!(full.blocks.block("minecraft:stone", &[]), None);

        let DevicePack {
            pack: reduced,
            options,
            disabled,
        } = load_for_device(&source, &request, 32).unwrap();
        assert_eq!(disabled, ["BEAMS", "GLOW"]);
        assert_eq!(options.entry("GLOW").unwrap().value(&values), "true");
        assert!(reduced.prepare[0].compute.is_empty());
        assert!(reduced.prepare[0].draw.is_some());
        assert!(reduced.last.is_none());
        assert_eq!(reduced.blocks.block("minecraft:stone", &[]), Some(7));
    }

    #[test]
    fn workgroup_fallback_keeps_the_requested_profiles_program_exclusions() {
        let source = pack(
            &[
                ("gbuffers_terrain", "texture"),
                ("composite5", "colortex0"),
                ("composite6", "colortex0"),
            ],
            &[
                ("prepare2_a.csh", COMPUTE),
                (
                    "shaders.properties",
                    "profile.HIGH=GLOW !program.composite5\n\
                     profile.LOW=!GLOW !program.composite6\n\
                     program.prepare2_a.enabled=GLOW\n\
                     #ifdef GLOW\nprogram.gbuffers_terrain.enabled=false\n#endif\n",
                ),
            ],
        );
        let host = host();
        let values = Values::new();
        let request = request(&host, &values);
        let reduced = load_for_device(&source, &request, 32).unwrap();
        assert_eq!(reduced.disabled, ["GLOW"]);
        assert_eq!(names(&reduced.pack.composite), ["composite6"]);
    }

    #[test]
    fn workgroup_fallback_requires_a_safe_gate_for_every_oversized_module() {
        let host = host();
        let first = "program.prepare2_a.enabled=GLOW\n";
        for second in ["", "program.final.enabled=BEAMS || GLOW"] {
            let source = compute_pack(&format!("{first}{second}"));
            let error = load_for_device(&source, &request(&host, &Values::new()), 32).unwrap_err();
            assert_eq!(error.origin, "final");
            assert!(error.message.contains("64") && error.message.contains("32"));
        }
        let source = compute_pack(&format!("{first}program.final.enabled=BEAMS"));
        let values = Values::from([("BEAMS".to_owned(), "true".to_owned())]);
        let error = load_for_device(&source, &request(&host, &values), 32).unwrap_err();
        assert_eq!(error.origin, "final");
        assert!(error.message.contains("BEAMS"));
    }

    #[test]
    fn workgroup_retry_must_exclude_the_program_and_fit_without_another_retry() {
        let host = host();
        let values = Values::new();
        let request = request(&host, &values);
        let still_enabled = compute_pack(
            "program.prepare2_a.enabled=false\n#ifdef BEAMS\nprogram.final.enabled=BEAMS\n#endif",
        );
        let error = load_for_device(&still_enabled, &request, 32).unwrap_err();
        assert_eq!(error.origin, "final");

        let newly_enabled = compute_pack(
            "program.prepare2_a.enabled=GLOW\n#ifdef GLOW\nprogram.final.enabled=false\n\
             #else\nprogram.final.enabled=BEAMS\n#endif",
        );
        let error = load_for_device(&newly_enabled, &request, 32).unwrap_err();
        assert_eq!(error.origin, "final");
        assert!(error.message.contains("BEAMS"));
    }

    #[test]
    fn broken_full_screen_programs_are_dropped_and_reported() {
        let source = pack(
            &[
                ("gbuffers_terrain", "texture"),
                ("composite", "colortex0"),
                ("composite2", "colortex0"),
                ("composite3", "colortex0"),
                ("composite10", "colortex0"),
                ("final", "colortex0"),
            ],
            &[("composite3.fsh", BROKEN), ("final.fsh", BROKEN)],
        );
        let pack = load_with(&source, &[]).unwrap();
        assert_eq!(
            names(&pack.composite),
            ["composite", "composite2", "composite10"]
        );
        assert_eq!(pack.last, None);
        assert_eq!(pack.errors.len(), 2, "{:?}", pack.errors);
        assert!(reports(&pack, "composite3"));
        assert!(reports(&pack, "final"));
    }

    #[test]
    fn broken_terrain_fails_only_without_a_working_fallback() {
        let broken = ("gbuffers_terrain.fsh", BROKEN);
        let source = pack(&[("gbuffers_terrain", "texture")], &[broken]);
        let error = load_with(&source, &[]).unwrap_err();
        assert!(error.to_string().contains("gbuffers_terrain"), "{error}");

        let source = pack(
            &[
                ("gbuffers_terrain", "texture"),
                ("gbuffers_basic", "texture"),
            ],
            &[broken],
        );
        let pack = load_with(&source, &[]).unwrap();
        assert_eq!(pack.scene[&SceneSlot::TerrainSolid].name, "gbuffers_basic");
        assert!(reports(&pack, "gbuffers_terrain"));
    }

    #[test]
    fn missing_required_features_are_listed() {
        let source = pack(
            &[("gbuffers_terrain", "texture")],
            &[(
                "shaders.properties",
                "iris.features.required=SSBO CUSTOM_IMAGES TESSELLATION_SHADERS\n",
            )],
        );
        let error = load_with(&source, &[]).unwrap_err();
        assert!(
            error.message.ends_with(": SSBO, TESSELLATION_SHADERS"),
            "{error}"
        );
    }

    #[test]
    fn cancelling_stops_between_programs() {
        let source = pack(&[("gbuffers_terrain", "texture")], &[]);
        let error = load_until(&source, &[], &|| true).unwrap_err();
        assert!(error.message.contains("cancelled"), "{error}");

        let started = AtomicUsize::new(0);
        let is_started = || started.load(Ordering::SeqCst) > 0;
        let result = run(10_000, &is_started, |_| {
            started.fetch_add(1, Ordering::SeqCst);
        });
        assert!(result.is_none());
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        assert!(started.into_inner() <= threads);
    }

    #[test]
    fn block_ids_follow_the_chosen_options() {
        let source = pack(
            &[("gbuffers_terrain", "texture")],
            &[
                (
                    "gbuffers_terrain.vsh",
                    "#version 120\n//#define WAVING\n#ifdef WAVING\n#endif\n\
                     varying vec2 uv;\nvoid main() {\n    gl_Position = ftransform();\n    \
                     uv = gl_MultiTexCoord0.xy;\n}\n",
                ),
                (
                    "block.properties",
                    "#ifdef WAVING\nblock.10=oak_leaves\n#else\nblock.20=oak_leaves\n#endif\n",
                ),
            ],
        );
        let leaves = |values: &[(&str, &str)]| {
            let pack = load_with(&source, values).unwrap();
            pack.blocks.block("minecraft:oak_leaves", &[])
        };
        assert_eq!(leaves(&[]), Some(20));
        assert_eq!(leaves(&[("WAVING", "true")]), Some(10));
    }

    #[test]
    fn shadow_programs_need_a_reader_or_an_explicit_switch() {
        let has_shadows = |sampler: &str, properties: &str| {
            let source = pack(
                &[
                    ("gbuffers_terrain", "texture"),
                    ("shadow", "texture"),
                    ("composite", sampler),
                ],
                &[("shaders.properties", properties)],
            );
            let pack = load_with(&source, &[]).unwrap();
            pack.scene.contains_key(&SceneSlot::ShadowSolid)
        };
        assert!(has_shadows("shadowtex0", ""));
        assert!(!has_shadows("colortex0", ""));
        assert!(has_shadows("colortex0", "shadow.enabled=true\n"));
        assert!(!has_shadows("shadowtex0", "shadow.enabled=false\n"));
    }

    #[test]
    fn targets_cover_every_use_and_make_gdepth_precise() {
        let load = |terrain_comment: &str| {
            let composite = "#version 120\n/* RENDERTARGETS: 5 */\nuniform sampler2D gdepth;\n\
                             varying vec2 uv;\nvoid main() {\n    \
                             gl_FragData[0] = texture2D(gdepth, uv);\n}\n";
            let terrain = format!(
                "#version 120\n{terrain_comment}\nuniform sampler2D texture;\n\
                 varying vec2 uv;\nvoid main() {{\n    \
                 gl_FragData[0] = texture2D(texture, uv);\n}}\n"
            );
            let source = pack(
                &[("gbuffers_terrain", "texture"), ("composite", "gdepth")],
                &[
                    ("gbuffers_terrain.fsh", terrain.as_str()),
                    ("composite.fsh", composite),
                    ("shaders.properties", "size.buffer.colortex6=0.5 0.5\n"),
                ],
            );
            load_with(&source, &[]).unwrap().targets
        };
        let targets = load("");
        let used: Vec<Target> = targets.keys().copied().collect();
        assert_eq!(used, [0, 1, 5, 6].map(Target::Color));
        assert_eq!(targets[&Target::Color(1)].format, Format::Rgba32f);

        let targets = load("/* const int colortex1Format = RGBA8; */");
        assert_eq!(targets[&Target::Color(1)].format, Format::Rgba8);
    }

    #[test]
    fn custom_textures_replace_the_aliases_of_a_sampler_in_their_stage() {
        let source = pack(
            &[
                ("gbuffers_terrain", "texture"),
                ("deferred", "colortex7"),
                ("composite", "colortex7"),
            ],
            &[(
                "shaders.properties",
                "texture.composite.gaux4=minecraft:textures/atlas/blocks.png\n",
            )],
        );
        let pack = load_with(&source, &[]).unwrap();
        let texture = |program: &FullProgram| {
            let slot = &program.draw.as_ref().unwrap().layout.textures[0];
            pack.texture(&program.name, slot).map(|texture| &**texture)
        };
        assert_eq!(texture(&pack.deferred[0]), None);
        assert_eq!(
            texture(&pack.composite[0]),
            Some(&TextureOrigin::BlockAtlas)
        );
    }

    #[test]
    fn volume_textures_replace_3d_samplers_and_their_sliced_form() {
        let (properties, _) = Properties::parse(
            "texture.composite.colortex6.1=cloud.dat TEXTURE_3D R8 1 1 1 RED UNSIGNED_BYTE\n",
        );
        let source = pack(&[], &[("cloud.dat", "x")]);
        let mut loader = TextureLoader {
            source: &source,
            properties: &properties,
            noise_resolution: 1,
            noise: None,
            decoded: Vec::new(),
            errors: Vec::new(),
        };
        let mut is_replaced = |dimension: Dimension| {
            let slot = TextureSlot {
                name: "colortex6".to_owned(),
                binding: 0,
                dimension,
                sampling: Sampling::Float,
            };
            loader.replacement("composite", &slot).is_some()
        };
        assert!(is_replaced(Dimension::D3));
        assert!(is_replaced(Dimension::Slices));
        assert!(!is_replaced(Dimension::D2));
        assert!(loader.clamps("composite", "colortex6"));
    }
}
