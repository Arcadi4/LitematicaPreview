//! Where a preview comes from: a file, or a demo embedded in the executable.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use litematica_shaderpack::source::World as ShaderWorld;

use crate::browse_thumbnail::{FileVersion, file_version};
use crate::preview;
use crate::resources::{self, Demo};

/// One previewable schematic or region.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    File(PathBuf),
    Demo(Demo),
    /// A region of a built-in dimension, by region coordinates.
    Woodlands(ShaderWorld, (i32, i32)),
}

impl From<PathBuf> for Source {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}

impl Source {
    pub(crate) fn title(&self) -> String {
        match self {
            Self::File(path) => path
                .file_stem()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            Self::Demo(demo) => demo.info().name.into(),
            Self::Woodlands(dimension, (x, z)) => {
                t!(
                    "library.source.region_title",
                    dimension = resources::dimension_name(*dimension),
                    x = x,
                    z = z
                )
            }
        }
    }

    pub(crate) fn location(&self) -> String {
        match self {
            Self::File(path) => path.display().to_string(),
            Self::Demo(demo) => t!("library.source.demo", author = demo.info().author),
            Self::Woodlands(..) => t!("library.source.world").into(),
        }
    }

    /// Region coordinates, for a source that belongs to a [`World`]. A loose `.mca` file has
    /// none and previews on its own.
    pub(crate) fn region(&self) -> Option<(i32, i32)> {
        match self {
            Self::File(path) => region_directory(path).and_then(|_| region_coord(path)),
            Self::Demo(_) => None,
            Self::Woodlands(_, region) => Some(*region),
        }
    }

    pub(crate) fn world(&self) -> Option<World> {
        self.region()?;
        match self {
            Self::File(path) => region_directory(path).map(|path| World::Folder(path.to_owned())),
            Self::Demo(_) => None,
            Self::Woodlands(dimension, _) => Some(World::Woodlands(*dimension)),
        }
    }

    /// The dimension whose shader programs draw this source.
    pub(crate) fn shader_world(&self) -> ShaderWorld {
        if let Self::Woodlands(dimension, _) = self {
            return *dimension;
        }
        self.world()
            .as_ref()
            .and_then(World::dimension)
            .map_or(ShaderWorld::Overworld, |dimension| {
                dimension.name.shader_world()
            })
    }

    /// `None` when the file is gone. Built-in sources never change.
    pub(crate) fn version(&self) -> io::Result<Option<FileVersion>> {
        match self {
            Self::File(path) => file_version(path),
            Self::Demo(_) | Self::Woodlands(..) => Ok(Some(FileVersion::default())),
        }
    }

    pub(crate) fn open(&self) -> Result<Box<dyn Read>, String> {
        Ok(match self {
            Self::File(path) => {
                Box::new(File::open(path).map_err(|error| {
                    t!("library.error.read", path = path.display(), error = error)
                })?)
            }
            Self::Demo(demo) => Box::new(demo.info().bytes),
            Self::Woodlands(dimension, region) => {
                Box::new(Cursor::new(resources::woodlands(*dimension, *region)?))
            }
        })
    }

    pub(crate) fn read(
        &self,
        current: impl Fn() -> Result<(), String>,
    ) -> Result<Cow<'static, [u8]>, String> {
        Ok(match self {
            Self::File(path) => Cow::Owned(preview::read_schematic(path, current)?),
            Self::Demo(demo) => Cow::Borrowed(demo.info().bytes),
            Self::Woodlands(dimension, region) => {
                Cow::Owned(resources::woodlands(*dimension, *region)?)
            }
        })
    }
}

/// A Minecraft dimension whose regions stream as one preview.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum World {
    /// The dimension's `region` directory.
    Folder(PathBuf),
    Woodlands(ShaderWorld),
}

impl World {
    pub(crate) fn contains(&self, source: &Source) -> bool {
        match (self, source) {
            (Self::Folder(directory), Source::File(path)) => {
                path.parent() == Some(directory) && source.region().is_some()
            }
            (Self::Woodlands(own), Source::Woodlands(dimension, _)) => own == dimension,
            _ => false,
        }
    }

    /// On disk, the save's folder name follows the dimension's name outside the Overworld.
    pub(crate) fn title(&self) -> String {
        let Some(dimension) = self.dimension() else {
            return match self {
                Self::Folder(_) => t!("library.source.regions").into(),
                Self::Woodlands(dimension) => resources::dimension_name(*dimension).into(),
            };
        };
        let save = dimension.save.file_name().map(OsStr::to_string_lossy);
        match save {
            Some(save) if dimension.name == DimensionName::Vanilla(ShaderWorld::Overworld) => {
                save.into_owned()
            }
            Some(save) => t!(
                "library.source.save_title",
                dimension = dimension.name.display(),
                save = save
            ),
            None => dimension.name.display().into_owned(),
        }
    }

    /// Where the region folder sits in its save, for a world on disk.
    pub(crate) fn dimension(&self) -> Option<Dimension<'_>> {
        let Self::Folder(regions) = self else {
            return None;
        };
        let folder = regions.parent()?;
        let in_save = |save, name| {
            Some(Dimension {
                save,
                name,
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
        // `<save>/dimensions/<namespace>/<dimension>/region`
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

    pub(crate) fn location(&self) -> String {
        match self {
            Self::Folder(directory) => directory.display().to_string(),
            Self::Woodlands(_) => t!("library.source.world").into(),
        }
    }

    /// Identity of every region. Minecraft rewrites region files in place, which leaves the
    /// directory's own metadata unchanged.
    pub(crate) fn version(&self) -> Result<FileVersion, String> {
        let mut version = FileVersion::default();
        let Self::Folder(directory) = self else {
            return Ok(version);
        };
        let inspect = |error| {
            t!(
                "library.error.inspect",
                path = directory.display(),
                error = error
            )
        };
        for entry in fs::read_dir(directory).map_err(inspect)? {
            let path = entry.map_err(inspect)?.path();
            if region_coord(&path).is_some()
                && let Some(file) = file_version(&path).map_err(inspect)?
            {
                version = version.merge(file);
            }
        }
        Ok(version)
    }
}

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

    fn shader_world(self) -> ShaderWorld {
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
    pub(crate) region: &'a Path,
}

/// The `region` folder that `path` is a region of.
pub(crate) fn region_folder(path: &Path) -> Option<&Path> {
    region_directory(path).filter(|_| region_coord(path).is_some())
}

fn region_directory(path: &Path) -> Option<&Path> {
    path.parent().filter(|parent| {
        parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("region"))
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_vanilla_nether_and_end_have_shader_programs_of_their_own() {
        for (path, expected) in [
            ("save/region/r.0.0.mca", ShaderWorld::Overworld),
            ("save/DIM-1/region/r.0.0.mca", ShaderWorld::Nether),
            ("save/DIM1/region/r.0.0.mca", ShaderWorld::End),
            (
                "save/dimensions/minecraft/overworld/region/r.0.0.mca",
                ShaderWorld::Overworld,
            ),
            (
                "save/dimensions/minecraft/the_nether/region/r.0.0.mca",
                ShaderWorld::Nether,
            ),
            (
                "save/dimensions/minecraft/the_end/region/r.0.0.mca",
                ShaderWorld::End,
            ),
            (
                "save/dimensions/example/caves/region/r.0.0.mca",
                ShaderWorld::Overworld,
            ),
            (
                "save/dimensions/example/the_end/region/r.0.0.mca",
                ShaderWorld::Overworld,
            ),
            ("save/DIM-1/r.0.0.mca", ShaderWorld::Overworld),
            ("save/DIM-1/region/house.schem", ShaderWorld::Overworld),
        ] {
            assert_eq!(Source::File(path.into()).shader_world(), expected, "{path}");
        }
    }

    #[test]
    fn demo_regions_at_the_origin_have_distinct_content_keys() {
        use crate::browse_thumbnail::{ThumbnailSource, content_hash};

        let mut keys = std::collections::HashSet::new();
        for dimension in resources::DIMENSIONS {
            let source = Source::Woodlands(dimension, (0, 0));
            assert_eq!(source.shader_world(), dimension);
            let key = content_hash(&source.read(|| Ok(())).unwrap());
            let thumbnail = ThumbnailSource::open(source).unwrap().unwrap();
            assert_eq!(thumbnail.key(), key);
            assert!(keys.insert(key));
        }
    }
}
