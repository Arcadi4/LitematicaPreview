use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use nucleation::meshing::ResourcePackSource;

#[path = "src/pack_archive.rs"]
pub mod pack_archive;

fn block_names(pack: &Path) -> Vec<u8> {
    let file = fs::File::open(pack).expect("open the vanilla pack");
    let mut zip = zip::ZipArchive::new(file).expect("read the vanilla pack");
    let lang = zip
        .by_name("assets/minecraft/lang/en_us.json")
        .expect("find English translations");
    let translations: BTreeMap<String, String> =
        serde_json::from_reader(lang).expect("parse English translations");
    let names: Vec<_> = translations
        .iter()
        .filter_map(|(key, name)| Some((key.strip_prefix("block.minecraft.")?, name)))
        .collect();
    wincode::serialize(&names).expect("encode block names")
}

fn main() {
    let out = std::env::var_os("OUT_DIR").unwrap();
    // Both the browser UI and its mesh worker need translations before their first frame.
    let options = rune_i18n::codegen::Options::new().with_later(false);
    rune_i18n::codegen::generate_with(Path::new("i18n"), Path::new(&out), options)
        .expect("embed the interface translations");
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/pack.zip");
    println!("cargo:rerun-if-changed={}", pack.display());
    fs::write(Path::new(&out).join("block_names.bin"), block_names(&pack))
        .expect("write block names");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        // The browser fetches pack.zip separately after the viewer starts.
        println!("cargo:rerun-if-changed=build.rs");
        let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/icon.png");
        println!("cargo:rerun-if-changed={}", icon.display());
        image::open(icon)
            .expect("load the app icon")
            .resize(112, 112, image::imageops::FilterType::Lanczos3)
            .save(Path::new(&out).join("icon.png"))
            .expect("write the web app icon");
        return;
    }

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
