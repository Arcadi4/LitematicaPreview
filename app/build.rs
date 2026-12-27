use std::fs;
use std::path::Path;

use nucleation::meshing::ResourcePackSource;

#[path = "src/pack_archive.rs"]
pub mod pack_archive;

fn main() {
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/pack.zip");
    println!("cargo:rerun-if-changed={}", pack.display());
    let out = std::env::var_os("OUT_DIR").unwrap();
    let source = ResourcePackSource::from_file(pack).expect("load the vanilla pack");
    let bytes = pack_archive::encode(source.pack()).expect("encode the vanilla pack");
    fs::write(Path::new(&out).join("vanilla.bin"), bytes).expect("write the vanilla pack");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/app.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let icon = icon.to_string_lossy().replace('\\', "/");
    winresource::WindowsResource::new()
        .set("FileDescription", "Litematica Preview")
        .set("ProductName", "Litematica Preview")
        .set_icon(&icon)
        .compile()
        .expect("embed the app icon");
}
