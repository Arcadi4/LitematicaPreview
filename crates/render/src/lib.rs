//! GPU scene rendering, capture, and bounded per-session upload staging.

#[macro_use]
extern crate litematica_i18n;

pub mod camera;
pub mod capture;
pub mod context;
pub mod daylight;
pub mod math;
pub mod pack;
pub mod pipelines;
pub mod scene;
pub mod settings;
pub mod sun;
pub mod terrain;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod upload;

use rune::wgpu;

// Browser GPU handles stay on the JavaScript thread.
#[cfg(target_arch = "wasm32")]
use std::rc::Rc as Shared;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc as Shared;

/// WebGPU accepts WGSL directly. Native headless exports and thumbnails need
/// the same compiler Rune installs for a windowed app.
pub fn shader(device: &wgpu::Device, label: &str, wgsl: &str) -> wgpu::ShaderModule {
    #[cfg(not(target_arch = "wasm32"))]
    wgpu::register_wgsl_compiler();
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    })
}
