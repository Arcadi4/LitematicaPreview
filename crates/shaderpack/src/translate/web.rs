use std::cell::RefCell;
use std::sync::Once;

use js_sys::Uint32Array;
use wasm_bindgen::prelude::*;

use super::{Backend, Stage};

// Both the compiler and the viewer keep a copy until the handoff is complete.
const MAX_STAGE_BYTES: usize = 16 << 20;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_namespace = globalThis, js_name = lpCompile)]
    fn compile_glsl(stage: u32, text: &str) -> Result<Uint32Array, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, js_name = lpShaderPanic)]
    fn shader_panic(message: &str);
}

thread_local! {
    static PROGRAM: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Keep the program name available to the hook only during translation.
pub(super) struct Program;

impl Program {
    pub(super) fn enter(name: &str) -> Self {
        PROGRAM.with_borrow_mut(|program| name.clone_into(program));
        Self
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        PROGRAM.with_borrow_mut(String::clear);
    }
}

/// Install only in the shader worker. Save the diagnostic before the wasm
/// trap so the worker can report it instead of just “unreachable”.
pub fn install_worker_panic_hook() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            PROGRAM.with_borrow(|name| {
                if name.is_empty() {
                    shader_panic(&info.to_string());
                } else {
                    shader_panic(&format!("{name}: {info}"));
                }
            });
        }));
    });
}

pub(super) fn compile(stage: Stage, text: &str) -> Result<Vec<u32>, String> {
    if text.len() > MAX_STAGE_BYTES {
        return Err(format!("rewritten GLSL exceeds {MAX_STAGE_BYTES} bytes"));
    }
    if text.contains('\0') {
        return Err("rewritten GLSL contains a NUL byte".to_owned());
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
        return Err(rune_wgsl::WgslError::msg(
            "the browser only supports WebGPU",
        ));
    }
    rune_wgsl::parse_and_validate(wgsl).map(drop)
}
