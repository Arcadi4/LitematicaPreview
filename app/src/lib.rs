#[macro_use]
extern crate litematica_i18n;

mod compositor;
#[cfg(not(target_arch = "wasm32"))]
pub mod desktop;
pub mod formats;
pub mod i18n;
mod modrinth;
pub mod preferences;
pub mod preview_image;
mod region;
pub mod resources;
mod ui;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "web/collection.rs"]
mod web_collection;

#[cfg(not(target_arch = "wasm32"))]
use desktop::app;
#[cfg(not(target_arch = "wasm32"))]
pub use desktop::run;
#[cfg(target_arch = "wasm32")]
use web::app;
#[cfg(target_arch = "wasm32")]
pub use web::app::run;
