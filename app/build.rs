use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use lz4_flex::block::compress_prepend_size;
use nucleation::meshing::ResourcePackSource;
use schematic_mesher::resource_pack::{BlockstateDefinition, ResourcePack};

#[path = "src/preview/vanilla.rs"]
mod vanilla;
use vanilla::{Definition, Namespace, Texture};

fn main() {
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/pack.zip");
    println!("cargo:rerun-if-changed={}", pack.display());
    let out = std::env::var_os("OUT_DIR").unwrap();
    let mut source = ResourcePackSource::from_file(pack).expect("load the vanilla pack");
    let pack = source.pack_mut();
    let names: Vec<_> = pack.namespaces().into_iter().map(str::to_owned).collect();
    let archive: Vec<_> = names.into_iter().map(|name| encode(pack, name)).collect();
    let file = File::create(Path::new(&out).join("vanilla.bin")).unwrap();
    let mut writer = BufWriter::new(file);
    bincode::serialize_into(&mut writer, &archive).unwrap();
    writer.flush().unwrap();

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

fn encode(pack: &mut ResourcePack, name: String) -> Namespace<Vec<u8>> {
    let models = pack.models.remove(&name).unwrap_or_default();
    let states = pack.blockstates.remove(&name).unwrap_or_default();
    let mut entries: Vec<_> = models
        .into_iter()
        .map(|(path, model)| (path, Definition::Model(model)))
        .chain(states.into_iter().map(|(path, state)| {
            let definition = match state {
                BlockstateDefinition::Variants(variants) => Definition::Variants(variants),
                BlockstateDefinition::Multipart(cases) => Definition::Multipart(cases),
            };
            (path, definition)
        }))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let definitions = entries
        .chunks(64)
        .map(|chunk| {
            // Canonicalize nested hash maps so their random seeds never affect the binary.
            let mut value = serde_json::to_value(chunk).unwrap();
            value.sort_all_objects();
            compress_prepend_size(&serde_json::to_vec(&value).unwrap())
        })
        .collect();
    let mut textures: Vec<_> = pack
        .textures
        .remove(&name)
        .unwrap_or_default()
        .into_iter()
        .map(|(path, texture)| Texture {
            path,
            width: texture.width,
            height: texture.height,
            is_animated: texture.is_animated,
            frame_count: texture.frame_count,
            animation: texture.animation.map(Into::into),
            pixels: compress_prepend_size(&texture.pixels),
        })
        .collect();
    textures.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Namespace {
        name,
        definitions,
        textures,
    }
}
