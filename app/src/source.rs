//! Where a preview comes from: a file, or a demo embedded in the executable.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use crate::browse_thumbnail::{FileVersion, file_version};
use crate::preview;
use crate::resources::{self, Demo};

/// One previewable schematic or region.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    File(PathBuf),
    Demo(Demo),
    /// A region of the built-in Woodlands world, by region coordinates.
    Woodlands((i32, i32)),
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
            Self::Demo(demo) => {
                let info = demo.info();
                format!("{} by {}", info.name, info.author)
            }
            Self::Woodlands((x, z)) => format!("r.{x}.{z}"),
        }
    }

    pub(crate) fn location(&self) -> String {
        match self {
            Self::File(path) => path.display().to_string(),
            Self::Demo(_) => "Built-in schematic".into(),
            Self::Woodlands(_) => "Built-in world".into(),
        }
    }

    /// Region coordinates, for a source that belongs to a [`World`]. A loose `.mca` file has
    /// none and previews on its own.
    pub(crate) fn region(&self) -> Option<(i32, i32)> {
        match self {
            Self::File(path) => region_directory(path).and_then(|_| region_coord(path)),
            Self::Demo(_) => None,
            Self::Woodlands(region) => Some(*region),
        }
    }

    pub(crate) fn world(&self) -> Option<World> {
        self.region()?;
        match self {
            Self::File(path) => region_directory(path).map(|path| World::Folder(path.to_owned())),
            Self::Demo(_) => None,
            Self::Woodlands(_) => Some(World::Woodlands),
        }
    }

    /// `None` when the file is gone. Built-in sources never change.
    pub(crate) fn version(&self) -> io::Result<Option<FileVersion>> {
        match self {
            Self::File(path) => file_version(path),
            Self::Demo(_) | Self::Woodlands(_) => Ok(Some(FileVersion::default())),
        }
    }

    pub(crate) fn open(&self) -> Result<Box<dyn Read>, String> {
        Ok(match self {
            Self::File(path) => Box::new(
                File::open(path)
                    .map_err(|error| format!("Unable to read {}: {error}", path.display()))?,
            ),
            Self::Demo(demo) => Box::new(demo.info().bytes),
            Self::Woodlands(region) => Box::new(Cursor::new(resources::woodlands(*region)?)),
        })
    }

    pub(crate) fn read(
        &self,
        current: impl Fn() -> Result<(), String>,
    ) -> Result<Cow<'static, [u8]>, String> {
        Ok(match self {
            Self::File(path) => Cow::Owned(preview::read_schematic(path, current)?),
            Self::Demo(demo) => Cow::Borrowed(demo.info().bytes),
            Self::Woodlands(region) => Cow::Owned(resources::woodlands(*region)?),
        })
    }
}

/// A Minecraft dimension whose regions stream as one preview.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum World {
    /// The dimension's `region` directory.
    Folder(PathBuf),
    Woodlands,
}

impl World {
    pub(crate) fn contains(&self, source: &Source) -> bool {
        match (self, source) {
            (Self::Folder(directory), Source::File(path)) => {
                path.parent() == Some(directory) && source.region().is_some()
            }
            (Self::Woodlands, Source::Woodlands(_)) => true,
            _ => false,
        }
    }

    /// The world or dimension folder above `region/`, or a generic name when it has none.
    pub(crate) fn title(&self) -> String {
        match self {
            Self::Folder(directory) => directory
                .parent()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "Anvil regions".into()),
            Self::Woodlands => "Woodlands".into(),
        }
    }

    pub(crate) fn location(&self) -> String {
        match self {
            Self::Folder(directory) => directory.display().to_string(),
            Self::Woodlands => "Built-in world".into(),
        }
    }

    /// Identity of every region. Minecraft rewrites region files in place, which leaves the
    /// directory's own metadata unchanged.
    pub(crate) fn version(&self) -> Result<FileVersion, String> {
        let mut version = FileVersion::default();
        let Self::Folder(directory) = self else {
            return Ok(version);
        };
        let inspect = |error| format!("Unable to inspect {}: {error}", directory.display());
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
