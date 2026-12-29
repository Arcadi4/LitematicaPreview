#[cfg(not(target_arch = "wasm32"))]
use std::io::{Cursor, Read};

#[cfg(not(target_arch = "wasm32"))]
use litematica_shaderpack::source::World as ShaderWorld;

/// Embeds a repository asset independently of the source file's location.
macro_rules! asset {
    ($path:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../", $path))
    };
}

/// The vanilla block resource pack embedded in the executable. Previews never
/// read an adjacent pack path, so relocatable and self-updated installs work.
#[cfg(not(target_arch = "wasm32"))]
pub const VANILLA_PACK: &[u8] = asset!("assets/pack.zip");

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const VANILLA_ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vanilla.bin"));

/// Mojang sun and full moon, cropped to their luminous discs from the Minecraft Wiki
/// [sun](https://minecraft.wiki/w/File:EnvSprite_sun.png) and
/// [moon](https://minecraft.wiki/w/File:EnvSprite_full-moon.png) sprites.
pub(crate) const SKY_BODIES: &[u8] = asset!("assets/sky-bodies.png");

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const APP_ICON: &[u8] = asset!("assets/icon.png");

#[cfg(target_arch = "wasm32")]
pub(crate) const APP_ICON: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icon.png"));

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const DIMENSIONS: [ShaderWorld; 3] = [
    ShaderWorld::Overworld,
    ShaderWorld::Nether,
    ShaderWorld::End,
];

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn dimension_name(dimension: ShaderWorld) -> &'static str {
    match dimension {
        ShaderWorld::Overworld => t!("library.dimension.overworld"),
        ShaderWorld::Nether => t!("library.dimension.nether"),
        ShaderWorld::End => t!("library.dimension.end"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Original tree paths for the built-in world, independent of its display language.
pub(crate) fn dimension_key(dimension: ShaderWorld) -> &'static str {
    match dimension {
        ShaderWorld::Overworld => "Overworld",
        ShaderWorld::Nether => "Nether",
        ShaderWorld::End => "The End",
    }
}

/// A schematic embedded in the executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Demo {
    Cmis,
    IrisSundae,
    MedievalCottage,
    Yams,
}

pub(crate) struct DemoInfo {
    pub name: &'static str,
    pub author: &'static str,
    pub url: &'static str,
    pub bytes: &'static [u8],
}

impl Demo {
    pub(crate) const ALL: [Self; 4] = [
        Self::Cmis,
        Self::IrisSundae,
        Self::MedievalCottage,
        Self::Yams,
    ];

    pub(crate) fn info(self) -> DemoInfo {
        match self {
            Self::Cmis => DemoInfo {
                name: "CMIS 5.0",
                author: "Civic Dude",
                url: "https://www.youtube.com/watch?v=bvo-P9Nj71Y",
                bytes: asset!("fixtures/demos/CMIS 5.0 by Civic Dude.litematic"),
            },
            Self::IrisSundae => DemoInfo {
                name: "Iris Sundae",
                author: "LAS",
                url: "https://lzalien.org/",
                bytes: asset!("fixtures/demos/IrisSundae230710.litematic"),
            },
            Self::MedievalCottage => DemoInfo {
                name: "Medieval Cottage",
                author: "Linvin_",
                url: "https://github.com/Linvin-1233",
                bytes: asset!("fixtures/demos/中世纪小屋 by Linvin_.litematic"),
            },
            Self::Yams => DemoInfo {
                name: "YAMS 2.3 MB",
                author: "skyzy & team",
                url: "https://storagecatalog.org/archives/LS006-Yams-v2-3/",
                bytes: asset!("fixtures/demos/YAMS 2.3 MB.litematic"),
            },
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn woodlands_regions(dimension: ShaderWorld) -> &'static [(i32, i32)] {
    match dimension {
        ShaderWorld::Overworld => &[(0, -1), (0, 0), (1, -1), (1, 0), (2, -1), (2, 0)],
        ShaderWorld::Nether | ShaderWorld::End => &[(0, 0)],
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn woodlands_start(dimension: ShaderWorld) -> (i32, i32) {
    match dimension {
        ShaderWorld::Overworld => (1, 0),
        ShaderWorld::Nether | ShaderWorld::End => (0, 0),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn woodlands(dimension: ShaderWorld, (x, z): (i32, i32)) -> Result<Vec<u8>, String> {
    let unpack = || -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let archive: &[u8] = match dimension {
            ShaderWorld::Overworld => asset!("fixtures/demos/Woodlands.zip"),
            ShaderWorld::Nether => asset!("fixtures/demos/Nether.zip"),
            ShaderWorld::End => asset!("fixtures/demos/End.zip"),
        };
        let mut archive = zip::ZipArchive::new(Cursor::new(archive))?;
        let mut file = archive.by_name(&format!("r.{x}.{z}.mca"))?;
        let mut bytes = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    unpack().map_err(|error| {
        t!(
            "library.error.unpack_region",
            dimension = dimension_name(dimension),
            x = x,
            z = z,
            error = error
        )
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn every_woodlands_region_unpacks() {
        for dimension in DIMENSIONS {
            for &region in woodlands_regions(dimension) {
                assert!(woodlands(dimension, region).unwrap().len() > 8192);
            }
        }
    }
}
