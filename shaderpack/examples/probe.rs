//! Translates every Overworld program of a pack and reports what fails.
//!
//! ```text
//! cargo run -p litematica-shaderpack --example probe -- <pack path> [name filter]
//!     [--all-options] [--dump dir] [--backend msl|hlsl|spirv]
//! ```
//!
//! `--all-options` then translates the pack once per profile and once per
//! boolean option flipped from its default, and reports the failures that the
//! defaults do not have. Programs whose source stays the same are skipped.
//!
//! `--dump` writes the artifacts of every stage, also those of programs that
//! fail: `<program>.<stage>.pre.glsl` without macros, `<program>.<stage>.glsl`
//! as given to glslang and `<program>.<stage>.wgsl`. Those of failures under
//! `--all-options` go to a folder named after the option.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use litematica_shaderpack::conditional::{self, Macros};
use litematica_shaderpack::directives::{self, Directives, PackDirectives};
use litematica_shaderpack::options::{Host, OptionKind, Options, Os, Values, standard_macros};
use litematica_shaderpack::properties::Properties;
use litematica_shaderpack::source::{PackSource, World};
use litematica_shaderpack::translate::{
    self, Artifact, Backend, ComputeSource, DrawSource, ProgramKind, Stage,
};
use litematica_shaderpack::types::{AlphaTest, Compare, Format, PackError, Target, WorkGroups};

const USAGE: &str = "usage: probe <pack path> [name filter] [--all-options] [--dump dir] \
                     [--backend msl|hlsl|spirv]";
const PROPERTIES: &str = "shaders.properties";
const FEATURES: [&str; 8] = [
    "BLOCK_EMISSION_ATTRIBUTE",
    "COMPUTE_SHADERS",
    "CUSTOM_IMAGES",
    "ENTITY_TRANSLUCENT",
    "FADE_VARIABLE",
    "PER_BUFFER_BLENDING",
    "SEPARATE_HARDWARE_SAMPLERS",
    "SSBO",
];
/// The shader compilers recurse as deep as the code nests.
const STACK_SIZE: usize = 16 << 20;

/// Whether a program belongs to another mod.
fn is_foreign(name: &str) -> bool {
    ["dh_", "clrwl_", "voxy"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || name.ends_with("_voxels")
}

struct Arguments {
    pack: PathBuf,
    filter: String,
    all_options: bool,
    dump: Option<PathBuf>,
    backend: Backend,
}

impl Arguments {
    fn parse() -> Option<Self> {
        let mut pack = None;
        let mut filter = None;
        let mut all_options = false;
        let mut dump = None;
        let mut backend = Backend::native();
        let mut arguments = std::env::args().skip(1);
        while let Some(argument) = arguments.next() {
            match argument.as_str() {
                "--all-options" => all_options = true,
                "--dump" => dump = Some(PathBuf::from(arguments.next()?)),
                "--backend" => {
                    backend = match arguments.next()?.as_str() {
                        "msl" => Backend::Msl,
                        "hlsl" => Backend::Hlsl,
                        "spirv" => Backend::Spirv,
                        _ => return None,
                    }
                }
                _ if argument.starts_with("--") => return None,
                _ if pack.is_none() => pack = Some(PathBuf::from(argument)),
                _ if filter.is_none() => filter = Some(argument),
                _ => return None,
            }
        }
        Some(Self {
            pack: pack?,
            filter: filter.unwrap_or_default(),
            all_options,
            dump,
            backend,
        })
    }
}

/// Active source text and what it asks for.
struct Shader {
    text: String,
    directives: Directives,
}

enum Code {
    Draw { vertex: Shader, fragment: Shader },
    Compute(Shader),
}

struct Program {
    name: String,
    code: Result<Code, PackError>,
}

struct Pack {
    source: PackSource,
    /// `shaders.properties` as the pack has it.
    properties: String,
    macros: Macros,
    options: Options,
}

impl Pack {
    fn open(path: &Path, backend: Backend) -> Result<Self, PackError> {
        let source = PackSource::open(path)?;
        let macros = standard_macros(&Host {
            minecraft: 12104,
            os: match backend {
                Backend::Msl => Os::Mac,
                Backend::Hlsl => Os::Windows,
                Backend::Spirv => Os::Linux,
            },
            iris: true,
            features: FEATURES.map(str::to_owned).to_vec(),
        });
        let properties = source.text(PROPERTIES).unwrap_or_default().into_owned();
        let standard = conditional::filter(PROPERTIES, &properties, &macros)?;
        let options = Options::discover(&source, &standard)?;
        Ok(Self {
            source,
            properties,
            macros,
            options,
        })
    }

    /// The pack with the given option values, and problems in its properties.
    fn configure<'a>(
        &'a self,
        values: &'a Values,
    ) -> Result<(Configured<'a>, Vec<PackError>), PackError> {
        let mut macros = self.macros.clone();
        macros.extend(self.options.macros(values));
        let text = conditional::filter(PROPERTIES, &self.properties, &macros)?;
        let (properties, problems) = Properties::parse_with(&text, &macros);
        let configured = Configured {
            pack: self,
            values,
            properties,
        };
        Ok((configured, problems))
    }
}

struct Configured<'a> {
    pack: &'a Pack,
    values: &'a Values,
    properties: Properties,
}

impl Configured<'_> {
    fn shader(&self, path: &str) -> Result<Shader, PackError> {
        let source = self.pack.source.expand(path)?;
        let text = self.pack.options.apply(&source, self.values);
        let version = text
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("#version"))
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap_or("110");
        let mut macros = self.pack.macros.clone();
        macros.insert("__VERSION__".to_owned(), version.to_owned());
        let text = conditional::filter(path, &text, &macros)?;
        let directives = directives::scan(path, &text)?;
        Ok(Shader { text, directives })
    }

    /// Every enabled program of the Overworld, and how many are disabled.
    fn programs(&self) -> (Vec<Program>, usize) {
        let mut programs = Vec::new();
        let mut disabled = 0;
        let options = &self.pack.options;
        let is_on = |option: &str| {
            options
                .entry(option)
                .is_some_and(|entry| entry.value(self.values) == "true")
        };
        let off: BTreeSet<&str> = options
            .disabled_programs(self.values)
            .map(|program| program.strip_prefix("world0/").unwrap_or(program))
            .collect();
        let mut add = |name: &str, load: &dyn Fn() -> Result<Code, PackError>| {
            let enabled = self.properties.enabled(name, World::Overworld, &is_on);
            if enabled && !off.contains(name) {
                programs.push(Program {
                    name: name.to_owned(),
                    code: load(),
                });
            } else {
                disabled += 1;
            }
        };
        for (name, files) in self.pack.source.programs(World::Overworld) {
            if is_foreign(&name) {
                continue;
            }
            for (compute, path) in &files.compute {
                add(compute, &|| self.shader(path).map(Code::Compute));
            }
            if files.vertex.is_none() && files.fragment.is_none() {
                continue;
            }
            add(&name, &|| {
                let missing = |stage: &str| PackError::new(&*name, format!("no {stage} shader"));
                let vertex = files.vertex.as_deref().ok_or_else(|| missing("vertex"))?;
                let fragment = files
                    .fragment
                    .as_deref()
                    .ok_or_else(|| missing("fragment"))?;
                if files.geometry.is_some() || files.tessellation {
                    return Err(PackError::new(
                        &*name,
                        "geometry and tessellation shaders are not supported",
                    ));
                }
                Ok(Code::Draw {
                    vertex: self.shader(vertex)?,
                    fragment: self.shader(fragment)?,
                })
            });
        }
        (programs, disabled)
    }

    fn image_formats(&self, merged: &PackDirectives) -> BTreeMap<String, Format> {
        let colors = (0..32).map(Target::Color);
        let shadows = (0..8).map(Target::Shadow);
        let buffers = colors.chain(shadows).map(|target| {
            let name = match target {
                Target::Color(index) => format!("colorimg{index}"),
                Target::Shadow(index) => format!("shadowcolorimg{index}"),
            };
            (name, target_format(merged, target))
        });
        let custom = self
            .properties
            .images
            .iter()
            .map(|image| (image.name.clone(), image.format));
        buffers.chain(custom).collect()
    }

    fn jobs(&self) -> Jobs {
        let (programs, disabled) = self.programs();
        let mut found: Vec<&Directives> = Vec::new();
        for program in &programs {
            match &program.code {
                Ok(Code::Draw { vertex, fragment }) => {
                    found.extend([&vertex.directives, &fragment.directives]);
                }
                Ok(Code::Compute(shader)) => found.push(&shader.directives),
                Err(_) => {}
            }
        }
        let merged = directives::merge(&found);
        let mut macros = self.pack.macros.clone();
        if self.properties.flags.separate_ao {
            macros.insert("LP_SEPARATE_AO".to_owned(), String::new());
        }
        Jobs {
            images: self.image_formats(&merged),
            macros,
            disabled,
            programs: programs
                .into_iter()
                .map(|program| {
                    let job = program
                        .code
                        .map(|code| self.job(&program.name, code, &merged));
                    (program.name, job)
                })
                .collect(),
        }
    }

    fn job(&self, name: &str, code: Code, merged: &PackDirectives) -> Job {
        match code {
            Code::Draw { vertex, fragment } => {
                let scene = is_scene(name);
                let settings = self.properties.settings(name, World::Overworld);
                let default_test = scene.then_some(AlphaTest {
                    compare: Compare::Greater,
                    reference: 0.1,
                });
                let outputs: Vec<u8> = fragment
                    .directives
                    .outputs
                    .unwrap_or_else(|| (0..8).collect());
                let buffer: fn(u8) -> Target = if name.starts_with("shadow") {
                    Target::Shadow
                } else {
                    Target::Color
                };
                let mut formats = Vec::new();
                if name != "final" {
                    let targets = outputs.iter().map(|&index| buffer(index));
                    formats.extend(targets.map(|target| target_format(merged, target)));
                }
                Job::Draw {
                    vertex: vertex.text,
                    fragment: fragment.text,
                    kind: if scene {
                        ProgramKind::Scene
                    } else {
                        ProgramKind::FullScreen
                    },
                    outputs,
                    formats,
                    alpha_test: settings.alpha_test.unwrap_or(default_test),
                    hardware_shadows: merged.shadow.hardware_filtering,
                    mipmaps: fragment.directives.mipmaps,
                }
            }
            Code::Compute(shader) => Job::Compute {
                source: shader.text,
                groups: self
                    .properties
                    .indirect(name, World::Overworld)
                    .or(shader.directives.work_groups)
                    .unwrap_or(WorkGroups::Relative([1.0, 1.0])),
            },
        }
    }
}

fn target_format(merged: &PackDirectives, target: Target) -> Format {
    let settings = merged.targets.get(&target).copied();
    settings.unwrap_or_default().format
}

fn is_scene(name: &str) -> bool {
    name.starts_with("gbuffers_") || (name.starts_with("shadow") && !name.starts_with("shadowcomp"))
}

/// What translating one program reads, apart from what all programs share.
#[derive(PartialEq)]
enum Job {
    Draw {
        vertex: String,
        fragment: String,
        kind: ProgramKind,
        outputs: Vec<u8>,
        /// Empty for the screen.
        formats: Vec<Format>,
        alpha_test: Option<AlphaTest>,
        hardware_shadows: [bool; 2],
        mipmaps: Vec<Target>,
    },
    Compute {
        source: String,
        groups: WorkGroups,
    },
}

/// File names and their text.
type Artifacts = Vec<(String, String)>;

struct Jobs {
    programs: BTreeMap<String, Result<Job, PackError>>,
    disabled: usize,
    macros: Macros,
    images: BTreeMap<String, Format>,
}

impl Jobs {
    /// Whether a program of the same name has the same input in `other`.
    fn matches(&self, other: &Self, name: &str) -> bool {
        self.macros == other.macros
            && self.images == other.images
            && self.programs.get(name) == other.programs.get(name)
    }

    /// Translates a program. The artifacts stay empty unless `keep` is set.
    fn translate(
        &self,
        name: &str,
        job: &Result<Job, PackError>,
        backend: Backend,
        keep: bool,
    ) -> (Result<(), PackError>, Artifacts) {
        let mut artifacts = Artifacts::new();
        let mut trace = |stage: Stage, artifact: Artifact, text: &str| {
            if !keep {
                return;
            }
            let extension = match artifact {
                Artifact::Preprocessed => "pre.glsl",
                Artifact::Rewritten => "glsl",
                Artifact::Wgsl => "wgsl",
            };
            let file = format!("{name}.{}.{extension}", stage.name());
            artifacts.push((file, text.to_owned()));
        };
        let outcome = match job {
            Err(error) => Err(error.clone()),
            Ok(Job::Draw {
                vertex,
                fragment,
                kind,
                outputs,
                formats,
                alpha_test,
                hardware_shadows,
                mipmaps,
            }) => {
                let source = DrawSource {
                    name,
                    vertex,
                    fragment,
                    kind: *kind,
                    outputs,
                    formats,
                    alpha_test: *alpha_test,
                    hardware_shadows: *hardware_shadows,
                    macros: &self.macros,
                    images: &self.images,
                    clamps: &|_| false,
                    mipmapped: &|sampler| {
                        Target::from_name(sampler).is_some_and(|target| mipmaps.contains(&target))
                    },
                };
                translate::draw_traced(&source, backend, &mut trace).map(drop)
            }
            Ok(Job::Compute { source, groups }) => {
                let source = ComputeSource {
                    name,
                    source,
                    groups: *groups,
                    macros: &self.macros,
                    images: &self.images,
                    clamps: &|_| false,
                };
                translate::compute_traced(&source, backend, &mut trace).map(drop)
            }
        };
        (outcome, artifacts)
    }
}

fn write_artifacts(folder: &Path, artifacts: &[(String, String)]) -> io::Result<()> {
    let named = |path: &Path, error: io::Error| {
        io::Error::new(error.kind(), format!("{}: {error}", path.display()))
    };
    fs::create_dir_all(folder).map_err(|error| named(folder, error))?;
    for (file, text) in artifacts {
        let path = folder.join(file);
        fs::write(&path, text).map_err(|error| named(&path, error))?;
    }
    Ok(())
}

/// Calls `work` with every index below `count`, on as many threads as the
/// machine runs at once. The results are in order.
fn parallel<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync) -> io::Result<Vec<T>> {
    let threads = thread::available_parallelism().map_or(1, usize::from);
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
    let mut results = thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..threads.min(count) {
            let builder = thread::Builder::new().stack_size(STACK_SIZE);
            workers.push(builder.spawn_scoped(scope, worker)?);
        }
        let mut results = Vec::with_capacity(count);
        for worker in workers {
            match worker.join() {
                Ok(done) => results.extend(done),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        Ok::<_, io::Error>(results)
    })?;
    results.sort_unstable_by_key(|(index, _)| *index);
    Ok(results.into_iter().map(|(_, result)| result).collect())
}

/// An error without the code it quotes and with every number as `N`, so that
/// the same problem in several programs reads the same.
fn cause(message: &str) -> String {
    let end = [" [line ", " [generated: ", " [WGSL line "]
        .iter()
        .filter_map(|start| message.find(start))
        .min()
        .unwrap_or(message.len());
    let mut cause = String::new();
    for character in message[..end].chars() {
        if !character.is_ascii_digit() {
            cause.push(character);
        } else if !cause.ends_with('N') {
            cause.push('N');
        }
    }
    cause
}

/// Translates the pack as it comes. Returns the causes of failures by program.
fn try_defaults(
    pack: &Pack,
    jobs: &Jobs,
    arguments: &Arguments,
) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let chosen: Vec<_> = jobs
        .programs
        .iter()
        .filter(|(name, _)| name.contains(&arguments.filter))
        .collect();
    let outcomes = parallel(chosen.len(), |index| {
        let (name, job) = chosen[index];
        let keep = arguments.dump.is_some();
        let (outcome, artifacts) = jobs.translate(name, job, arguments.backend, keep);
        if let Some(dump) = &arguments.dump {
            write_artifacts(dump, &artifacts)?;
        }
        Ok::<_, io::Error>(outcome)
    })?;

    let mut failures = BTreeMap::new();
    for ((name, _), outcome) in chosen.iter().zip(outcomes) {
        match outcome? {
            Ok(()) => println!("ok      {name}"),
            Err(error) => {
                println!("FAILED  {name}: {}", error.message);
                failures.insert((*name).clone(), cause(&error.message));
            }
        }
    }
    println!(
        "\n{}: {} translated, {} failed, {} disabled by default",
        pack.source.name(),
        chosen.len() - failures.len(),
        failures.len(),
        jobs.disabled
    );
    let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, cause) in &failures {
        groups.entry(cause).or_default().push(name);
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, programs)| std::cmp::Reverse(programs.len()));
    for (cause, programs) in groups {
        println!(
            "{:4}  {cause}\n      {}",
            programs.len(),
            programs.join(" ")
        );
    }
    Ok(failures)
}

/// Failures of one cause.
struct Group<'a> {
    count: usize,
    /// The first message in full.
    example: String,
    /// The choices that trigger it, by program.
    programs: BTreeMap<String, Vec<&'a str>>,
}

/// Translates the pack with every profile and with every boolean option
/// flipped, and prints the failures that `known` does not have. Returns
/// whether there are any.
fn try_options(
    pack: &Pack,
    defaults: &Jobs,
    known: &BTreeMap<String, String>,
    arguments: &Arguments,
) -> Result<bool, Box<dyn Error>> {
    let profiles = pack.options.profiles().iter().map(|profile| {
        let label = format!("profile.{}", profile.name);
        (label, profile.values.clone())
    });
    let flipped = pack.options.entries().iter().filter_map(|entry| {
        let OptionKind::Bool { default } = entry.kind else {
            return None;
        };
        let value = (!default).to_string();
        let label = format!("{}={value}", entry.name);
        Some((label, Values::from([(entry.name.clone(), value)])))
    });
    let choices: Vec<(String, Values)> = profiles.chain(flipped).collect();

    let found = parallel(choices.len(), |index| {
        let (label, values) = &choices[index];
        let jobs = match pack.configure(values) {
            Ok((configured, _)) => configured.jobs(),
            Err(error) => return Ok(vec![(error.origin, error.message)]),
        };
        let mut failures = Vec::new();
        for (name, job) in &jobs.programs {
            if !name.contains(&arguments.filter) || jobs.matches(defaults, name) {
                continue;
            }
            let keep = arguments.dump.is_some();
            let (outcome, artifacts) = jobs.translate(name, job, arguments.backend, keep);
            let Err(error) = outcome else {
                continue;
            };
            if known.get(name) == Some(&cause(&error.message)) {
                continue;
            }
            if let Some(dump) = &arguments.dump {
                write_artifacts(&dump.join(label.replace('/', "_")), &artifacts)?;
            }
            failures.push((name.clone(), error.message));
        }
        Ok::<_, io::Error>(failures)
    })?;

    let mut groups: BTreeMap<String, Group<'_>> = BTreeMap::new();
    let mut total = 0;
    for ((label, _), failures) in choices.iter().zip(found) {
        for (name, message) in failures? {
            let group = groups.entry(cause(&message)).or_insert_with(|| Group {
                count: 0,
                example: message,
                programs: BTreeMap::new(),
            });
            group.count += 1;
            group.programs.entry(name).or_default().push(label);
            total += 1;
        }
    }
    println!(
        "\n{} profiles and options tried: {total} failures the defaults do not have",
        choices.len()
    );
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.count));
    for group in &groups {
        println!("{:4}  {}", group.count, group.example);
        for (name, labels) in &group.programs {
            println!("      {name}: {}", labels.join(" "));
        }
    }
    Ok(total > 0)
}

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let Some(arguments) = Arguments::parse() else {
        eprintln!("{USAGE}");
        return Ok(ExitCode::from(2));
    };
    let pack = Pack::open(&arguments.pack, arguments.backend)?;
    let values = Values::new();
    let (configured, problems) = pack.configure(&values)?;
    for problem in problems {
        eprintln!("warning: {problem}");
    }
    let jobs = configured.jobs();
    let known = try_defaults(&pack, &jobs, &arguments)?;
    let mut failed = !known.is_empty();
    if arguments.all_options {
        failed |= try_options(&pack, &jobs, &known, &arguments)?;
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
