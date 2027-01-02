use std::borrow::Cow;
use std::ffi::OsStr;
use std::path::Path;

use litematica_shaderpack::source::World as ShaderWorld;

use crate::resources;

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
