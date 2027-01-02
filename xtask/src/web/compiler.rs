use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};

const TARBALL: &str = "glslang-wasm-1.2.2.tgz";
const INTEGRITY: &str = "sha512-gyZsZhd3T2r8sx6TqcDWJpQo2S1o3EnIW38HzVG31mN4A9NAVAOFqcPBjLGyggb+x8nvAjE0Iu8190z5K7GEwg==";

pub(super) fn package(target: &Path, assets: &Path) -> Result<(String, u64)> {
    let archive = verified_archive(target)?;
    let bundle = assets.join("compiler");
    fs::create_dir(&bundle)?;
    for (strip, members) in [
        (
            "--strip-components=2",
            &["package/dist/glslang.js", "package/dist/glslang.wasm"][..],
        ),
        (
            "--strip-components=1",
            &[
                "package/LICENSE",
                "package/LICENSE-emscripten",
                "package/LICENSE-glslang",
                "package/LICENSE-musl",
                "package/LICENSE-spirv-cross",
            ][..],
        ),
    ] {
        super::run(
            Command::new("tar")
                .arg("-xzf")
                .arg(&archive)
                .arg(strip)
                .arg("-C")
                .arg(&bundle)
                .args(members),
        )
        .context("Extracting glslang-wasm requires tar")?;
    }
    let bytes = fs::metadata(bundle.join("glslang.wasm"))?.len();
    Ok((super::version_assets(&bundle)?, bytes))
}

fn verified_archive(target: &Path) -> Result<PathBuf> {
    if let Some(dir) = env::var_os("LP_GLSLANG_DIR").filter(|dir| !dir.is_empty()) {
        let archive = PathBuf::from(dir).join(TARBALL);
        ensure!(
            matches_integrity(&archive)?,
            "{} does not match {INTEGRITY}",
            archive.display()
        );
        return Ok(archive);
    }

    let cache = target.join("glslang");
    let archive = cache.join(TARBALL);
    if archive.try_exists()? && matches_integrity(&archive)? {
        return Ok(archive);
    }

    fs::create_dir_all(&cache)?;
    let partial = tempfile::NamedTempFile::new_in(&cache)?.into_temp_path();
    let url = format!("https://registry.npmjs.org/glslang-wasm/-/{TARBALL}");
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
            .arg(&partial)
            .arg(&url),
    )
    .context("Downloading glslang requires curl or a local copy in LP_GLSLANG_DIR")?;
    ensure!(
        matches_integrity(&partial)?,
        "{url} does not match {INTEGRITY}"
    );
    partial.persist(&archive).context("Caching glslang-wasm")?;
    Ok(archive)
}

fn matches_integrity(path: &Path) -> Result<bool> {
    let size = fs::metadata(path)
        .with_context(|| format!("Reading {}", path.display()))?
        .len();
    if size > super::MAX_ASSET_BYTES {
        return Ok(false);
    }
    let mut hash = Sha512::new();
    super::hash_file(path, &mut hash)?;
    let mut integrity = String::with_capacity(INTEGRITY.len());
    integrity.push_str("sha512-");
    STANDARD.encode_string(hash.finalize(), &mut integrity);
    Ok(integrity == INTEGRITY)
}
