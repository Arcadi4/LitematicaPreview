//! Column grid and terrain updates shared by the renderer and the region streamer.

#[cfg(not(target_arch = "wasm32"))]
use std::ops::Range;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use litematica_preview_core::RegionSession;

#[cfg(not(target_arch = "wasm32"))]
use crate::preferences::WorldSettings;

/// One mesh chunk coordinate in the session's chunk grid.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Coord = (i32, i32, i32);

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const WIDTH: i32 = WorldSettings::COLUMN_BLOCKS as i32;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const WORLD_LAYERS: (i32, i32) = RegionSession::COLUMN_LAYERS;
#[cfg(not(target_arch = "wasm32"))]
const SIDE: usize = WIDTH as usize;
#[cfg(not(target_arch = "wasm32"))]
const SECTION: usize = 16;
#[cfg(not(target_arch = "wasm32"))]
const SECTIONS: usize = (WORLD_LAYERS.1 - WORLD_LAYERS.0 + 1) as usize / SECTION;

pub(crate) const SPAN: i32 = 4;
// Cap temporary column geometry even during mass eviction.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const MOTION_BYTES: u64 = 8 << 20;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tile((x, y, z): Coord) -> Coord {
    // Center patches on grid intersections, including the world origin.
    let base = |n: i32| (n + SPAN / 2).div_euclid(SPAN) * SPAN - SPAN / 2;
    (base(x), y, base(z))
}

/// How the renderer draws a [`Patch`]; each role owns one six-vertex range of
/// `vertex_terrain` in `model.wgsl`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// A stationary tile with cut faces cancelled between resident columns.
    Merged,
    /// One closed column, drawn only while it rises or sinks, or the caps of any column.
    Column,
    /// Neighbouring cut faces an entering column cancelled, drawn until it settles.
    Seam,
}

#[cfg(not(target_arch = "wasm32"))]
impl Role {
    pub(crate) fn vertices(self) -> Range<u32> {
        let start = self as u32 * 6;
        start..start + 6
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type TextureDraw = (u32, Range<u32>);

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Patch {
    pub coord: Coord,
    pub role: Role,
    pub bounds: ([f32; 3], [f32; 3]),
    pub instances: Vec<u8>,
    pub draws: Vec<TextureDraw>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct Caps<B = Vec<u8>> {
    pub instances: B,
    pub draws: Vec<(i32, TextureDraw)>,
}

pub(crate) fn at_layer<T>(ranges: &[T], layer: i32, key: impl Fn(&T) -> i32) -> &[T] {
    let start = ranges.partition_point(|r| key(r) < layer);
    let rest = &ranges[start..];
    &rest[..rest.partition_point(|r| key(r) == layer)]
}

#[cfg(not(target_arch = "wasm32"))]
impl<B> Caps<B> {
    pub fn at(&self, layer: i32) -> &[(i32, TextureDraw)] {
        at_layer(&self.draws, layer, |r| r.0)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct TerrainUpdate {
    pub patches: Vec<Patch>,
    pub cuts: Vec<CutUpdate>,
    pub caps: Caps,
    /// Where cuts at each layer of the new column go through solid ground.
    pub ground: Arc<Cells>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct CutUpdate {
    pub coord: Coord,
    pub parts: Vec<CutPartUpdate>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct CutPartUpdate {
    pub part_index: usize,
    pub index_count: u32,
    pub indices: Vec<u8>,
}

/// Blocks of a column, by layer.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct Cells {
    indices: [u8; SECTIONS],
    masks: Vec<[[u16; SIDE]; SECTION]>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Cells {
    fn default() -> Self {
        Self {
            indices: [u8::MAX; SECTIONS],
            masks: Vec::new(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Cells {
    pub(crate) fn is_empty(&self) -> bool {
        self.masks.is_empty()
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.masks.shrink_to_fit();
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.masks.capacity() * size_of::<[[u16; SIDE]; SECTION]>()
    }

    pub(crate) fn add(&mut self, layer: usize, xs: Range<usize>, zs: Range<usize>) {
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
    pub(crate) fn rows(&self, y: i32) -> [u16; SIDE] {
        if !(WORLD_LAYERS.0..=WORLD_LAYERS.1).contains(&y) {
            return [0; SIDE];
        }
        let layer = (y - WORLD_LAYERS.0) as usize;
        match self.indices[layer / SECTION] {
            u8::MAX => [0; SIDE],
            index => self.masks[index as usize][layer % SECTION],
        }
    }

    pub(crate) fn contains(&self, y: i32, x: usize, z: usize) -> bool {
        self.rows(y)[z] & (1 << x) != 0
    }

    #[cfg(test)]
    pub(crate) fn flat(y: i32, xs: Range<usize>, zs: Range<usize>) -> Self {
        let mut cells = Self::default();
        cells.add((y - WORLD_LAYERS.0) as usize, xs, zs);
        cells
    }
}
