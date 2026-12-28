use std::collections::HashMap;

use crate::source::Source;

pub(crate) fn count(source: &Source) -> Result<Vec<(String, u64)>, String> {
    count_bytes(&source.read(|| Ok(()))?)
}

fn count_bytes(bytes: &[u8]) -> Result<Vec<(String, u64)>, String> {
    let schematic = litematica_preview_core::decode(bytes).map_err(|error| error.to_string())?;
    let mut totals = HashMap::new();
    // Core keeps overlapping regions additive, even at identical coordinates.
    let regions =
        std::iter::once(&schematic.default_region).chain(schematic.other_regions.values());
    for region in regions {
        let (counts, _) = region.palette_counts();
        for (state, count) in region.palette_slice().iter().zip(counts) {
            let id = state.get_name();
            let key = id.split_once(':').unwrap_or(("minecraft", id));
            if count == 0 || matches!(key, ("minecraft", "air" | "cave_air" | "void_air")) {
                continue;
            }
            *totals.entry(key).or_insert(0) += count as u64;
        }
    }
    Ok(totals
        .into_iter()
        .map(|((namespace, path), count)| (format!("{namespace}:{path}"), count))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use litematica_preview_core::decode_with_options;
    use nucleation::{UniversalSchematic, formats::litematic::to_litematic};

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
        let mut counts = count_bytes(data).unwrap();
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
        let mut counts = count_bytes(&data).unwrap();
        counts.sort_unstable();
        assert_eq!(
            counts,
            [("minecraft:glass".into(), 1), ("minecraft:stone".into(), 3)]
        );
        let preview = decode_with_options(
            &data,
            &crate::preview::decode_limits(),
            Default::default(),
            || Ok(()),
        )
        .unwrap();
        let total: u64 = counts.iter().map(|(_, count)| count).sum();
        assert_eq!(total, preview.block_count() as u64);
    }
}
