//! Block, item and entity IDs from `block.properties`, `item.properties` and
//! `entity.properties`.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::types::PackError;

/// Macro replacements allowed in one value, so that a self-referencing
/// `#define` cannot loop.
const MACRO_LIMIT: usize = 1024;

/// The pass a pack moves a block to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum Layer {
    Solid,
    /// `layer.cutout` and `layer.cutout_mipped`, which Iris does not distinguish.
    Cutout,
    Translucent,
}

/// The IDs one properties file assigns.
///
/// Names are accepted with or without the `minecraft:` namespace. Precedence
/// follows Iris:
/// - Blocks: the first matching entry wins, with or without properties, but
///   every entry that names the block comes before every tag.
/// - Layers, items and entities: the last matching entry wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct IdMap {
    blocks: Index<i32>,
    layers: Index<Layer>,
    items: FxHashMap<Box<str>, i32>,
    entities: FxHashMap<Box<str>, i32>,
}

impl IdMap {
    /// Reads text that [`conditional::filter`](crate::conditional::filter) has
    /// processed. Its remaining `#define` lines apply to the entries below them.
    /// Malformed keys and entries are reported and skipped.
    pub fn parse(origin: &str, text: &str) -> (Self, Vec<PackError>) {
        let mut map = Self::default();
        let mut errors = Vec::new();
        let mut tagged = Index::default();
        let mut unknown_tags = FxHashSet::<String>::default();
        let mut macros = FxHashMap::<String, String>::default();
        let mut line = String::new();

        let mut lines = text.lines().zip(1..);
        while let Some((first, number)) = lines.next() {
            let mut part = first.trim_start();
            if is_ignored(part) {
                continue;
            }
            let mut report = |message: String| {
                errors.push(PackError::new(origin, format!("line {number}: {message}")))
            };

            line.clear();
            loop {
                line.extend(part.split('\\'));
                let backslashes = part.len() - part.trim_end_matches('\\').len();
                if backslashes % 2 == 0 {
                    break;
                }
                let Some((next, _)) = lines.next() else {
                    break;
                };
                part = next.trim_start();
            }

            if let Some(directive) = line.strip_prefix('#') {
                let mut words = directive.split_whitespace();
                let defines = words.next() == Some("define");
                if let Some(name) = words.next() {
                    if defines {
                        macros.insert(name.to_owned(), words.collect::<Vec<_>>().join(" "));
                    } else {
                        macros.remove(name);
                    }
                }
                continue;
            }

            let (key, value) = split_property(&line);
            let Some(key) = Key::parse(key) else {
                report(format!("unknown key `{key}`"));
                continue;
            };
            let names_blocks = matches!(key, Key::Block(_) | Key::Layer(_));

            let mut pending: Vec<&str> = value.split_whitespace().rev().collect();
            let mut replacements = 0;
            while let Some(entry) = pending.pop() {
                if let Some(body) = macros.get(entry).filter(|body| *body != entry) {
                    if replacements == MACRO_LIMIT {
                        report(format!("too many macro replacements at `{entry}`"));
                        break;
                    }
                    replacements += 1;
                    pending.extend(body.split_whitespace().rev());
                    continue;
                }

                let tag = entry.strip_prefix('%');
                let Some((name, states)) = split_entry(tag.unwrap_or(entry)) else {
                    report(format!("malformed entry `{entry}`"));
                    continue;
                };
                // Packs copy block entries into item.properties. Items have no states, so in the
                // game such an entry matches nothing.
                if !names_blocks && !states.is_empty() {
                    continue;
                }
                let mut assign = |name: &str| match key {
                    Key::Block(id) if tag.is_some() => add(&mut tagged, name, states, id),
                    Key::Block(id) => add(&mut map.blocks, name, states, id),
                    Key::Layer(layer) => add(&mut map.layers, name, states, layer),
                    Key::Item(id) => {
                        map.items.insert(name.into(), id);
                    }
                    Key::Entity(id) => {
                        map.entities.insert(name.into(), id);
                    }
                };
                if tag.is_none() {
                    assign(name);
                } else if !(names_blocks && visit_tag(name, &mut assign))
                    && unknown_tags.insert(name.to_owned())
                {
                    report(format!("unknown tag `{entry}`"));
                }
            }
        }

        for (name, matchers) in tagged {
            map.blocks.entry(name).or_default().extend(matchers);
        }
        (map, errors)
    }

    pub fn block(&self, name: &str, properties: &[(&str, &str)]) -> Option<i32> {
        self.blocks
            .get(short_name(name))?
            .iter()
            .find(|matcher| matcher.accepts(properties))
            .map(|matcher| matcher.value)
    }

    pub fn layer(&self, name: &str, properties: &[(&str, &str)]) -> Option<Layer> {
        self.layers
            .get(short_name(name))?
            .iter()
            .rfind(|matcher| matcher.accepts(properties))
            .map(|matcher| matcher.value)
    }

    pub fn entity(&self, name: &str) -> Option<i32> {
        self.entities.get(short_name(name)).copied()
    }

    pub fn item(&self, name: &str) -> Option<i32> {
        self.items.get(short_name(name)).copied()
    }
}

/// Matchers by [`short_name`], in the order they were added.
type Index<T> = FxHashMap<Box<str>, Vec<Matcher<T>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
struct Matcher<T> {
    /// `property=value,value` tests joined by `:`; empty accepts every state.
    states: Box<str>,
    value: T,
}

impl<T> Matcher<T> {
    fn accepts(&self, properties: &[(&str, &str)]) -> bool {
        self.states.is_empty()
            || self.states.split(':').all(|test| {
                test.split_once('=').is_some_and(|(property, values)| {
                    properties.iter().any(|&(name, value)| {
                        name == property && values.split(',').any(|allowed| allowed == value)
                    })
                })
            })
    }
}

fn add<T>(index: &mut Index<T>, name: &str, states: &str, value: T) {
    let matcher = Matcher {
        states: states.into(),
        value,
    };
    if let Some(matchers) = index.get_mut(name) {
        matchers.push(matcher);
    } else {
        index.insert(name.into(), vec![matcher]);
    }
}

#[derive(Clone, Copy)]
enum Key {
    Block(i32),
    Item(i32),
    Entity(i32),
    Layer(Layer),
}

impl Key {
    fn parse(text: &str) -> Option<Self> {
        let (kind, name) = text.split_once('.')?;
        Some(match kind {
            "block" => Self::Block(name.parse().ok()?),
            "item" => Self::Item(name.parse().ok()?),
            "entity" => Self::Entity(name.parse().ok()?),
            "layer" => Self::Layer(match name {
                "solid" => Layer::Solid,
                "cutout" | "cutout_mipped" => Layer::Cutout,
                "translucent" => Layer::Translucent,
                _ => return None,
            }),
            _ => return None,
        })
    }
}

/// Whether a line is blank or a comment. Comments never continue on the next line.
fn is_ignored(line: &str) -> bool {
    match line.strip_prefix('#') {
        Some(directive) => !matches!(
            directive.split_whitespace().next(),
            Some("define" | "undef")
        ),
        None => line.is_empty() || line.starts_with('!'),
    }
}

/// Splits at the first `=`, `:` or whitespace, as Java's `Properties` does.
fn split_property(line: &str) -> (&str, &str) {
    let end = line
        .find(|c: char| matches!(c, '=' | ':') || c.is_whitespace())
        .unwrap_or(line.len());
    let (key, rest) = line.split_at(end);
    let rest = rest.trim_start();
    (key, rest.strip_prefix(['=', ':']).unwrap_or(rest))
}

/// Splits `namespace:name:property=value` into its [`short_name`] and its state
/// tests. `None` when malformed.
fn split_entry(entry: &str) -> Option<(&str, &str)> {
    let (name, states) = match entry.find('=') {
        Some(equals) => {
            let colon = entry[..equals].rfind(':')?;
            (&entry[..colon], &entry[colon + 1..])
        }
        None => (entry, ""),
    };
    let valid_states = states.is_empty()
        || states.split(':').all(|test| {
            test.split_once('=')
                .is_some_and(|(property, values)| !property.is_empty() && !values.is_empty())
        });
    let mut segments = name.split(':');
    let valid_name = segments.clone().all(|segment| !segment.is_empty())
        // Metadata such as `minecraft:wool:14` is valid before 1.13 and matches nothing now.
        && segments
            .nth(2)
            .is_none_or(|metadata| metadata.starts_with(|c: char| c.is_ascii_digit()));
    (valid_name && valid_states).then(|| (short_name(name), states))
}

fn short_name(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

/// Calls `visit` with the [`short_name`] of each block in a vanilla tag.
/// Returns false when the tag is not in [`TAGS`].
fn visit_tag(tag: &str, visit: &mut dyn FnMut(&str)) -> bool {
    let Some((_, members)) = TAGS.iter().find(|(name, _)| *name == tag) else {
        return false;
    };
    for member in members.split_whitespace() {
        if let Some(nested) = member.strip_prefix('%') {
            visit_tag(nested, visit);
            continue;
        }
        let template = WORDS
            .iter()
            .find_map(|(word, choices)| Some((member.split_once(word)?, choices)));
        match template {
            Some(((before, after), choices)) => {
                for choice in choices.split_whitespace() {
                    visit(&format!("{before}{choice}{after}"));
                }
            }
            None => visit(member),
        }
    }
    true
}

/// What each placeholder in [`TAGS`] stands for.
const WORDS: &[(&str, &str)] = &[
    (
        "{tree}",
        "oak spruce birch jungle acacia dark_oak mangrove cherry pale_oak poplar",
    ),
    (
        "{wood}",
        "oak spruce birch jungle acacia dark_oak mangrove cherry pale_oak poplar bamboo crimson warped",
    ),
    (
        "{color}",
        "white orange magenta light_blue yellow lime pink gray light_gray cyan purple blue brown \
         green red black",
    ),
    ("{coral}", "tube brain bubble fire horn"),
    (
        "{aged}",
        "exposed weathered oxidized waxed waxed_exposed waxed_weathered waxed_oxidized",
    ),
    (
        "{stone}",
        "andesite blackstone brick calcite cinnabar cinnabar_brick cobbled_deepslate cobblestone \
         cut_red_sandstone cut_sandstone dark_prismarine deepslate_brick deepslate_tile diorite \
         end_stone_brick granite mossy_cobblestone mossy_stone_brick mud_brick nether_brick \
         packed_ice_brick petrified_oak polished_andesite polished_blackstone \
         polished_blackstone_brick polished_calcite polished_calcite_brick polished_cinnabar \
         polished_deepslate polished_diorite polished_granite polished_sulfur polished_tuff \
         prismarine prismarine_brick purpur quartz red_nether_brick red_sandstone resin_brick \
         sandstone smooth_quartz smooth_red_sandstone smooth_sandstone smooth_stone snow_brick \
         stone stone_brick sulfur sulfur_brick tuff tuff_brick",
    ),
];

/// Vanilla block tags by name. A member is a block, a `%tag`, or a template with
/// one placeholder from [`WORDS`]; templates may also produce names that no block
/// has. Where versions disagree, a tag holds the blocks of all of them.
const TAGS: &[(&str, &str)] = &[
    // Wood
    (
        "logs",
        "{tree}_log {tree}_wood stripped_{tree}_log stripped_{tree}_wood %crimson_stems \
         %warped_stems",
    ),
    (
        "logs_that_burn",
        "{tree}_log {tree}_wood stripped_{tree}_log stripped_{tree}_wood",
    ),
    (
        "oak_logs",
        "oak_log oak_wood stripped_oak_log stripped_oak_wood",
    ),
    (
        "spruce_logs",
        "spruce_log spruce_wood stripped_spruce_log stripped_spruce_wood",
    ),
    (
        "birch_logs",
        "birch_log birch_wood stripped_birch_log stripped_birch_wood",
    ),
    (
        "jungle_logs",
        "jungle_log jungle_wood stripped_jungle_log stripped_jungle_wood",
    ),
    (
        "acacia_logs",
        "acacia_log acacia_wood stripped_acacia_log stripped_acacia_wood",
    ),
    (
        "dark_oak_logs",
        "dark_oak_log dark_oak_wood stripped_dark_oak_log stripped_dark_oak_wood",
    ),
    (
        "mangrove_logs",
        "mangrove_log mangrove_wood stripped_mangrove_log stripped_mangrove_wood",
    ),
    (
        "cherry_logs",
        "cherry_log cherry_wood stripped_cherry_log stripped_cherry_wood",
    ),
    (
        "pale_oak_logs",
        "pale_oak_log pale_oak_wood stripped_pale_oak_log stripped_pale_oak_wood",
    ),
    (
        "poplar_logs",
        "poplar_log poplar_wood stripped_poplar_log stripped_poplar_wood",
    ),
    (
        "crimson_stems",
        "crimson_stem crimson_hyphae stripped_crimson_stem stripped_crimson_hyphae",
    ),
    (
        "warped_stems",
        "warped_stem warped_hyphae stripped_warped_stem stripped_warped_hyphae",
    ),
    ("bamboo_blocks", "bamboo_block stripped_bamboo_block"),
    ("planks", "{wood}_planks"),
    // Shapes
    ("wooden_slabs", "{wood}_slab"),
    (
        "slabs",
        "%wooden_slabs bamboo_mosaic_slab {stone}_slab cut_copper_slab {aged}_cut_copper_slab \
         {color}_concrete_slab {color}_wool_slab",
    ),
    ("wooden_stairs", "{wood}_stairs"),
    (
        "stairs",
        "%wooden_stairs bamboo_mosaic_stairs {stone}_stairs cut_copper_stairs \
         {aged}_cut_copper_stairs {color}_concrete_stairs {color}_wool_stairs",
    ),
    ("walls", "{stone}_wall"),
    ("wooden_fences", "{wood}_fence"),
    ("fences", "%wooden_fences nether_brick_fence"),
    ("fence_gates", "{wood}_fence_gate"),
    ("wooden_doors", "{wood}_door"),
    (
        "doors",
        "%wooden_doors iron_door copper_door {aged}_copper_door",
    ),
    ("wooden_trapdoors", "{wood}_trapdoor"),
    (
        "trapdoors",
        "%wooden_trapdoors iron_trapdoor copper_trapdoor {aged}_copper_trapdoor",
    ),
    ("wooden_buttons", "{wood}_button"),
    ("stone_buttons", "stone_button polished_blackstone_button"),
    ("buttons", "%wooden_buttons %stone_buttons"),
    ("wooden_pressure_plates", "{wood}_pressure_plate"),
    (
        "stone_pressure_plates",
        "stone_pressure_plate polished_blackstone_pressure_plate",
    ),
    (
        "pressure_plates",
        "%wooden_pressure_plates %stone_pressure_plates light_weighted_pressure_plate \
         heavy_weighted_pressure_plate",
    ),
    // Signs
    ("standing_signs", "{wood}_sign"),
    ("wall_signs", "{wood}_wall_sign"),
    ("signs", "%standing_signs %wall_signs"),
    ("ceiling_hanging_signs", "{wood}_hanging_sign"),
    ("wall_hanging_signs", "{wood}_wall_hanging_sign"),
    (
        "all_hanging_signs",
        "%ceiling_hanging_signs %wall_hanging_signs",
    ),
    ("all_signs", "%signs %all_hanging_signs"),
    // Colours
    ("wool", "{color}_wool"),
    ("wool_carpets", "{color}_carpet"),
    ("banners", "{color}_banner {color}_wall_banner"),
    ("beds", "{color}_bed"),
    ("candles", "candle {color}_candle"),
    ("candle_cakes", "candle_cake {color}_candle_cake"),
    ("shulker_boxes", "shulker_box {color}_shulker_box"),
    ("terracotta", "terracotta {color}_terracotta"),
    ("concrete_powder", "{color}_concrete_powder"),
    ("concrete_powders", "{color}_concrete_powder"),
    // Plants
    (
        "leaves",
        "{tree}_leaves azalea_leaves flowering_azalea_leaves orange_poplar_leaves \
         red_poplar_leaves yellow_poplar_leaves",
    ),
    (
        "saplings",
        "{tree}_sapling mangrove_propagule azalea flowering_azalea",
    ),
    (
        "small_flowers",
        "allium azure_bluet blue_orchid closed_eyeblossom cornflower dandelion golden_dandelion \
         lily_of_the_valley open_eyeblossom orange_tulip oxeye_daisy pink_tulip poppy red_tulip \
         torchflower white_tulip wither_rose",
    ),
    (
        "flowers",
        "%small_flowers cactus_flower cherry_leaves chorus_flower flowering_azalea \
         flowering_azalea_leaves lilac mangrove_propagule peony pink_petals pitcher_plant \
         rose_bush spore_blossom sunflower wildflowers",
    ),
    (
        "crops",
        "beetroots carrots melon_stem pitcher_crop potatoes pumpkin_stem torchflower_crop wheat",
    ),
    (
        "flower_pots",
        "flower_pot potted_{tree}_sapling potted_mangrove_propagule potted_azalea_bush \
         potted_flowering_azalea_bush potted_allium potted_azure_bluet potted_bamboo \
         potted_blue_orchid potted_brown_mushroom potted_cactus potted_closed_eyeblossom \
         potted_cornflower potted_crimson_fungus potted_crimson_roots potted_dandelion \
         potted_dead_bush potted_fern potted_golden_dandelion potted_lily_of_the_valley \
         potted_open_eyeblossom potted_orange_tulip potted_oxeye_daisy potted_pink_tulip \
         potted_poppy potted_red_mushroom potted_red_tulip potted_torchflower \
         potted_warped_fungus potted_warped_roots potted_white_tulip potted_wither_rose",
    ),
    ("coral_plants", "{coral}_coral"),
    ("corals", "%coral_plants {coral}_coral_fan"),
    ("wall_corals", "{coral}_coral_wall_fan"),
    ("coral_blocks", "{coral}_coral_block"),
    // Ground
    (
        "ice",
        "ice packed_ice blue_ice frosted_ice brittle_ice chiseled_packed_ice packed_ice_bricks",
    ),
    ("sand", "sand red_sand suspicious_sand"),
    (
        "dirt",
        "dirt grass_block podzol coarse_dirt mycelium rooted_dirt moss_block pale_moss_block mud \
         muddy_mangrove_roots",
    ),
    ("snow", "snow snow_block powder_snow"),
    ("nylium", "crimson_nylium warped_nylium"),
    ("wart_blocks", "nether_wart_block warped_wart_block"),
    (
        "stone_bricks",
        "stone_bricks mossy_stone_bricks cracked_stone_bricks chiseled_stone_bricks",
    ),
    (
        "base_stone_overworld",
        "stone granite diorite andesite tuff deepslate",
    ),
    ("soul_fire_base_blocks", "soul_sand soul_soil"),
    ("mooshrooms_spawnable_on", "mycelium"),
    ("polar_bears_spawnable_on_alternate", "ice"),
    ("sniffer_egg_hatch_boost", "moss_block"),
    ("coal_ores", "coal_ore deepslate_coal_ore"),
    ("iron_ores", "iron_ore deepslate_iron_ore"),
    ("copper_ores", "copper_ore deepslate_copper_ore"),
    ("gold_ores", "gold_ore nether_gold_ore deepslate_gold_ore"),
    ("redstone_ores", "redstone_ore deepslate_redstone_ore"),
    ("lapis_ores", "lapis_ore deepslate_lapis_ore"),
    ("diamond_ores", "diamond_ore deepslate_diamond_ore"),
    ("emerald_ores", "emerald_ore deepslate_emerald_ore"),
    // Objects
    ("rails", "rail powered_rail detector_rail activator_rail"),
    ("fire", "fire soul_fire"),
    ("campfires", "campfire soul_campfire"),
    ("anvil", "anvil chipped_anvil damaged_anvil"),
    ("beehives", "bee_nest beehive"),
    (
        "cauldrons",
        "cauldron water_cauldron lava_cauldron powder_snow_cauldron",
    ),
    ("crystal_sound_blocks", "amethyst_block budding_amethyst"),
    ("enchantment_power_provider", "bookshelf"),
    ("invalid_spawn_inside", "end_portal end_gateway"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> IdMap {
        let (map, errors) = IdMap::parse("block.properties", text);
        assert!(errors.is_empty(), "{errors:?}");
        map
    }

    #[test]
    fn short_and_long_names_are_the_same_block() {
        let map = parse("block.5=stone minecraft:dirt create:shaft\nblock.70000 : lava");
        assert_eq!(map.block("minecraft:stone", &[]), Some(5));
        assert_eq!(map.block("dirt", &[]), Some(5));
        assert_eq!(map.block("create:shaft", &[]), Some(5));
        assert_eq!(map.block("minecraft:shaft", &[]), None);
        assert_eq!(map.block("minecraft:lava", &[]), Some(70000));
    }

    #[test]
    fn properties_are_anded_and_their_values_ored() {
        let map =
            parse("block.6=minecraft:oak_door:facing=north,south:hinge=right create:shaft:axis=x");
        let door = |facing, hinge| {
            map.block(
                "minecraft:oak_door",
                &[("facing", facing), ("half", "upper"), ("hinge", hinge)],
            )
        };
        assert_eq!(door("north", "right"), Some(6));
        assert_eq!(door("south", "right"), Some(6));
        assert_eq!(door("east", "right"), None);
        assert_eq!(door("north", "left"), None);
        assert_eq!(map.block("minecraft:oak_door", &[]), None);
        assert_eq!(map.block("create:shaft", &[("axis", "x")]), Some(6));
        assert_eq!(map.block("create:shaft", &[("axis", "y")]), None);
    }

    #[test]
    fn the_first_block_entry_that_matches_a_state_wins() {
        let map = parse(
            "block.9=vine:lit=true lilac\n\
             block.3=vine lilac:half=lower\n\
             block.4=vine:lit=false",
        );
        assert_eq!(map.block("vine", &[("lit", "true")]), Some(9));
        assert_eq!(map.block("vine", &[("lit", "false")]), Some(3));
        assert_eq!(map.block("lilac", &[("half", "lower")]), Some(9));
    }

    #[test]
    fn a_named_block_beats_an_earlier_tag() {
        let map = parse(
            "block.1=%small_flowers\nblock.2=%minecraft:flowers\nblock.3=torchflower poppy:lit=true",
        );
        assert_eq!(map.block("torchflower", &[]), Some(3));
        assert_eq!(map.block("poppy", &[("lit", "false")]), Some(1));
        assert_eq!(map.block("sunflower", &[]), Some(2));
    }

    #[test]
    fn the_last_layer_wins() {
        let map = parse(
            "layer.solid=glass stone\n\
             layer.translucent=glass\n\
             layer.cutout_mipped=%leaves ice:age=1\n\
             layer.cutout=beacon",
        );
        assert_eq!(map.layer("minecraft:glass", &[]), Some(Layer::Translucent));
        assert_eq!(map.layer("stone", &[]), Some(Layer::Solid));
        assert_eq!(map.layer("oak_leaves", &[]), Some(Layer::Cutout));
        assert_eq!(map.layer("beacon", &[]), Some(Layer::Cutout));
        assert_eq!(map.layer("ice", &[("age", "0")]), None);
        assert_eq!(map.block("glass", &[]), None);
    }

    #[test]
    fn the_last_item_and_entity_entries_win() {
        let map = parse(
            "entity.50000=minecraft:pig cow\nentity.50004=pig\n\
             item.40000=torch\nitem.40004=minecraft:torch other:lamp",
        );
        assert_eq!(map.entity("minecraft:pig"), Some(50004));
        assert_eq!(map.entity("cow"), Some(50000));
        assert_eq!(map.item("minecraft:torch"), Some(40004));
        assert_eq!(map.item("other:lamp"), Some(40004));
        assert_eq!(map.item("pig"), None);
        assert_eq!(map.block("torch", &[]), None);
    }

    #[test]
    fn tags_expand_templates_nested_tags_and_properties() {
        let map = parse("block.1=%logs:axis=x %minecraft:slabs\nblock.2=%signs");
        let log = |name, axis| map.block(name, &[("axis", axis)]);
        assert_eq!(log("minecraft:stripped_dark_oak_log", "x"), Some(1));
        assert_eq!(log("warped_stem", "x"), Some(1));
        assert_eq!(log("oak_log", "y"), None);
        assert_eq!(map.block("waxed_exposed_cut_copper_slab", &[]), Some(1));
        assert_eq!(map.block("oak_wall_sign", &[]), Some(2));
        assert_eq!(map.block("oak_hanging_sign", &[]), None);
        assert_eq!(map.block("other:oak_slab", &[]), None);
    }

    #[test]
    fn every_nested_tag_and_placeholder_resolves() {
        for (tag, members) in TAGS {
            for member in members.split_whitespace() {
                if let Some(nested) = member.strip_prefix('%') {
                    assert!(
                        TAGS.iter().any(|(name, _)| *name == nested),
                        "{tag}: {member}"
                    );
                }
            }
            visit_tag(tag, &mut |name| {
                assert!(!name.contains(['{', '%']), "{tag}: {name}");
            });
        }
    }

    #[test]
    fn an_unknown_tag_is_reported_once() {
        let (map, errors) = IdMap::parse(
            "block.properties",
            "block.1=%c:ores stone\nblock.2=%c:ores dirt\nblock.3=%nope",
        );
        let messages: Vec<_> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            [
                "block.properties: line 1: unknown tag `%c:ores`",
                "block.properties: line 3: unknown tag `%nope`",
            ]
        );
        assert_eq!(map.block("stone", &[]), Some(1));
        assert_eq!(map.block("dirt", &[]), Some(2));
    }

    #[test]
    fn values_continue_over_lines_but_comments_do_not() {
        let map =
            parse("# note \\\nblock.1=stone \\\n  dirt \\\n\tsand\n! note \\\n  block.2 = lava \\");
        for name in ["stone", "dirt", "sand"] {
            assert_eq!(map.block(name, &[]), Some(1), "{name}");
        }
        assert_eq!(map.block("lava", &[]), Some(2));
    }

    #[test]
    fn defines_replace_entries_below_them() {
        let map = parse(
            "block.1=plants\n\
             #define plants %crops small\n\
             #define small fern fire\n\
             #define fire fire\n\
             block.2=plants\n\
             #undef plants\n\
             block.3=plants",
        );
        for name in ["wheat", "fern", "fire"] {
            assert_eq!(map.block(name, &[]), Some(2), "{name}");
        }
        assert_eq!(map.block("plants", &[]), Some(1));
    }

    #[test]
    fn a_macro_cycle_is_reported() {
        let (map, errors) = IdMap::parse(
            "block.properties",
            "#define a b\n#define b a\nblock.1=stone a\nblock.2=dirt",
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(map.block("stone", &[]), Some(1));
        assert_eq!(map.block("dirt", &[]), Some(2));
    }

    #[test]
    fn malformed_lines_are_reported_while_others_parse() {
        let (map, errors) = IdMap::parse(
            "block.properties",
            "block.x=stone\n\
             layer.glow=stone\n\
             stone dirt\n\
             block.4=facing=north oak_door:=x oak_door: a:b:c minecraft:wool:14 stone\n\
             item.5=torch:lit=true lantern\n\
             block.6=",
        );
        let lines: Vec<_> = errors
            .iter()
            .filter_map(|error| error.message.split_once(':'))
            .map(|(line, _)| line)
            .collect();
        assert_eq!(
            lines,
            [
                "line 1", "line 2", "line 3", "line 4", "line 4", "line 4", "line 4"
            ]
        );
        assert_eq!(map.block("stone", &[]), Some(4));
        assert_eq!(map.item("lantern"), Some(5));
        assert_eq!(map.item("torch"), None);
    }
}
