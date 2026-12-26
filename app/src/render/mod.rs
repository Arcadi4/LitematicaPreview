// Reusable GPU scene rendering, capture, and bounded per-session upload staging.
pub mod camera;
pub mod capture;
pub mod context;
pub(crate) mod daylight;
pub mod math;
pub(crate) mod pack;
pub mod pipelines;
pub mod scene;
pub(crate) mod sun;
pub mod upload;

use rune::wgpu;

/// Compiles `wgsl`. Rune installs its WGSL compiler for a windowed app only, while exports,
/// thumbnails, benchmarks and tests also draw without a window.
pub(crate) fn shader(device: &wgpu::Device, label: &str, wgsl: &str) -> wgpu::ShaderModule {
    wgpu::register_wgsl_compiler();
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    })
}
