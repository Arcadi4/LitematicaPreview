#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    if let Err(error) = litematica_preview::run() {
        eprintln!("Litematica Preview: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {
    // wasm-bindgen also calls main when the mesh worker imports this binary.
    if web_sys::window().is_some()
        && let Err(error) = litematica_preview::run()
    {
        wasm_bindgen::throw_str(&error);
    }
}
