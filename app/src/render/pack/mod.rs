//! Quad ordering for scene geometry and shader pack rendering.

mod bindings;
pub(crate) mod renderer;
pub(crate) mod sky;
pub(crate) mod sort;
pub(crate) mod targets;
pub(crate) mod uniforms;

use litematica_preview_core::{BlockRule, RenderLayer};
use litematica_shaderpack::ids::{IdMap, Layer};
use litematica_shaderpack::options::{Host, Os};

#[cfg(target_arch = "wasm32")]
pub(crate) use bindings::resource_paths;

pub(crate) fn block_rule(blocks: &IdMap, name: &str, properties: &[(&str, &str)]) -> BlockRule {
    BlockRule {
        id: blocks.block(name, properties).unwrap_or(-1),
        layer: blocks.layer(name, properties).map(|layer| match layer {
            Layer::Solid => RenderLayer::Solid,
            Layer::Cutout => RenderLayer::Cutout,
            Layer::Translucent => RenderLayer::Translucent,
        }),
    }
}

/// The Iris feature flags that the renderer implements everywhere.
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
