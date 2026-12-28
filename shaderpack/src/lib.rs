//! Loads Iris and OptiFine shader packs and translates their programs to WGSL.
//!
//! This crate never touches the GPU. The app's renderer reads the settings and
//! modules described in `types` and owns every device resource.
//! Web builds share only the scene's [`source::World`] dimension.

#[cfg(not(target_arch = "wasm32"))]
pub mod conditional;
#[cfg(not(target_arch = "wasm32"))]
pub mod directives;
#[cfg(not(target_arch = "wasm32"))]
pub mod expr;
#[cfg(not(target_arch = "wasm32"))]
mod glsl;
#[cfg(not(target_arch = "wasm32"))]
pub mod ids;
#[cfg(not(target_arch = "wasm32"))]
pub mod options;
#[cfg(not(target_arch = "wasm32"))]
pub mod pack;
#[cfg(not(target_arch = "wasm32"))]
pub mod properties;
#[cfg_attr(target_arch = "wasm32", path = "source/world.rs")]
pub mod source;
#[cfg(not(target_arch = "wasm32"))]
pub mod textures;
#[cfg(not(target_arch = "wasm32"))]
pub mod translate;
#[cfg(not(target_arch = "wasm32"))]
pub mod types;
