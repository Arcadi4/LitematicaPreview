use std::path::Path;

use nucleation::formats::limits::DecodeLimits;

/// Foreground previews keep the historical representation limits.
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
