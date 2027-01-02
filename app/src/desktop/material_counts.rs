use litematica_preview_core::decode_with_options;
use nucleation::{UniversalSchematic, formats::litematic::to_litematic};

fn count_bytes(bytes: &[u8]) -> Vec<(String, u64)> {
    decode_with_options(
        bytes,
        &crate::desktop::preview::decode_limits(),
        Default::default(),
        || Ok(()),
    )
    .unwrap()
    .block_counts()
}

#[test]
fn merges_states_by_full_id_and_excludes_only_vanilla_air() {
    let data = br#"{
            DataVersion: 3700, size: [7, 1, 1], entities: [],
            palette: ["minecraft:oak_log[axis=x]", "oak_log[axis=y]", "mod:oak_log",
                      "minecraft:air", "minecraft:cave_air", "minecraft:void_air", "mod:air"],
            data: [
                {pos: [0, 0, 0], state: "minecraft:oak_log[axis=x]"},
                {pos: [1, 0, 0], state: "oak_log[axis=y]"},
                {pos: [2, 0, 0], state: "mod:oak_log"},
                {pos: [3, 0, 0], state: "minecraft:air"},
                {pos: [4, 0, 0], state: "minecraft:cave_air"},
                {pos: [5, 0, 0], state: "minecraft:void_air"},
                {pos: [6, 0, 0], state: "mod:air"}
            ]
        }"#;
    let mut counts = count_bytes(data);
    counts.sort_unstable();
    assert_eq!(
        counts,
        [
            ("minecraft:oak_log".into(), 2),
            ("mod:air".into(), 1),
            ("mod:oak_log".into(), 1),
        ]
    );
}

#[test]
fn overlapping_litematic_regions_contribute_separately_like_the_preview() {
    let mut schematic = UniversalSchematic::new("Overlap".into());
    schematic.set_block_str(0, 0, 0, "minecraft:stone");
    schematic.set_block_str(1, 0, 0, "minecraft:stone");
    schematic.set_block_in_region_str("top", 0, 0, 0, "minecraft:glass");
    schematic.set_block_in_region_str("top", 1, 0, 0, "minecraft:stone");
    let data = to_litematic(&schematic).unwrap();
    let mut counts = count_bytes(&data);
    counts.sort_unstable();
    assert_eq!(
        counts,
        [("minecraft:glass".into(), 1), ("minecraft:stone".into(), 3)]
    );
}
