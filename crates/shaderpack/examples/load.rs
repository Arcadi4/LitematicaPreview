//! Loads a pack the way the app does and prints what the renderer would get.
//!
//! ```text
//! cargo run -p litematica-shaderpack --example load -- <pack path>
//!     [--world nether|end] [--set NAME=VALUE]...
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use litematica_shaderpack::options::{Host, Os, Values};
use litematica_shaderpack::pack::{self, FullProgram, Pack, Request};
use litematica_shaderpack::source::World;
use litematica_shaderpack::textures::TextureOrigin;
use litematica_shaderpack::translate::Backend;
use litematica_shaderpack::types::{Extent, PackError, Target};

const USAGE: &str = "usage: load <pack path> [--world nether|end] [--set NAME=VALUE]...";
/// Those of the app's `shader_host`.
const FEATURES: [&str; 10] = [
    "CUSTOM_IMAGES",
    "SSBO",
    "COMPUTE_SHADERS",
    "ENTITY_TRANSLUCENT",
    "BLOCK_EMISSION_ATTRIBUTE",
    "SEPARATE_HARDWARE_SAMPLERS",
    "HIGHER_SHADOWCOLOR",
    "PER_BUFFER_BLENDING",
    "REVERSED_CULLING",
    "CAN_DISABLE_WEATHER",
];

struct Arguments {
    path: PathBuf,
    world: World,
    values: Values,
}

impl Arguments {
    fn parse() -> Option<Self> {
        let mut path = None;
        let mut world = World::Overworld;
        let mut values = Values::new();
        let mut arguments = std::env::args().skip(1);
        while let Some(argument) = arguments.next() {
            match argument.as_str() {
                "--world" => {
                    world = match arguments.next()?.as_str() {
                        "nether" => World::Nether,
                        "end" => World::End,
                        _ => return None,
                    }
                }
                "--set" => {
                    let setting = arguments.next()?;
                    let (name, value) = setting.split_once('=')?;
                    values.insert(name.to_owned(), value.to_owned());
                }
                _ if argument.starts_with("--") || path.is_some() => return None,
                _ => path = Some(PathBuf::from(argument)),
            }
        }
        Some(Self {
            path: path?,
            world,
            values,
        })
    }

    fn load(&self) -> Result<Pack, PackError> {
        let host = Host {
            minecraft: 260_400,
            os: if cfg!(windows) {
                Os::Windows
            } else if cfg!(target_os = "macos") {
                Os::Mac
            } else if cfg!(target_os = "linux") {
                Os::Linux
            } else {
                Os::Other
            },
            iris: true,
            features: FEATURES.map(str::to_owned).to_vec(),
        };
        if !self.values.is_empty() {
            self.check_values(&host)?;
        }
        let request = Request {
            path: &self.path,
            values: &self.values,
            host: &host,
            world: self.world,
            backend: Backend::native(),
        };
        let start = Instant::now();
        let result = pack::load(&request, &|| false);
        println!("{:.2?} for {:?}", start.elapsed(), self.world);
        result
    }

    /// Loading ignores values that an option cannot have; here they are typos.
    fn check_values(&self, host: &Host) -> Result<(), PackError> {
        let options = pack::inspect(&self.path, host)?;
        for (name, value) in &self.values {
            let problem = match options.entry(name) {
                None => "the pack has no such option".to_owned(),
                Some(entry) if entry.value(&self.values) != value => {
                    format!("`{value}` is not one of {:?}", entry.kind)
                }
                Some(_) => continue,
            };
            return Err(PackError::new(name, problem));
        }
        Ok(())
    }
}

fn main() -> ExitCode {
    let Some(arguments) = Arguments::parse() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match arguments.load() {
        Ok(pack) => {
            print(&pack);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn print(pack: &Pack) {
    println!("\n{}: scene slots", pack.name);
    for (slot, program) in &pack.scene {
        let slot = format!("{slot:?}");
        let outputs = &program.settings.outputs;
        println!("  {slot:20} {} -> {outputs:?}", program.name);
    }

    println!("\nfull-screen programs");
    let passes = [
        &pack.setup,
        &pack.begin,
        &pack.shadowcomp,
        &pack.prepare,
        &pack.deferred,
        &pack.composite,
    ];
    for program in passes.into_iter().flatten().chain(&pack.last) {
        println!("  {:20} {}", program.name, stages(program));
    }

    println!("\ntargets");
    for (target, settings) in &pack.targets {
        let (name, usual) = match target {
            Target::Color(index) => (format!("colortex{index}"), "view size"),
            Target::Shadow(index) => (format!("shadowcolor{index}"), "shadow map size"),
        };
        let size = settings.size.map_or_else(|| usual.to_owned(), extent);
        let clear = if settings.clear { "" } else { ", kept" };
        println!("  {name:20} {} {size}{clear}", settings.format.name());
    }

    println!("\nimages");
    for image in &pack.images {
        println!(
            "  {:20} {} {}, sampled as {}",
            image.name,
            image.format.name(),
            extent(image.size),
            image.sampler
        );
    }

    println!("\nbuffers");
    for (index, buffer) in &pack.buffers {
        println!(
            "  {index:<20} {:?}, {} bytes from a file",
            buffer.object,
            buffer.contents.len()
        );
    }

    println!("\ntextures");
    for bound in &pack.textures {
        let texture = match &*bound.texture {
            TextureOrigin::Pixels(texture) => {
                let [width, height, depth] = texture.size;
                format!("{} {width}x{height}x{depth}", texture.format.name())
            }
            game => format!("{game:?}"),
        };
        println!(
            "  {:20} {:?} {:?}: {texture}",
            bound.sampler, bound.stage, bound.dimension
        );
    }

    println!("\n{} errors", pack.errors.len());
    for error in &pack.errors {
        println!("  {error}");
    }
}

fn stages(program: &FullProgram) -> String {
    let compute = program
        .compute
        .iter()
        .map(|module| format!("compute {} {:?}", module.name, module.groups));
    let draw = program
        .draw
        .iter()
        .map(|_| format!("draw -> {:?}", program.settings.outputs));
    let stages: Vec<String> = compute.chain(draw).collect();
    if stages.is_empty() {
        "flips only".to_owned()
    } else {
        stages.join(", ")
    }
}

fn extent(size: Extent) -> String {
    match size {
        Extent::Fixed([width, height, depth]) => format!("{width}x{height}x{depth}"),
        Extent::Relative([x, y]) => format!("{x} x {y} of the view"),
    }
}
