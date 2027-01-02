// Reusable GPU scene rendering, capture, and bounded per-session upload staging.
pub mod camera;
pub mod capture;
pub mod context;
pub(crate) mod daylight;
pub mod math;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod pack;
pub mod pipelines;
pub mod scene;
pub(crate) mod sun;
pub mod upload;

use rune::wgpu;

// Browser GPU handles stay on the JavaScript thread.
#[cfg(target_arch = "wasm32")]
use std::rc::Rc as Shared;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc as Shared;

/// WebGPU accepts WGSL directly. Native headless exports and thumbnails need
/// the same compiler Rune installs for a windowed app.
pub(crate) fn shader(device: &wgpu::Device, label: &str, wgsl: &str) -> wgpu::ShaderModule {
    #[cfg(not(target_arch = "wasm32"))]
    wgpu::register_wgsl_compiler();
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    })
}
