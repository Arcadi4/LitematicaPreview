use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

const RELEASE: &str = "glslang-web-e1b562a-1";
const DOWNLOAD: &str = "https://github.com/Arcadi4/LitematicaPreview/releases/download";
const CHECKSUMS: &str = include_str!("../../../packaging/glslang/SHA256SUMS");

pub(super) fn package(target: &Path, assets: &Path) -> Result<(String, u64)> {
    let local = env::var_os("LP_GLSLANG_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let cache = target.join(RELEASE);
    let bundle = assets.join("compiler");
    fs::create_dir(&bundle)?;
    for name in ["glslang.js", "glslang.wasm", "LICENSE"] {
        let expected = CHECKSUMS
            .lines()
            .filter_map(|line| line.split_once("  "))
            .find_map(|(digest, file)| (file == name).then_some(digest))
            .with_context(|| format!("Missing {name} in packaging/glslang/SHA256SUMS"))?;
        let source = local.as_ref().unwrap_or(&cache).join(name);
        let destination = bundle.join(name);
        if local.is_some() || source.try_exists()? {
            fs::copy(&source, &destination)
                .with_context(|| format!("Copying {}", source.display()))?;
            let actual = sha256(&destination)?;
            if actual == expected {
                continue;
            }
            ensure!(
                local.is_none(),
                "{} has SHA256 {actual}, expected {expected}",
                source.display()
            );
            fs::remove_file(&destination)?;
        }
        download(name, &destination, expected)?;
        fs::create_dir_all(&cache)?;
        let partial = tempfile::NamedTempFile::new_in(&cache)?.into_temp_path();
        fs::copy(&destination, &partial)?;
        partial.persist(&source).context("Caching glslang asset")?;
    }
    let bytes = fs::metadata(bundle.join("glslang.wasm"))?.len();
    Ok((super::version_assets(&bundle)?, bytes))
}

fn download(name: &str, destination: &Path, expected: &str) -> Result<()> {
    let url = format!("{DOWNLOAD}/{RELEASE}/{name}");
    println!("Downloading {url}");
    super::run(
        Command::new("curl")
            .args([
                "--fail",
                "--location",
                "--silent",
                "--show-error",
                "--retry",
                "3",
                "--connect-timeout",
                "30",
                "--max-filesize",
            ])
            .arg(super::MAX_ASSET_BYTES.to_string())
            .arg("--output")
            .arg(destination)
            .arg(&url),
    )
    .context("Downloading glslang requires curl or a local copy in LP_GLSLANG_DIR")?;
    let actual = sha256(destination)?;
    ensure!(
        actual == expected,
        "{url} has SHA256 {actual}, expected {expected}"
    );
    Ok(())
}

fn sha256(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    super::hash_file(path, &mut hash)?;
    let mut digest = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(digest, "{byte:02x}")?;
    }
    Ok(digest)
}
