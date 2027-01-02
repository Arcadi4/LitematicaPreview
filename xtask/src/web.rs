mod compiler;
mod npm;

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{BufRead, BufReader},
    num::NonZeroU16,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

const TARGET: &str = "wasm32-unknown-unknown";
const MAX_ASSET_BYTES: u64 = 25 * 1024 * 1024;
const USAGE: &str = "\
usage: cargo xtask dev-web [--port PORT]   Build and serve on 127.0.0.1:8080 (requires Python 3)
       cargo xtask package-web             Build static assets in target/web

Builds require the wasm32-unknown-unknown target and wasm-bindgen-cli matching Cargo.lock.
The first build downloads glslang-wasm, zip.js and streamarchive from npm with curl.
All builds require tar. For offline builds, set LP_GLSLANG_DIR to a directory containing
glslang-wasm-1.2.2.tgz and LP_ARCHIVE_DIR to one with zip.js-2.39.0.tgz and streamarchive-0.2.0.tgz.";

fn help(args: &[OsString]) -> bool {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return true;
    }
    false
}

pub(crate) fn dev(args: &[OsString]) -> Result<()> {
    if help(args) {
        return Ok(());
    }
    let port = match args {
        [] => 8080,
        [flag, port] if flag == "--port" => port
            .to_string_lossy()
            .parse::<NonZeroU16>()
            .context("--port must be between 1 and 65535")?
            .get(),
        _ => bail!(USAGE),
    };
    let output = build()?;
    println!("Serving http://127.0.0.1:{port}/ (Ctrl+C to stop)");
    run(Command::new(if cfg!(windows) { "python" } else { "python3" })
        .current_dir(output)
        .arg("-c")
        .arg(
            "import sys
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
SimpleHTTPRequestHandler.extensions_map.update({'.wasm': 'application/wasm', '.js': 'text/javascript'})
ThreadingHTTPServer(('127.0.0.1', int(sys.argv[1])), SimpleHTTPRequestHandler).serve_forever()",
        )
        .arg(port.to_string()))
}

pub(crate) fn package(args: &[OsString]) -> Result<()> {
    if help(args) {
        return Ok(());
    }
    ensure!(args.is_empty(), USAGE);
    build()?;
    Ok(())
}

fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("Running {}", command.get_program().to_string_lossy()))?;
    ensure!(status.success(), "{command:?} failed with {status}");
    Ok(())
}

fn cargo_command(root: &Path, subcommand: &str) -> Result<Command> {
    let mut cargo = Command::new("cargo");
    cargo.current_dir(root).arg(subcommand);
    if let Some(path) = env::var_os("LP_CORE_PATH").filter(|path| !path.is_empty()) {
        let path = path.to_str().context("LP_CORE_PATH must be UTF-8")?;
        let quoted = toml::Value::String(path.into());
        cargo.arg("--config").arg(format!(
            "patch.crates-io.litematica-preview-core.path={quoted}"
        ));
    } else {
        cargo.arg("--locked");
    }
    Ok(cargo)
}

fn compile(root: &Path) -> Result<PathBuf> {
    run(cargo_command(root, "build")?
        .env("CARGO_PROFILE_RELEASE_OPT_LEVEL", "z")
        .env("CARGO_PROFILE_RELEASE_LTO", "fat")
        .env("CARGO_PROFILE_RELEASE_STRIP", "debuginfo")
        .env("CARGO_PROFILE_RELEASE_PANIC", "abort")
        .args([
            "--release",
            "-p",
            "litematica-preview",
            "--bin",
            "LitematicaPreview",
            "--target",
            TARGET,
        ]))?;
    let target = env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
    Ok(root
        .join(target)
        .join(TARGET)
        .join("release/LitematicaPreview.wasm"))
}

fn copy_rune_assets(root: &Path, bundle: &Path) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Metadata {
        packages: Vec<Package>,
    }

    #[derive(serde::Deserialize)]
    struct Package {
        name: String,
        manifest_path: PathBuf,
    }

    let output = cargo_command(root, "metadata")?
        .args(["--format-version", "1", "--filter-platform", TARGET])
        .stderr(std::process::Stdio::inherit())
        .output()
        .context("Running cargo metadata")?;
    ensure!(output.status.success(), "cargo metadata failed");
    let metadata: Metadata = serde_json::from_slice(&output.stdout)?;
    let mut packages = metadata
        .packages
        .iter()
        .filter(|package| package.name == "rune-text-fonts");
    let package = packages
        .next()
        .context("Missing rune-text-fonts in cargo metadata")?;
    ensure!(
        packages.next().is_none(),
        "Multiple rune-text-fonts packages in cargo metadata"
    );
    let assets = package.manifest_path.with_file_name("assets");
    // Rune embeds subsets for the first frame, then fetches the full web faces beside viewer.js.
    let web = assets.join("web");
    for (dir, name) in [
        (&web, "Inter-Regular.ttf"),
        (&web, "Inter-Medium.ttf"),
        (&web, "Inter-SemiBold.ttf"),
        (&assets, "Inter-LICENSE.txt"),
    ] {
        let source = dir.join(name);
        fs::copy(&source, bundle.join(name))
            .with_context(|| format!("Copying {}", source.display()))?;
    }
    // Use the same pinned Rune checkout for the pre-WASM material and the application.
    let rune = assets
        .ancestors()
        .nth(3)
        .context("Missing Rune workspace")?;
    let shaders = rune.join("crates/rune-fx/src/shaders");
    let mut material = File::create(bundle.join("emblem.wgsl"))?;
    for part in ["clip.wgsl", "common.wgsl", "fill.wgsl"] {
        std::io::copy(&mut File::open(shaders.join(part))?, &mut material)?;
    }
    std::io::copy(
        &mut File::open(root.join("packaging/web/emblem.wgsl"))?,
        &mut material,
    )?;
    fs::copy(rune.join("LICENSE"), bundle.join("Rune-LICENSE.txt"))?;
    Ok(())
}

fn package_archives(target: &Path, templates: &Path, bundle: &Path) -> Result<()> {
    let dir = bundle.join("archive");
    npm::Package {
        name: "@zip.js/zip.js",
        tarball: "zip.js-2.39.0.tgz",
        integrity: "sha512-tcgVtPLoZRVNPQJO+K8/123x2Kbx62/AaqLlS/r765jthiwMwflrQNMykvXNGZ1aYhOmdepGi189yAfqGXt0Gw==",
        offline: "LP_ARCHIVE_DIR",
        cache: "archive",
    }
    .extract(
        target,
        &dir.join("zip"),
        &["package/index-native.min.js", "package/LICENSE"],
    )?;
    npm::Package {
        name: "streamarchive",
        tarball: "streamarchive-0.2.0.tgz",
        integrity: "sha512-k+/Yt36bAavcI7aGhNcamAmKBKWz4Ic9uqEep1lAjM7QjsqlHIY/Iw8wOy/X8F8shZLe5t/1zUpMVbVJhXWVIQ==",
        offline: "LP_ARCHIVE_DIR",
        cache: "archive",
    }
    .extract(
        target,
        &dir,
        &[
            "package/lib/wasm/streamarchive.js",
            "package/lib/wasm/streamarchive.wasm",
            "package/LICENSE",
            "package/THIRD-PARTY-LICENSES.md",
        ],
    )?;
    for name in ["archive.js", "archive-worker.js"] {
        fs::copy(templates.join(name), dir.join(name))?;
    }
    Ok(())
}

fn build() -> Result<PathBuf> {
    let root = crate::root();
    let wasm = compile(&root)?;
    let target = root.join("target");
    fs::create_dir_all(&target)?;
    let staging = tempfile::tempdir_in(&target)?;
    let assets = staging.path().join("assets");
    let bundle = assets.join("viewer");
    run(Command::new("wasm-bindgen")
        .args([
            "--target",
            "web",
            "--out-name",
            "viewer",
            "--no-typescript",
            "--remove-name-section",
            "--out-dir",
        ])
        .arg(&bundle)
        .arg(wasm))
    .context("Install wasm-bindgen-cli matching the wasm-bindgen version in Cargo.lock")?;
    copy_rune_assets(&root, &bundle)?;
    for (source, name) in [
        ("LICENSE", "LitematicaPreview-LICENSE.txt"),
        ("app/icons/LICENSE", "Fluent-Icons-LICENSE.txt"),
        ("app/fonts/OFL.txt", "NotoSansSC-OFL.txt"),
    ] {
        fs::copy(root.join(source), bundle.join(name))?;
    }
    fs::copy(root.join("assets/app.ico"), bundle.join("app.ico"))?;
    let wasm_bytes = fs::metadata(bundle.join("viewer_bg.wasm"))?.len();

    let templates = root.join("packaging/web");
    package_archives(&target, &templates, &bundle)?;
    fs::copy(templates.join("emblem.js"), bundle.join("emblem.js"))?;
    fs::copy(templates.join("download.js"), bundle.join("download.js"))?;
    let bytes = fs::copy(root.join("assets/pack.zip"), bundle.join("pack.zip"))?;
    let worker = fs::read_to_string(templates.join("worker.js"))?;
    fs::write(
        bundle.join("worker.js"),
        worker.replace("__PACK_ZIP_BYTES__", &bytes.to_string()),
    )?;
    let (compiler_hash, compiler_bytes) = compiler::package(&target, &assets)?;
    let shader_worker = fs::read_to_string(templates.join("shader-worker.js"))?;
    fs::write(
        bundle.join("shader-worker.js"),
        shader_worker
            .replace("__COMPILER_HASH__", &compiler_hash)
            .replace("__COMPILER_BYTES__", &compiler_bytes.to_string()),
    )?;

    // Keep wasm-bindgen's relative imports, worker URLs and pack fetch in one immutable directory.
    let version = version_assets(&bundle)?;
    let index = fs::read_to_string(templates.join("index.html"))?;
    fs::write(
        staging.path().join("index.html"),
        index
            .replace("__ASSET_HASH__", &version)
            .replace("__WASM_BYTES__", &wasm_bytes.to_string()),
    )?;
    fs::write(
        staging.path().join("_headers"),
        fs::read_to_string(templates.join("_headers"))?
            .replace("__ASSET_HASH__", &version)
            .replace("__COMPILER_HASH__", &compiler_hash),
    )?;

    let output = target.join("web");
    if output.exists() {
        fs::remove_dir_all(&output)?;
    }
    fs::rename(staging.path(), &output)?;
    println!("Web package: {} (assets/{version})", output.display());
    Ok(output)
}

fn version_assets(bundle: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    hash_assets(bundle, bundle, &mut hash)?;
    let version = URL_SAFE_NO_PAD.encode(hash.finalize());
    fs::rename(bundle, bundle.with_file_name(&version))?;
    Ok(version)
}

fn hash_assets(root: &Path, dir: &Path, hash: &mut Sha256) -> Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_cached_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            hash_assets(root, &path, hash)?;
            continue;
        }
        let size = entry.metadata()?.len();
        ensure!(
            size <= MAX_ASSET_BYTES,
            "{} exceeds the Cloudflare Workers 25 MiB asset limit ({size} bytes)",
            path.display()
        );
        hash.update(path.strip_prefix(root)?.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(size.to_le_bytes());
        hash_file(&path, hash)?;
    }
    Ok(())
}

fn hash_file(path: &Path, hash: &mut impl Digest) -> Result<()> {
    let mut file = BufReader::new(File::open(path)?);
    loop {
        let bytes = file.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        hash.update(bytes);
        let len = bytes.len();
        file.consume(len);
    }
    Ok(())
}
