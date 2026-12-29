#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::Frustum;
#[cfg(not(target_arch = "wasm32"))]
use super::{Coord, GeometryBatch, Pipelines, TerrainPatch, tile, wgpu};
#[cfg(not(target_arch = "wasm32"))]
use crate::terrain::MOTION_BYTES;
use crate::terrain::SPAN;

#[cfg(not(target_arch = "wasm32"))]
const ENTER_SECONDS: f32 = 0.42;
#[cfg(not(target_arch = "wasm32"))]
const EXIT_SECONDS: f32 = 0.32;
/// Blocks a [`ColumnTransition::Rise`] column travels while it fades.
const TRAVEL: f32 = 24.0;

/// How a streamed column enters and leaves the scene. Both tint the moving
/// column with the boundary fog colour, so it condenses out of the haze.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColumnTransition {
    /// Slides up from below while fading in; sinks while fading out.
    #[default]
    Rise,
    /// Blocks appear in place, spreading from settled neighbours in an
    /// irregular front; leaving columns recede toward them.
    Grow,
}

impl ColumnTransition {
    pub const ALL: [ColumnTransition; 2] = [ColumnTransition::Rise, ColumnTransition::Grow];

    /// Shader-uniform `[style, travel]`; see `Environment::motion` in model.wgsl.
    pub(in crate::render) fn uniform(self) -> [f32; 2] {
        match self {
            ColumnTransition::Rise => [0.0, TRAVEL],
            ColumnTransition::Grow => [1.0, 0.0],
        }
    }

    /// Grow reveals a column's hollow interior through its missing blocks,
    /// so it draws in-flight columns' inner faces too.
    pub(in crate::render) fn shows_interior(self) -> bool {
        self == ColumnTransition::Grow
    }
}

const STRIDE: usize = (SPAN + 2) as usize;
pub(in crate::render) const UNIFORM_BYTES: usize = STRIDE * STRIDE * size_of::<f32>();

pub(super) fn in_view(
    frustum: &Frustum,
    (mut min, max): ([f32; 3], [f32; 3]),
    moving: bool,
) -> bool {
    if moving {
        min[1] -= TRAVEL;
    }
    frustum.intersects_aabb(min, max)
}

#[cfg(not(target_arch = "wasm32"))]
struct Column {
    coord: Coord,
    progress: f32,
    leaving: bool,
    terrain: Option<TerrainPatch>,
    seam: Option<TerrainPatch>,
    batch: Option<GeometryBatch>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Column {
    fn bytes(&self) -> u64 {
        [&self.terrain, &self.seam]
            .into_iter()
            .flatten()
            .map(|p| p.instances.size())
            .sum::<u64>()
            + self.batch.as_ref().map_or(0, GeometryBatch::bytes)
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct Motion {
    columns: Vec<Column>,
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(super) struct Transitions {
    tiles: HashMap<Coord, Motion>,
    active: HashSet<Coord>,
    dirty: HashSet<Coord>,
    travel: HashMap<Coord, f32>,
    retained: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Transitions {
    pub fn idle(&self) -> bool {
        self.active.is_empty()
    }

    pub fn has_tiles(&self) -> bool {
        !self.tiles.is_empty()
    }

    pub fn moving(&self, coord: Coord) -> bool {
        self.active.contains(&tile(coord))
            && self
                .tiles
                .get(&tile(coord))
                .is_some_and(|motion| motion.columns.iter().any(|column| column.coord == coord))
    }

    /// How far the column is from settled: 0 at rest, 1 out of sight.
    pub fn displacement(&self, coord: Coord) -> f32 {
        self.travel.get(&coord).copied().unwrap_or(0.0)
    }

    /// Whether this column or one of its horizontal neighbours is in flight.
    pub fn near(&self, (x, y, z): Coord) -> bool {
        self.moving((x, y, z))
            || [(-1, 0), (1, 0), (0, -1), (0, 1)]
                .into_iter()
                .any(|(dx, dz)| self.moving((x + dx, y, z + dz)))
    }

    fn start(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipelines: &Pipelines,
        coord: Coord,
        leaving: bool,
    ) -> &mut Column {
        self.active.insert(tile(coord));
        let motion = self.tiles.entry(tile(coord)).or_insert_with(|| {
            let (buffer, binding) = pipelines.column_motion(device, queue);
            Motion {
                columns: Vec::new(),
                buffer,
                binding,
            }
        });
        let columns = &mut motion.columns;
        if let Some(index) = columns.iter().position(|c| c.coord == coord) {
            let column = &mut columns[index];
            if let Some(batch) = column.batch.take() {
                self.retained -= batch.bytes();
            }
            // A leaving column's neighbours already show their own cut faces.
            if leaving && let Some(seam) = column.seam.take() {
                self.retained -= seam.instances.size();
            }
            column.leaving = leaving;
            return column;
        }
        columns.push(Column {
            coord,
            progress: if leaving { 1.0 } else { 0.0 },
            leaving,
            batch: None,
            terrain: None,
            seam: None,
        });
        columns.last_mut().unwrap()
    }

    pub fn enter(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipelines: &Pipelines,
        coord: Coord,
    ) {
        self.start(device, queue, pipelines, coord, false);
    }

    /// Keeps the neighbouring cut faces an entering column cancelled until it
    /// settles; see [`Role::Seam`].
    pub fn seam(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, patch: &mut super::Patch) {
        let Some(column) = self.tiles.get_mut(&tile(patch.coord)).and_then(|m| {
            m.columns
                .iter_mut()
                .find(|c| c.coord == patch.coord && !c.leaving)
        }) else {
            return;
        };
        let seam = TerrainPatch::upload(device, queue, patch);
        self.retained += seam.instances.size();
        if let Some(previous) = column.seam.replace(seam) {
            self.retained -= previous.instances.size();
        }
    }

    pub fn retire(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipelines: &Pipelines,
        removed: &[Coord],
        batches: &mut Vec<GeometryBatch>,
    ) {
        let removed: HashSet<_> = removed.iter().copied().collect();
        for &coord in &removed {
            if self.travel.contains_key(&coord)
                || self.active.contains(&tile(coord))
                    && self.tiles[&tile(coord)]
                        .columns
                        .iter()
                        .any(|column| column.coord == coord)
            {
                self.start(device, queue, pipelines, coord, true);
            }
        }
        for batch in batches.extract_if(.., |batch| {
            batch.coord.is_some_and(|c| removed.contains(&c))
        }) {
            let coord = batch.coord.unwrap();
            let bytes = batch.bytes();
            if self.retained + bytes <= MOTION_BYTES {
                self.retained += bytes;
                self.start(device, queue, pipelines, coord, true).batch = Some(batch);
            }
        }
    }

    pub fn column(
        &mut self,
        device: &wgpu::Device,
        pipelines: &Pipelines,
        patch: &mut super::Patch,
        queue: &wgpu::Queue,
    ) {
        let bytes = patch.instances.len() as u64;
        let coord = patch.coord;
        let existing = self
            .tiles
            .get_mut(&tile(coord))
            .and_then(|m| m.columns.iter_mut().find(|c| c.coord == coord));
        if let Some(column) = existing {
            if column.terrain.is_some() {
                return;
            }
            if self.retained + bytes > MOTION_BYTES {
                column.progress = if column.leaving { 0.0 } else { 1.0 };
                return;
            }
            column.terrain = Some(TerrainPatch::upload(device, queue, patch));
        } else if self.retained + bytes <= MOTION_BYTES {
            self.start(device, queue, pipelines, coord, true).terrain =
                Some(TerrainPatch::upload(device, queue, patch));
        } else {
            return;
        }
        self.retained += bytes;
    }

    pub fn advance(&mut self, queue: &wgpu::Queue, dt: f32, reduced_motion: bool) -> bool {
        if self.idle() {
            return false;
        }
        let dt = if reduced_motion { 1.0 } else { dt };
        self.active.retain(|key| {
            let motion = self.tiles.get_mut(key).unwrap();
            motion.columns.retain_mut(|column| {
                let step = if column.leaving {
                    -dt / EXIT_SECONDS
                } else {
                    dt / ENTER_SECONDS
                };
                column.progress = (column.progress + step).clamp(0.0, 1.0);
                let t = 1.0 - column.progress;
                let (x, y, z) = column.coord;
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        self.dirty.insert(tile((x + dx, y, z + dz)));
                    }
                }
                if column.leaving && t == 1.0 {
                    self.travel.remove(&column.coord);
                } else {
                    self.travel.insert(column.coord, t * t * (3.0 - 2.0 * t));
                }
                if (column.leaving && t == 1.0) || (!column.leaving && t == 0.0) {
                    self.retained -= column.bytes();
                    return false;
                }
                true
            });
            !motion.columns.is_empty()
        });
        for key @ (x, y, z) in self.dirty.drain() {
            let Some(motion) = self.tiles.get(&key) else {
                continue;
            };
            let mut occupied = false;
            let mut offsets = [0; UNIFORM_BYTES];
            for (i, slot) in offsets.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let dx = (i % STRIDE) as i32 - 1;
                let dz = (i / STRIDE) as i32 - 1;
                let value = self.travel.get(&(x + dx, y, z + dz));
                occupied |= value.is_some() && (0..SPAN).contains(&dx) && (0..SPAN).contains(&dz);
                *slot = value.copied().unwrap_or(-1.0).to_le_bytes();
            }
            if occupied {
                queue.write_buffer(&motion.buffer, 0, &offsets);
            } else {
                self.tiles.remove(&key);
            }
        }
        true
    }

    pub fn binding(&self, key: Coord) -> Option<&wgpu::BindGroup> {
        self.tiles.get(&key).map(|motion| &motion.binding)
    }

    fn in_flight(&self) -> impl Iterator<Item = (&Column, &wgpu::BindGroup)> {
        self.active.iter().flat_map(|key| {
            let motion = &self.tiles[key];
            motion
                .columns
                .iter()
                .map(move |column| (column, &motion.binding))
        })
    }

    pub fn seams(&self) -> impl Iterator<Item = (&TerrainPatch, &wgpu::BindGroup)> {
        self.in_flight()
            .filter_map(|(column, binding)| Some((column.seam.as_ref()?, binding)))
    }

    /// Columns in flight with their tile motion. Entering columns' batches
    /// stay in the scene; only leaving ones are retained here.
    pub fn columns(
        &self,
    ) -> impl Iterator<
        Item = (
            Coord,
            Option<&TerrainPatch>,
            Option<&GeometryBatch>,
            &wgpu::BindGroup,
        ),
    > {
        self.in_flight().map(|(column, binding)| {
            (
                column.coord,
                column.terrain.as_ref(),
                column.batch.as_ref(),
                binding,
            )
        })
    }

    pub fn batches(&self) -> impl Iterator<Item = (&GeometryBatch, Option<&wgpu::BindGroup>)> {
        self.in_flight()
            .filter_map(|(column, binding)| Some((column.batch.as_ref()?, Some(binding))))
    }
}
