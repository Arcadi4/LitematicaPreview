use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;

use litematica_shaderpack::source::World as ShaderWorld;

use crate::resources;
use litematica_render::settings::WorldSettings;

/// Only Minecraft's own dimensions have translated names and dedicated shader programs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DimensionName<'a> {
    Vanilla(ShaderWorld),
    Custom(&'a OsStr),
}

impl<'a> DimensionName<'a> {
    pub(crate) fn display(self) -> Cow<'a, str> {
        match self {
            Self::Vanilla(world) => resources::dimension_name(world).into(),
            Self::Custom(id) => id.to_string_lossy(),
        }
    }

    pub(crate) fn shader_world(self) -> ShaderWorld {
        match self {
            Self::Vanilla(world) => world,
            Self::Custom(_) => ShaderWorld::Overworld,
        }
    }
}

pub(crate) struct Dimension<'a> {
    pub(crate) save: &'a Path,
    pub(crate) name: DimensionName<'a>,
    /// The region folder, relative to the save.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) region: &'a Path,
}

#[cfg(not(target_arch = "wasm32"))]
/// The `region` folder that `path` is a region of.
pub(crate) fn region_folder(path: &Path) -> Option<&Path> {
    region(path).map(|(folder, _)| folder)
}

pub(crate) fn region(path: &Path) -> Option<(&Path, (i32, i32))> {
    let folder = path.parent().filter(|parent| {
        parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("region"))
    })?;
    Some((folder, region_coord(path)?))
}

/// The coordinates in an `r.<x>.<z>.mca` file name, in any case.
pub(crate) fn region_coord(path: &Path) -> Option<(i32, i32)> {
    let mut parts = path.file_name()?.to_str()?.split('.');
    if !parts.next()?.eq_ignore_ascii_case("r") {
        return None;
    }
    let x = parts.next()?.parse().ok()?;
    let z = parts.next()?.parse().ok()?;
    if !parts.next()?.eq_ignore_ascii_case("mca") || parts.next().is_some() {
        return None;
    }
    Some((x, z))
}

#[derive(Default)]
pub(crate) struct Group {
    /// Input index and region coordinates.
    pub(crate) members: Vec<(usize, (i32, i32))>,
}

impl Group {
    /// Start at the region whose centre is nearest the origin, where most worlds spawn.
    pub(crate) fn start(&self) -> usize {
        self.members
            .iter()
            .min_by_key(|&&(_, (x, z))| {
                let square = |n| (i128::from(n) * 2 + 1).pow(2);
                (square(x) + square(z), x, z)
            })
            .unwrap()
            .0
    }
}

/// A lone region opens as a file. Identical paths in separate roots are unrelated.
pub(crate) fn region_groups<'a>(
    paths: impl Iterator<Item = (usize, &'a Path)>,
) -> HashMap<(usize, &'a Path), Group> {
    let mut groups: HashMap<_, Group> = HashMap::new();
    for (index, (root, path)) in paths.enumerate() {
        if let Some((folder, coord)) = region(path) {
            groups
                .entry((root, folder))
                .or_default()
                .members
                .push((index, coord));
        }
    }
    groups.retain(|_, group| group.members.len() >= 2);
    groups
}

pub(crate) const REGION_CHUNKS: i32 = 32;
pub(crate) const REGION_BLOCKS: f32 = (REGION_CHUNKS as u32 * WorldSettings::COLUMN_BLOCKS) as f32;

pub(crate) fn region_focus((x, z): (i32, i32)) -> [f32; 3] {
    let centre = |n: i32| (n as f32 + 0.5) * REGION_BLOCKS;
    [centre(x), 64.0, centre(z)]
}

/// Keep the centre if any of its four touching chunks is saved. Otherwise
/// look at the closest saved chunk. Coordinates are local to this region.
pub(crate) fn saved_focus(
    region: (i32, i32),
    saved: impl Iterator<Item = (i32, i32)>,
) -> Option<[f32; 3]> {
    let offset = |n| 2 * n + 1 - REGION_CHUNKS;
    let (dx, dz) = saved
        .map(|(x, z)| (offset(x), offset(z)))
        .min_by_key(|&(x, z)| x * x + z * z)?;
    let [x, y, z] = region_focus(region);
    let half = WorldSettings::COLUMN_BLOCKS as f32 * 0.5;
    Some(if dx.abs().max(dz.abs()) == 1 {
        [x, y, z]
    } else {
        [x + dx as f32 * half, y, z + dz as f32 * half]
    })
}

impl<'a> Dimension<'a> {
    pub(crate) fn title(&self) -> String {
        let save = self.save.file_name().map(OsStr::to_string_lossy);
        match save {
            Some(save) if self.name == DimensionName::Vanilla(ShaderWorld::Overworld) => {
                save.into_owned()
            }
            Some(save) => t!(
                "library.source.save_title",
                dimension = self.name.display(),
                save = save
            ),
            None => self.name.display().into_owned(),
        }
    }

    pub(crate) fn from_regions(regions: &'a Path) -> Option<Self> {
        let folder = regions.parent()?;
        let in_save = |save, name| {
            Some(Dimension {
                save,
                name,
                #[cfg(not(target_arch = "wasm32"))]
                region: regions.strip_prefix(save).ok()?,
            })
        };
        let id = folder.file_name();
        let parent = folder.parent();
        match (parent, id.and_then(OsStr::to_str)) {
            (Some(save), Some("DIM-1")) => {
                return in_save(save, DimensionName::Vanilla(ShaderWorld::Nether));
            }
            (Some(save), Some("DIM1")) => {
                return in_save(save, DimensionName::Vanilla(ShaderWorld::End));
            }
            _ => {}
        }
        if let Some(dimensions) = parent.and_then(Path::parent)
            && dimensions.file_name() == Some(OsStr::new("dimensions"))
            && let Some(save) = dimensions.parent()
        {
            let id = id?;
            let vanilla = parent.and_then(Path::file_name) == Some(OsStr::new("minecraft"));
            let name = match id.to_str() {
                Some("overworld") if vanilla => DimensionName::Vanilla(ShaderWorld::Overworld),
                Some("the_nether") if vanilla => DimensionName::Vanilla(ShaderWorld::Nether),
                Some("the_end") if vanilla => DimensionName::Vanilla(ShaderWorld::End),
                _ => DimensionName::Custom(id),
            };
            return in_save(save, name);
        }
        in_save(folder, DimensionName::Vanilla(ShaderWorld::Overworld))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_siblings_in_the_same_root_and_dimension_form_a_world() {
        let paths = [
            (0, "save/region/r.8.0.mca"),
            (0, "other.schem"),
            (1, "save/region/r.0.0.mca"),
            (0, "save/DIM-1/region/r.0.-1.mca"),
            (0, "save/region/r.0.0.mca"),
            (0, "save/DIM-1/region/r.0.0.mca"),
            (0, "loose/r.1.2.mca"),
        ];
        let groups = region_groups(paths.iter().map(|&(root, path)| (root, Path::new(path))));
        assert_eq!(groups.len(), 2);
        let overworld = &groups[&(0, Path::new("save/region"))];
        assert_eq!(overworld.members, [(0, (8, 0)), (4, (0, 0))]);
        assert_eq!(overworld.start(), 4);
        let nether = &groups[&(0, Path::new("save/DIM-1/region"))];
        assert_eq!(nether.members, [(3, (0, -1)), (5, (0, 0))]);
        assert_eq!(nether.start(), 3);
    }

    #[test]
    fn a_world_starts_near_the_origin_however_far_it_reaches() {
        let files = [i32::MIN, 0, i32::MAX].map(|x| format!("region/r.{x}.{x}.mca"));
        let groups = region_groups(files.iter().map(|path| (0, Path::new(path))));
        assert_eq!(groups[&(0, Path::new("region"))].start(), 1);
    }

    #[test]
    fn focus_uses_saved_chunks_relative_to_the_region() {
        let focus = |saved: &[(i32, i32)]| saved_focus((-1, 2), saved.iter().copied());
        assert_eq!(focus(&[]), None);
        assert_eq!(focus(&[(0, 0), (15, 16)]), Some([-256.0, 64.0, 1280.0]));
        assert_eq!(focus(&[(31, 0), (2, 25)]), Some([-472.0, 64.0, 1432.0]));
    }
}
