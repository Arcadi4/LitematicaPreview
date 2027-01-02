use std::path::{Path, PathBuf};
use std::time::Instant;

use litematica_preview::desktop::preview::{self, MAX_ATLAS_SIDE, PackCache, PreviewRequest};
use litematica_preview::desktop::source::Source;
use litematica_preview_core::PreviewOptions;

const DEFAULT_CHUNK_SIZE: u16 = 32;
const DEFAULT_THREADS: u8 = 4;
const USAGE: &str = "usage: perf-load <fixture> [--loads N] [--chunk N] [--threads N]";

struct Args {
    fixture: PathBuf,
    loads: usize,
    chunk_size: u16,
    threads: u8,
}

struct Metrics {
    load_us: u128,
    decode_us: u128,
    first_batch_us: u128,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("perf-load: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let options = PreviewOptions {
        memory_limit_mb: None,
        chunk_size: Some(args.chunk_size),
        thread_count: Some(args.threads),
        speed_first: true,
    };
    options.validate()?;

    let metrics = if args.loads == 1 {
        let packs = PackCache::default();
        measure(&args.fixture, options, &packs)?
    } else {
        let packs = PackCache::with_base(preview::vanilla_pack()?);
        let mut metrics = None;
        for _ in 0..args.loads {
            metrics = Some(measure(&args.fixture, options, &packs)?);
        }
        metrics.ok_or("--loads must be at least 1")?
    };

    println!("strobe:metric load_us={}", metrics.load_us);
    println!("strobe:metric decode_us={}", metrics.decode_us);
    println!("strobe:metric first_batch_us={}", metrics.first_batch_us);
    Ok(())
}

fn parse_args() -> Result<Args, String> {
    let mut fixture = None;
    let mut loads = 1;
    let mut chunk_size = DEFAULT_CHUNK_SIZE;
    let mut threads = DEFAULT_THREADS;
    let mut args = std::env::args_os().skip(1);

    while let Some(argument) = args.next() {
        let name = argument.to_string_lossy();
        match name.as_ref() {
            "--loads" => loads = value(&mut args, "--loads")?,
            "--chunk" => chunk_size = value(&mut args, "--chunk")?,
            "--threads" => threads = value(&mut args, "--threads")?,
            _ if name.starts_with('-') => return Err(format!("unknown option {name}. {USAGE}")),
            _ if fixture.is_some() => return Err(format!("one fixture only. {USAGE}")),
            _ => fixture = Some(PathBuf::from(argument)),
        }
    }

    Ok(Args {
        fixture: fixture.ok_or(USAGE)?,
        loads,
        chunk_size,
        threads,
    })
}

fn value<T: std::str::FromStr>(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
    flag: &str,
) -> Result<T, String> {
    let value = args
        .next()
        .ok_or_else(|| format!("{flag} needs a value. {USAGE}"))?;
    value
        .to_string_lossy()
        .parse()
        .map_err(|_| format!("{flag} has an invalid value. {USAGE}"))
}

fn measure(fixture: &Path, options: PreviewOptions, packs: &PackCache) -> Result<Metrics, String> {
    let source = Source::File(fixture.to_owned());
    let start = Instant::now();
    let mut decode_at = None;
    let mut first_batch_at = None;

    let _metadata = preview::decode(
        PreviewRequest {
            source: &source,
            layers: &[],
            options,
            limits: preview::decode_limits(),
            max_texture_side: MAX_ATLAS_SIDE,
            solid: false,
            rules: None,
        },
        packs,
        || Ok(()),
        |_, _| {
            decode_at = Some(start.elapsed());
            Ok(())
        },
        |_, _| Ok(()),
        |_| {
            if first_batch_at.is_none() {
                first_batch_at = Some(start.elapsed());
            }
            Ok(())
        },
        |_, _, _| {},
    )?;

    let load_us = start.elapsed().as_micros();
    let decode_us = decode_at.map_or(load_us, |at| at.as_micros());
    let first_batch_us = first_batch_at
        .ok_or_else(|| format!("{} produced no mesh batch", fixture.display()))?
        .as_micros();

    Ok(Metrics {
        load_us,
        decode_us,
        first_batch_us,
    })
}
