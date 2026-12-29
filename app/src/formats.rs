use std::path::Path;

use litematica_preview_core::DecodedSchematic;
use nucleation::formats::limits::DecodeLimits;

#[cfg(target_arch = "wasm32")]
pub(crate) const MAX_SCHEMATIC_BYTES: usize = 64 * 1024 * 1024;

#[cfg(target_arch = "wasm32")]
pub fn decode_limits() -> DecodeLimits {
    DecodeLimits {
        max_input_bytes: MAX_SCHEMATIC_BYTES,
        max_decompressed_bytes: 128 * 1024 * 1024,
        max_dimension: 16_384,
        // Dense readers allocate a wasm32 palette index per cell before compaction.
        max_volume: 16 * 1024 * 1024,
        max_regions: 1024,
        max_palette_entries: 65_536,
        max_entities: 16_384,
        max_block_entities: 65_536,
        max_nbt_depth: 64,
        max_nbt_string_bytes: 32 * 1024,
        max_nbt_collection_items: 16 * 1024 * 1024,
        max_nbt_nodes: 1024 * 1024,
    }
}

/// Foreground previews keep the historical representation limits.
#[cfg(not(target_arch = "wasm32"))]
pub fn decode_limits() -> DecodeLimits {
    DecodeLimits {
        max_input_bytes: isize::MAX as usize,
        max_decompressed_bytes: isize::MAX as usize,
        max_dimension: i32::MAX as usize,
        max_volume: isize::MAX as usize / std::mem::size_of::<usize>(),
        max_regions: usize::MAX,
        max_palette_entries: usize::MAX,
        max_entities: usize::MAX,
        max_block_entities: usize::MAX,
        max_nbt_depth: 64,
        max_nbt_string_bytes: isize::MAX as usize,
        max_nbt_collection_items: usize::MAX,
        max_nbt_nodes: usize::MAX,
    }
}

pub(crate) struct OccupiedBounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub min_layer: i32,
    pub max_layer: i32,
}

pub(crate) fn occupied_bounds(source: &DecodedSchematic) -> Result<OccupiedBounds, String> {
    if source.block_count() == 0 {
        return Err("The schematic must contain at least one block.".into());
    }
    let (x, y, z) = source.content_origin();
    let (width, height, depth) = source.content_dimensions();
    let min = [x, y, z].map(|v| v as f32 - 0.5);
    Ok(OccupiedBounds {
        min,
        max: [
            min[0] + width as f32,
            min[1] + height as f32,
            min[2] + depth as f32,
        ],
        min_layer: y,
        max_layer: y + (height - 1),
    })
}

pub const EXTENSIONS: &[&str] = &[
    ".litematic",
    ".schem",
    ".schematic",
    ".nbt",
    ".snbt",
    ".mcstructure",
    #[cfg(not(target_arch = "wasm32"))]
    ".mca",
    ".nusn",
];

/// Matches an on-disk path against [`EXTENSIONS`], ignoring ASCII case.
pub fn is_supported_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            EXTENSIONS
                .iter()
                .any(|candidate| candidate[1..].eq_ignore_ascii_case(extension))
        })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::EXTENSIONS;

    #[test]
    fn includes_minecraft_anvil_regions() {
        assert!(EXTENSIONS.contains(&".mca"));
    }
}
