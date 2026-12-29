use std::sync::{Once, RwLock};

use glslang::{
    Compiler, CompilerOptions, Shader, ShaderInput, ShaderSource, ShaderStage, SourceLanguage,
    SpirvVersion, Target, VulkanVersion,
};

use super::{Backend, Stage, excerpt};

/// Held while glslang runs. Exiting the process destroys tables that glslang reads while other
/// threads still run, so the exit waits for this lock and then keeps it.
static GLSLANG: RwLock<()> = RwLock::new(());
static EXIT_HANDLER: Once = Once::new();

extern "C" fn stop_glslang() {
    std::mem::forget(GLSLANG.write());
}

pub(super) fn compile(stage: Stage, text: &str) -> Result<Vec<u32>, String> {
    let _running = GLSLANG.read();
    let compiler = Compiler::acquire().ok_or("glslang did not start")?;
    // SAFETY: the handler is safe to run at any time and does not unwind.
    EXIT_HANDLER.call_once(|| unsafe {
        libc::atexit(stop_glslang);
    });
    let source = ShaderSource::from(text);
    let options = CompilerOptions {
        source_language: SourceLanguage::GLSL,
        target: Target::Vulkan {
            version: VulkanVersion::Vulkan1_1,
            spirv_version: SpirvVersion::SPIRV1_3,
        },
        version_profile: None,
        ..Default::default()
    };
    let stage = match stage {
        Stage::Vertex => ShaderStage::Vertex,
        Stage::Fragment => ShaderStage::Fragment,
        Stage::Compute => ShaderStage::Compute,
    };
    let input = ShaderInput::new(&source, stage, &options, None, None)
        .map_err(|error| error.to_string())?;
    Shader::new(compiler, input)
        .parse()
        .and_then(|shader| shader.compile())
        .map_err(|error| error.to_string())
}

pub(super) fn validate(backend: Backend, wgsl: &str) -> Result<(), String> {
    match backend {
        Backend::Msl => rune_wgsl::compile_to_msl(wgsl, &Default::default()).map(drop),
        Backend::Hlsl => rune_wgsl::compile_to_hlsl(wgsl, &Default::default()).map(drop),
        Backend::Spirv => rune_wgsl::compile_to_spv(wgsl, &Default::default()).map(drop),
    }
    .map_err(|error| match error.span {
        Some(span) if span.line > 0 => {
            let code = excerpt(wgsl, span.line as usize - 1);
            format!("{} [WGSL line {}: {code}]", error.message, span.line)
        }
        _ => error.message,
    })
}
