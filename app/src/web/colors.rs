//! Flat colors for the first mesh, before the resource pack arrives.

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
    add_entities(&mut pack).map_err(|error| error.to_string())?;
    Ok(pack)
}

fn flat(pack: &mut ResourcePackSource, path: &str, [r, g, b]: [u8; 3]) -> Result<(), MeshError> {
    pack.add_texture(path, 1, 1, vec![r, g, b, 255])
}

fn add_blocks(pack: &mut ResourcePackSource) -> Result<(), MeshError> {
    pack.add_model_json("block/cube_all", CUBE)?;
    pack.add_model_json("block/entity", r#"{"parent":"builtin/entity"}"#)?;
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
                flat(pack, &format!("block/{name}_{kind}"), color.rgb)?;
            }
            continue;
        }
        // The mesher adds these models on top of the blockstate. A cube would hide them.
        if block_entity(pack, name, color.rgb)? {
            pack.add_blockstate_json(block.id, r#"{"variants":{"":{"model":"block/entity"}}}"#)?;
            continue;
        }

        // Blocks with the same measured RGB share one model and one atlas texel.
        let tile = format!("block/{r:02x}{g:02x}{b:02x}");
        if pack.pack().get_model(&tile).is_none() {
            let model = format!(r#"{{"parent":"block/cube_all","textures":{{"all":"{tile}"}}}}"#);
            pack.add_model_json(&tile, &model)?;
            flat(pack, &tile, color.rgb)?;
        }
        let state = format!(r#"{{"variants":{{"":{{"model":"{tile}"}}}}}}"#);
        pack.add_blockstate_json(block.id, &state)?;
    }
    Ok(())
}

fn block_entity(
    pack: &mut ResourcePackSource,
    name: &str,
    rgb: [u8; 3],
) -> Result<bool, MeshError> {
    if let Some(dye) = name.strip_suffix("_bed") {
        flat(pack, &format!("entity/bed/{dye}"), rgb)?;
    } else if let Some(dye) = name.strip_suffix("_shulker_box") {
        flat(pack, &format!("entity/shulker/shulker_{dye}"), rgb)?;
    } else if name.ends_with("_wall_sign") || name.ends_with("_wall_hanging_sign") {
        // Wall signs use the standing or hanging sign's texture.
        return Ok(true);
    } else if let Some(wood) = name.strip_suffix("_hanging_sign") {
        flat(pack, &format!("entity/signs/hanging/{wood}"), rgb)?;
    } else if let Some(wood) = name.strip_suffix("_sign") {
        flat(pack, &format!("entity/signs/{wood}"), rgb)?;
    } else if matches!(name, "chest" | "trapped_chest") {
        let kind = if name == "chest" { "normal" } else { "trapped" };
        for side in ["", "_left", "_right"] {
            flat(pack, &format!("entity/chest/{kind}{side}"), rgb)?;
        }
    } else {
        match name {
            "ender_chest" => flat(pack, "entity/chest/ender", rgb)?,
            "bell" => flat(pack, "entity/bell/bell_body", rgb)?,
            "shulker_box" => flat(pack, "entity/shulker/shulker", rgb)?,
            "decorated_pot" => {
                flat(pack, "entity/decorated_pot/decorated_pot_base", rgb)?;
                flat(pack, "entity/decorated_pot/decorated_pot_side", rgb)?;
            }
            _ => return Ok(name.ends_with("_banner")),
        }
    }
    Ok(true)
}

fn add_entities(pack: &mut ResourcePackSource) -> Result<(), MeshError> {
    // Banners and sheep wool receive their dye from the mesher.
    for (path, rgb) in [
        ("entity/banner_base", [255, 255, 255]),
        ("entity/banner/base", [255, 255, 255]),
        ("entity/sheep/sheep_wool", [255, 255, 255]),
        ("entity/sheep/sheep", [194, 163, 144]),
        ("entity/enchanting_table_book", [218, 194, 147]),
        ("entity/armorstand/wood", [162, 131, 79]),
        ("entity/boat/oak", [162, 131, 79]),
        ("entity/chest_boat/oak", [162, 131, 79]),
        ("entity/minecart", [126, 126, 126]),
        ("block/birch_planks", [192, 175, 121]),
        ("block/item_frame", [121, 71, 45]),
        ("block/glow_item_frame", [240, 185, 90]),
        ("entity/player/wide/steve", [176, 126, 99]),
        ("entity/villager/villager", [143, 99, 74]),
        ("entity/pig/temperate_pig", [232, 150, 150]),
        ("entity/cow/temperate_cow", [101, 77, 67]),
        ("entity/chicken/temperate_chicken", [225, 222, 211]),
        ("entity/horse/horse_brown", [116, 76, 50]),
        ("entity/wolf/wolf", [190, 187, 178]),
        ("entity/cat/tabby", [146, 111, 74]),
        ("entity/bat", [79, 59, 48]),
        ("entity/iron_golem/iron_golem", [196, 192, 177]),
        ("entity/skeleton/skeleton", [187, 187, 187]),
        ("entity/skeleton/wither_skeleton", [52, 52, 52]),
        ("entity/zombie/zombie", [91, 134, 68]),
        ("entity/creeper/creeper", [96, 168, 66]),
        ("entity/piglin/piglin", [191, 125, 103]),
        ("entity/enderdragon/dragon", [36, 29, 42]),
        ("entity/enderman/enderman", [28, 23, 32]),
        ("entity/spider/spider", [62, 50, 43]),
        ("entity/slime/slime", [115, 192, 90]),
        ("entity/slime/magmacube", [103, 33, 21]),
        ("entity/blaze", [237, 162, 33]),
        ("entity/ghast/ghast", [231, 229, 230]),
        ("particle/flame", [255, 190, 57]),
        ("particle/soul_fire_flame", [93, 239, 245]),
    ] {
        flat(pack, path, rgb)?;
    }
    for (material, rgb) in [
        ("leather", [136, 87, 57]),
        ("chainmail", [139, 139, 139]),
        ("iron", [187, 187, 187]),
        ("gold", [247, 207, 65]),
        ("diamond", [81, 219, 215]),
        ("netherite", [74, 63, 72]),
    ] {
        for layer in ["humanoid", "humanoid_leggings"] {
            flat(pack, &format!("entity/equipment/{layer}/{material}"), rgb)?;
        }
    }
    // The mesher only builds a particle sheet if all source frames are present.
    for (kind, frames) in [("big_smoke", 12), ("generic", 8), ("glitter", 8)] {
        for frame in 0..frames {
            flat(pack, &format!("particle/{kind}_{frame}"), [198, 198, 198])?;
        }
    }
    Ok(())
}
