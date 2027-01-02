use std::{fs, path::Path};

use anyhow::Result;

use super::npm::Package;

const COMPILER: Package = Package {
    name: "glslang-wasm",
    tarball: "glslang-wasm-1.2.2.tgz",
    integrity: "sha512-gyZsZhd3T2r8sx6TqcDWJpQo2S1o3EnIW38HzVG31mN4A9NAVAOFqcPBjLGyggb+x8nvAjE0Iu8190z5K7GEwg==",
    offline: "LP_GLSLANG_DIR",
    cache: "glslang",
};

pub(super) fn package(target: &Path, assets: &Path) -> Result<(String, u64)> {
    let bundle = assets.join("compiler");
    COMPILER.extract(
        target,
        &bundle,
        &[
            "package/dist/glslang.js",
            "package/dist/glslang.wasm",
            "package/LICENSE",
            "package/LICENSE-emscripten",
            "package/LICENSE-glslang",
            "package/LICENSE-musl",
            "package/LICENSE-spirv-cross",
        ],
    )?;
    let dist = bundle.join("dist");
    for name in ["glslang.js", "glslang.wasm"] {
        fs::rename(dist.join(name), bundle.join(name))?;
    }
    fs::remove_dir(dist)?;
    let bytes = fs::metadata(bundle.join("glslang.wasm"))?.len();
    Ok((super::version_assets(&bundle)?, bytes))
}
