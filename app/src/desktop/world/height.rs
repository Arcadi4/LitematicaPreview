//! Block layers a streamed dimension can hold.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use flate2::read::GzDecoder;
use litematica_preview_core::RegionSession;
use litematica_shaderpack::source::World as ShaderWorld;
use nucleation::nbt::io::{NbtReadLimits, read_nbt_header_with_limits};
use nucleation::nbt::{Endian, NbtValue};

use crate::desktop::source::World;

/// `DataVersion` of Minecraft 1.18, which made the Overworld taller.
const TALL_OVERWORLD: i32 = 2860;
const TALL_LAYERS: (i32, i32) = (-64, 319);
const SHORT_LAYERS: (i32, i32) = (0, 255);
const MAX_COMPRESSED: u64 = 8 * 1024 * 1024;
const MAX_DECOMPRESSED: u64 = 32 * 1024 * 1024;

/// The inclusive layers `world` can hold, within [`RegionSession::COLUMN_LAYERS`]. Covers all of
/// them unless the world is a vanilla dimension of a save with a known version.
pub(super) fn bounds(world: &World) -> (i32, i32) {
    let (lowest, highest) = RegionSession::COLUMN_LAYERS;
    let (low, high) = vanilla_layers(world).unwrap_or((lowest, highest));
    (low.max(lowest), high.min(highest))
}

fn vanilla_layers(world: &World) -> Option<(i32, i32)> {
    let regions = match world {
        World::Folder(regions) => regions,
        World::Woodlands(ShaderWorld::Overworld) => return Some(TALL_LAYERS),
        World::Woodlands(ShaderWorld::Nether | ShaderWorld::End) => return Some(SHORT_LAYERS),
    };
    let save = world.dimension()?.save;
    let dimension = regions.parent()?.strip_prefix(save).ok()?;
    let is_any = |folders: &[&str]| folders.iter().any(|folder| dimension == Path::new(folder));
    let overworld = is_any(&["", "dimensions/minecraft/overworld"]);
    if !overworld
        && !is_any(&[
            "DIM-1",
            "DIM1",
            "dimensions/minecraft/the_nether",
            "dimensions/minecraft/the_end",
        ])
    {
        return None;
    }
    let version = data_version(save)?;
    Some(if overworld && version >= TALL_OVERWORLD {
        TALL_LAYERS
    } else {
        SHORT_LAYERS
    })
}

fn data_version(save: &Path) -> Option<i32> {
    let mut compressed = Vec::new();
    File::open(save.join("level.dat"))
        .ok()?
        .take(MAX_COMPRESSED + 1)
        .read_to_end(&mut compressed)
        .ok()?;
    if compressed.len() as u64 > MAX_COMPRESSED {
        return None;
    }
    let mut nbt = BufReader::new(GzDecoder::new(compressed.as_slice()).take(MAX_DECOMPRESSED));
    // Two levels of compounds reach `Data.DataVersion`; deeper ones are skipped unread.
    let root =
        read_nbt_header_with_limits(&mut nbt, Endian::Big, NbtReadLimits::default(), 2).ok()?;
    let data = root.as_compound()?.get("Data")?.as_compound()?;
    match data.get("DataVersion")? {
        NbtValue::Int(version) => Some(*version),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use nucleation::nbt::NbtMap;
    use nucleation::nbt::io::write_nbt;

    use super::*;

    const FULL: (i32, i32) = (-64, 319);
    const SHORT: (i32, i32) = (0, 255);
    const V1_17_1: i32 = 2730;

    struct Save(PathBuf);

    impl Save {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "litematica-preview-height-{}",
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn with_level(level: &[u8]) -> Self {
            let save = Self::new();
            fs::write(save.level(), level).unwrap();
            save
        }

        fn with_version(version: i32) -> Self {
            Self::with_level(&level([("DataVersion", NbtValue::Int(version))]))
        }

        fn level(&self) -> PathBuf {
            self.0.join("level.dat")
        }

        fn bounds(&self, dimension: &str) -> (i32, i32) {
            bounds(&World::Folder(self.0.join(dimension).join("region")))
        }
    }

    impl Drop for Save {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn level<const N: usize>(data: [(&str, NbtValue); N]) -> Vec<u8> {
        let mut fields = NbtMap::new();
        for (name, value) in data {
            fields.insert(name.into(), value);
        }
        let mut root = NbtMap::new();
        root.insert("Data".into(), NbtValue::Compound(fields));
        let mut bytes = Vec::new();
        write_nbt(&mut bytes, &root, "", Endian::Big).unwrap();
        gzip(&bytes)
    }

    #[test]
    fn the_overworld_grew_in_1_18() {
        for (version, expected) in [
            (V1_17_1, SHORT),
            (TALL_OVERWORLD - 1, SHORT),
            (TALL_OVERWORLD, FULL),
        ] {
            let save = Save::with_version(version);
            for dimension in ["", "dimensions/minecraft/overworld"] {
                assert_eq!(save.bounds(dimension), expected, "{version} {dimension:?}");
            }
        }
        assert_eq!(bounds(&World::Woodlands(ShaderWorld::Overworld)), FULL);
    }

    #[test]
    fn the_nether_and_end_keep_their_height() {
        for version in [V1_17_1, TALL_OVERWORLD] {
            let save = Save::with_version(version);
            for dimension in [
                "DIM-1",
                "DIM1",
                "dimensions/minecraft/the_nether",
                "dimensions/minecraft/the_end",
            ] {
                assert_eq!(save.bounds(dimension), SHORT, "{version} {dimension}");
            }
        }
    }

    #[test]
    fn dimensions_outside_vanilla_get_every_layer() {
        let save = Save::with_version(V1_17_1);
        for dimension in [
            "dimensions/example/skylands",
            "dimensions/example/Nether",
            "dimensions/example/the_nether",
            "dimensions/example/overworld",
            "dimensions/minecraft/skylands",
        ] {
            assert_eq!(save.bounds(dimension), FULL, "{dimension}");
        }
    }

    #[test]
    fn a_missing_level_or_version_gets_every_layer() {
        for save in [
            Save::new(),
            Save::with_level(&level([])),
            Save::with_level(&level([("DataVersion", NbtValue::String("2730".into()))])),
        ] {
            assert_eq!(save.bounds(""), FULL);
            assert_eq!(save.bounds("DIM-1"), FULL);
        }
    }

    #[test]
    fn a_corrupt_level_gets_every_layer() {
        let valid = level([("DataVersion", NbtValue::Int(V1_17_1))]);
        // A root compound holding a byte array of length -1.
        let negative_length = gzip(&[10, 0, 0, 7, 0, 1, b'a', 0xff, 0xff, 0xff, 0xff]);
        // A root compound holding a list that declares `i32::MAX` compounds.
        let huge_list = gzip(&[10, 0, 0, 9, 0, 1, b'a', 10, 0x7f, 0xff, 0xff, 0xff]);
        let mut nested_lists = vec![10, 0, 0, 9, 0, 0];
        nested_lists.extend([9, 0, 0, 0, 1].repeat(100_000));
        let nested_lists = gzip(&nested_lists);
        let corrupt: [&[u8]; 6] = [
            b"",
            b"not gzip",
            &valid[..valid.len() / 2],
            &negative_length,
            &huge_list,
            &nested_lists,
        ];
        for bytes in corrupt {
            assert_eq!(Save::with_level(bytes).bounds(""), FULL);
        }
    }

    #[test]
    fn an_oversized_level_gets_every_layer() {
        let compressed = Save::with_version(V1_17_1);
        let file = File::options()
            .write(true)
            .open(compressed.level())
            .unwrap();
        file.set_len(MAX_COMPRESSED).unwrap();
        assert_eq!(compressed.bounds(""), SHORT);
        file.set_len(MAX_COMPRESSED + 1).unwrap();
        assert_eq!(compressed.bounds(""), FULL);

        let padding = NbtValue::LongArray(vec![0; MAX_DECOMPRESSED as usize / 8]);
        let decompressed = Save::with_level(&level([
            ("DataVersion", NbtValue::Int(V1_17_1)),
            ("Padding", padding),
        ]));
        assert_eq!(decompressed.bounds(""), FULL);
    }
}
