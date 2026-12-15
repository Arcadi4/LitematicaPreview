use std::collections::{HashMap, HashSet};

use super::{Coord, Frustum, GeometryBatch, Pipelines, TerrainPatch, tile, wgpu};
use crate::world::terrain::{MOTION_BYTES, SPAN};

const ENTER_SECONDS: f32 = 0.42;
const EXIT_SECONDS: f32 = 0.32;
pub(in crate::render) const TRAVEL: f32 = 24.0;
const CELLS: usize = (SPAN * SPAN) as usize;

pub(super) fn cell((x, _, z): Coord) -> usize {
    (x.rem_euclid(SPAN) + SPAN * z.rem_euclid(SPAN)) as usize
}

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

struct Column {
    coord: Coord,
    progress: f32,
    leaving: bool,
    terrain: Option<TerrainPatch>,
    batch: Option<GeometryBatch>,
}

impl Column {
    fn bytes(&self) -> u64 {
        self.terrain.as_ref().map_or(0, |p| p.instances.size())
            + self.batch.as_ref().map_or(0, |b| b.geometry.size())
    }
}

struct Motion {
    columns: Vec<Column>,
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
}

#[derive(Default)]
pub(super) struct Transitions {
    tiles: HashMap<Coord, Motion>,
    covers: HashMap<Coord, (TerrainPatch, f32)>,
    retained: u64,
}

impl Transitions {
    pub fn idle(&self) -> bool {
        self.tiles.is_empty() && self.covers.is_empty()
    }

    fn start(
        &mut self,
        device: &wgpu::Device,
        pipelines: &Pipelines,
        coord: Coord,
        leaving: bool,
    ) -> &mut Column {
        let motion = self.tiles.entry(tile(coord)).or_insert_with(|| {
            let (buffer, binding) = pipelines.column_motion(device);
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
                self.retained -= batch.geometry.size();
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
        });
        columns.last_mut().unwrap()
    }

    pub fn enter(&mut self, device: &wgpu::Device, pipelines: &Pipelines, coord: Coord) {
        self.start(device, pipelines, coord, false);
    }

    // Preserve stationary cut faces until the neighbouring column reaches them.
    pub fn cover(&mut self, key: Coord, previous: TerrainPatch) {
        if let Some((_, remaining)) = self.covers.get_mut(&key) {
            *remaining = ENTER_SECONDS;
            return;
        }
        let bytes = previous.instances.size();
        if self.retained + bytes <= MOTION_BYTES {
            self.retained += bytes;
            self.covers.insert(key, (previous, ENTER_SECONDS));
        }
    }

    pub fn retire(
        &mut self,
        device: &wgpu::Device,
        pipelines: &Pipelines,
        removed: &[Coord],
        batches: &mut Vec<GeometryBatch>,
    ) {
        let removed: HashSet<_> = removed.iter().copied().collect();
        for &coord in &removed {
            if let Some((cover, _)) = self.covers.remove(&tile(coord)) {
                self.retained -= cover.instances.size();
            }
            if let Some(motion) = self.tiles.get_mut(&tile(coord))
                && let Some(column) = motion.columns.iter_mut().find(|c| c.coord == coord)
            {
                column.leaving = true;
            }
        }
        for batch in batches.extract_if(.., |batch| {
            batch.coord.is_some_and(|c| removed.contains(&c))
        }) {
            let coord = batch.coord.unwrap();
            let bytes = batch.geometry.size();
            if self.retained + bytes <= MOTION_BYTES {
                self.retained += bytes;
                self.start(device, pipelines, coord, true).batch = Some(batch);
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
            self.start(device, pipelines, coord, true).terrain =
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
        if reduced_motion {
            *self = Self::default();
            return true;
        }
        self.tiles.retain(|_, motion| {
            let mut offsets = [0; CELLS * size_of::<f32>()];
            motion.columns.retain_mut(|column| {
                let step = if column.leaving {
                    -dt / EXIT_SECONDS
                } else {
                    dt / ENTER_SECONDS
                };
                column.progress = (column.progress + step).clamp(0.0, 1.0);
                let t = 1.0 - column.progress;
                if (column.leaving && t == 1.0) || (!column.leaving && t == 0.0) {
                    self.retained -= column.bytes();
                    return false;
                }
                let fraction = t * t * (3.0 - 2.0 * t);
                offsets.as_chunks_mut::<4>().0[cell(column.coord)] = fraction.to_le_bytes();
                true
            });
            if motion.columns.is_empty() {
                return false;
            }
            queue.write_buffer(&motion.buffer, 0, &offsets);
            true
        });
        self.covers.retain(|_, (cover, remaining)| {
            *remaining -= dt;
            if *remaining <= 0.0 {
                self.retained -= cover.instances.size();
            }
            *remaining > 0.0
        });
        true
    }

    pub fn binding(&self, key: Coord) -> Option<&wgpu::BindGroup> {
        self.tiles.get(&key).map(|motion| &motion.binding)
    }

    pub fn patches(&self) -> impl Iterator<Item = (&TerrainPatch, Option<&wgpu::BindGroup>, bool)> {
        self.tiles
            .values()
            .flat_map(|motion| {
                motion.columns.iter().filter_map(|column| {
                    Some((column.terrain.as_ref()?, Some(&motion.binding), true))
                })
            })
            .chain(
                self.covers
                    .iter()
                    .map(|(key, (cover, _))| (cover, self.binding(*key), false)),
            )
    }

    pub fn batches(&self) -> impl Iterator<Item = (&GeometryBatch, Option<&wgpu::BindGroup>)> {
        self.tiles.values().flat_map(|motion| {
            motion
                .columns
                .iter()
                .filter_map(|column| Some((column.batch.as_ref()?, Some(&motion.binding))))
        })
    }
}
