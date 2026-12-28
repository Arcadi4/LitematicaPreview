//! Chunk grid shared by the renderer and the native region streamer.

use litematica_preview_core::RegionSession;

use crate::preferences::WorldSettings;

// On the web this file is the entire world module.
#[cfg(target_arch = "wasm32")]
#[path = "surface.rs"]
pub(crate) mod surface;
#[cfg(target_arch = "wasm32")]
#[path = "terrain.rs"]
pub(crate) mod terrain;

/// One mesh chunk coordinate in the session's chunk grid.
pub(super) type Coord = (i32, i32, i32);
pub(super) type Column = (i32, i32);

pub(super) const WIDTH: i32 = WorldSettings::COLUMN_BLOCKS as i32;
pub(super) const WORLD_LAYERS: (i32, i32) = RegionSession::COLUMN_LAYERS;
