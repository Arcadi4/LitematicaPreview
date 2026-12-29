use js_sys::Uint32Array;
use wasm_bindgen::prelude::*;

use super::{Backend, Stage};

// Both the compiler and the viewer keep a copy until the handoff is complete.
const MAX_STAGE_BYTES: usize = 16 << 20;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_namespace = globalThis, js_name = lpCompile)]
    fn compile_glsl(stage: u32, text: &str) -> Result<Uint32Array, JsValue>;
}

pub(super) fn compile(stage: Stage, text: &str) -> Result<Vec<u32>, String> {
    if text.len() > MAX_STAGE_BYTES {
        return Err(format!("rewritten GLSL exceeds {MAX_STAGE_BYTES} bytes"));
    }
    let stage = match stage {
        Stage::Vertex => 0,
        Stage::Fragment => 1,
        Stage::Compute => 2,
    };
    let words = compile_glsl(stage, text).map_err(|error| {
        if let Some(error) = error.dyn_ref::<js_sys::Error>() {
            String::from(error.message())
        } else {
            error.as_string().unwrap_or_else(|| format!("{error:?}"))
        }
    })?;
    if words.byte_length() as usize > MAX_STAGE_BYTES {
        return Err(format!("SPIR-V exceeds {MAX_STAGE_BYTES} bytes"));
    }
    Ok(words.to_vec())
}

pub(super) fn validate(backend: Backend, wgsl: &str) -> Result<(), rune_wgsl::WgslError> {
    if backend != Backend::WebGpu {
        return Err(rune_wgsl::WgslError::msg("the browser only supports WebGPU"));
    }
    rune_wgsl::parse_and_validate(wgsl).map(drop)
}
