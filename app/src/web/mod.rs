pub(crate) mod collection;
mod colors;
pub(crate) mod io;
pub(crate) mod mesh;
pub(crate) mod picker;
pub(crate) mod recommendations;
pub(crate) mod settings;
pub(crate) mod shaders;
pub(crate) mod wire;
pub(crate) mod worker;

pub fn run() -> Result<(), String> {
    crate::app::run()
}
