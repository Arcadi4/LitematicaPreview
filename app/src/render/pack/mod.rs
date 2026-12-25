//! Draws a scene with a shader pack instead of the built-in lighting.

mod bindings;
pub(crate) mod renderer;
pub(crate) mod sky;
pub(crate) mod sort;
pub(crate) mod targets;
pub(crate) mod uniforms;

use litematica_shaderpack::options::{Host, Os};

/// The Iris feature flags that the renderer implements.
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

/// What every pack is told about the app.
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
        features: FEATURES.map(str::to_owned).to_vec(),
    }
}
