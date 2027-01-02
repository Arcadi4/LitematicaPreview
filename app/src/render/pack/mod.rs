//! Quad ordering for scene geometry, plus desktop shader pack rendering.

#[cfg(not(target_arch = "wasm32"))]
mod bindings;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod renderer;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod sky;
pub(crate) mod sort;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod targets;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod uniforms;

#[cfg(not(target_arch = "wasm32"))]
use litematica_shaderpack::options::{Host, Os};

/// The Iris feature flags that the renderer implements everywhere.
#[cfg(not(target_arch = "wasm32"))]
const FEATURES: [&str; 9] = [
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

/// What every pack is told about the app.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shader_host() -> Host {
    Host {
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
        features: FEATURES
            .into_iter()
            // Packs use these for voxels, and only Metal can write to 3D images.
            .chain(cfg!(target_os = "macos").then_some("CUSTOM_IMAGES"))
            .map(str::to_owned)
            .collect(),
    }
}
