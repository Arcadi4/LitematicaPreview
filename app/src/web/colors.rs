//! Flat block colors for the first mesh, before the resource pack arrives.

use nucleation::blockpedia;
use nucleation::meshing::{MeshError, ResourcePackSource};

const CUBE: &str = r##"{
    "elements": [{"from": [0, 0, 0], "to": [16, 16, 16], "faces": {
        "down":  {"texture": "#all", "cullface": "down"},
        "up":    {"texture": "#all", "cullface": "up"},
        "north": {"texture": "#all", "cullface": "north"},
        "south": {"texture": "#all", "cullface": "south"},
        "west":  {"texture": "#all", "cullface": "west"},
        "east":  {"texture": "#all", "cullface": "east"}
    }}]
}"##;

pub(crate) fn pack() -> Result<ResourcePackSource, String> {
    let mut pack = ResourcePackSource::from_resource_pack(Default::default());
    add_blocks(&mut pack).map_err(|error| error.to_string())?;
    Ok(pack)
}

fn add_blocks(pack: &mut ResourcePackSource) -> Result<(), MeshError> {
    pack.add_model_json("block/cube_all", CUBE)?;
    for block in blockpedia::all_blocks() {
        let Some(color) = block.extras.color else {
            continue;
        };
        let [r, g, b] = color.rgb;
        let name = block.id.strip_prefix("minecraft:").unwrap_or(block.id);
        if name == "light" {
            continue;
        }
        // The mesher generates liquid surfaces directly, including waterlogged blocks.
        if matches!(name, "water" | "lava") {
            for kind in ["still", "flow"] {
                pack.add_texture(&format!("block/{name}_{kind}"), 1, 1, vec![r, g, b, 255])?;
            }
            continue;
        }

        // Blocks with the same measured RGB share one model and one atlas texel.
        let tile = format!("block/{r:02x}{g:02x}{b:02x}");
        if pack.pack().get_model(&tile).is_none() {
            let model = format!(r#"{{"parent":"block/cube_all","textures":{{"all":"{tile}"}}}}"#);
            pack.add_model_json(&tile, &model)?;
            pack.add_texture(&tile, 1, 1, vec![r, g, b, 255])?;
        }
        let state = format!(r#"{{"variants":{{"":{{"model":"{tile}"}}}}}}"#);
        pack.add_blockstate_json(block.id, &state)?;
    }
    Ok(())
}
