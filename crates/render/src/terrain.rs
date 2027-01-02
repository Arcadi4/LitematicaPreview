//! Column grid and terrain updates shared by the renderer and the region streamer.

mod batch;
#[cfg(target_arch = "wasm32")]
pub(crate) mod columns;
mod surface;
pub use batch::Terrain;
pub use surface::{Heightfield, Tile};

use std::ops::Range;
use std::sync::Arc;

use litematica_preview_core::RegionSession;

use crate::scene::{SPAN, at_layer};
use crate::settings::WorldSettings;

/// One mesh chunk coordinate in the session's chunk grid.
pub type Coord = (i32, i32, i32);

pub const WIDTH: i32 = WorldSettings::COLUMN_BLOCKS as i32;
pub const WORLD_LAYERS: (i32, i32) = RegionSession::COLUMN_LAYERS;
const SIDE: usize = WIDTH as usize;
const SECTION: usize = 16;
const SECTIONS: usize = (WORLD_LAYERS.1 - WORLD_LAYERS.0 + 1) as usize / SECTION;

// Cap temporary column geometry even during mass eviction.
pub(crate) const MOTION_BYTES: u64 = 8 << 20;

pub(crate) fn tile((x, y, z): Coord) -> Coord {
    // Center patches on grid intersections, including the world origin.
    let base = |n: i32| (n + SPAN / 2).div_euclid(SPAN) * SPAN - SPAN / 2;
    (base(x), y, base(z))
}

/// How the renderer draws a [`Patch`]; each role owns one six-vertex range of
/// `vertex_terrain` in `model.wgsl`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// A stationary tile with cut faces cancelled between resident columns.
    Merged,
    /// One closed column, drawn only while it rises or sinks, or the caps of any column.
    Column,
    /// Neighbouring cut faces an entering column cancelled, drawn until it settles.
    Seam,
}

impl Role {
    pub fn vertices(self) -> Range<u32> {
        let start = self as u32 * 6;
        start..start + 6
    }
}

pub(crate) type TextureDraw = (u32, Range<u32>);

pub(crate) struct Patch {
    pub coord: Coord,
    pub role: Role,
    pub bounds: ([f32; 3], [f32; 3]),
    pub(crate) instances: Vec<u8>,
    pub(crate) draws: Vec<TextureDraw>,
}

#[derive(Default)]
pub struct Caps<B = Vec<u8>> {
    pub(crate) instances: B,
    pub(crate) draws: Vec<(i32, TextureDraw)>,
}

impl<B> Caps<B> {
    pub(crate) fn at(&self, layer: i32) -> &[(i32, TextureDraw)] {
        at_layer(&self.draws, layer, |r| r.0)
    }
}

#[derive(Default)]
pub struct TerrainUpdate {
    pub(crate) patches: Vec<Patch>,
    pub(crate) cuts: Vec<CutUpdate>,
    pub(crate) caps: Caps,
    /// Where cuts at each layer of the new column go through solid ground.
    pub ground: Arc<Cells>,
}

impl TerrainUpdate {
    pub fn upload_bytes(&self) -> usize {
        let mut bytes: usize = self.patches.iter().map(|patch| patch.instances.len()).sum();
        bytes += self.caps.instances.len();
        bytes += self
            .cuts
            .iter()
            .flat_map(|update| &update.parts)
            .map(|part| part.indices.len())
            .sum::<usize>();
        bytes
    }
}

pub(crate) struct CutUpdate {
    pub coord: Coord,
    pub parts: Vec<CutPartUpdate>,
}

pub(crate) struct CutPartUpdate {
    pub part_index: usize,
    pub index_count: u32,
    pub indices: Vec<u8>,
}

/// Blocks of a column, by layer.
#[derive(Clone)]
pub struct Cells {
    indices: [u8; SECTIONS],
    masks: Vec<[[u16; SIDE]; SECTION]>,
}

impl Default for Cells {
    fn default() -> Self {
        Self {
            indices: [u8::MAX; SECTIONS],
            masks: Vec::new(),
        }
    }
}

impl Cells {
    pub fn is_empty(&self) -> bool {
        self.masks.is_empty()
    }

    pub fn shrink_to_fit(&mut self) {
        self.masks.shrink_to_fit();
    }

    pub fn heap_bytes(&self) -> usize {
        self.masks.capacity() * size_of::<[[u16; SIDE]; SECTION]>()
    }

    pub fn add(&mut self, layer: usize, xs: Range<usize>, zs: Range<usize>) {
        let index = &mut self.indices[layer / SECTION];
        if *index == u8::MAX {
            *index = self.masks.len() as u8;
            self.masks.push([[0; SIDE]; SECTION]);
        }
        let bits = ((1u32 << xs.end) - (1u32 << xs.start)) as u16;
        for row in &mut self.masks[*index as usize][layer % SECTION][zs] {
            *row |= bits;
        }
    }

    /// One row of bits along x for every z of the layer at `y`.
    pub fn rows(&self, y: i32) -> [u16; SIDE] {
        if !(WORLD_LAYERS.0..=WORLD_LAYERS.1).contains(&y) {
            return [0; SIDE];
        }
        let layer = (y - WORLD_LAYERS.0) as usize;
        match self.indices[layer / SECTION] {
            u8::MAX => [0; SIDE],
            index => self.masks[index as usize][layer % SECTION],
        }
    }

    pub fn contains(&self, y: i32, x: usize, z: usize) -> bool {
        self.rows(y)[z] & (1 << x) != 0
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn flat(y: i32, xs: Range<usize>, zs: Range<usize>) -> Self {
        let mut cells = Self::default();
        cells.add((y - WORLD_LAYERS.0) as usize, xs, zs);
        cells
    }
}
