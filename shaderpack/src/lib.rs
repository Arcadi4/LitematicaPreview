//! Loads Iris and OptiFine shader packs and translates their programs to WGSL.
//!
//! This crate never touches the GPU. The app's renderer reads the settings and
//! modules described in [`types`] and owns every device resource.

pub mod conditional;
pub mod directives;
pub mod expr;
mod glsl;
pub mod ids;
pub mod options;
pub mod pack;
pub mod properties;
pub mod source;
pub mod textures;
pub mod translate;
pub mod types;
