use std::collections::{HashMap, HashSet, VecDeque};

use super::{Coord, GeometryBatch, Patch, Pipelines, TerrainPatch, tile, wgpu};
use crate::world::terrain::SPAN;

const ENTER_SECONDS: f32 = 0.26;
const EXIT_SECONDS: f32 = 0.18;
// Keep the temporary geometry bounded even during mass eviction.
const RETAINED_BYTES: u64 = 8 << 20;
const CELLS: usize = (SPAN * SPAN) as usize;

pub(super) fn cell((x, _, z): Coord) -> usize {
    (x.rem_euclid(SPAN) + SPAN * z.rem_euclid(SPAN)) as usize
}

struct Fade {
    visible: [f32; CELLS],
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
}

impl Fade {
    fn new(device: &wgpu::Device, pipelines: &Pipelines, initial: f32) -> Self {
        let (buffer, binding) = pipelines.column_fade(device);
        Self {
            visible: [initial; _],
            buffer,
            binding,
        }
    }

    fn advance(&mut self, queue: &wgpu::Queue, delta: f32, target: f32) -> bool {
        let mut bytes = [0; CELLS * size_of::<f32>()];
        let mut moving = false;
        for (p, output) in self.visible.iter_mut().zip(bytes.as_chunks_mut::<4>().0) {
            *p = (*p + delta).clamp(0.0, 1.0);
            moving |= *p != target;
            let t = *p;
            *output = (1.0 - t * t * (3.0 - 2.0 * t)).to_le_bytes();
        }
        if moving {
            queue.write_buffer(&self.buffer, 0, &bytes);
        }
        moving
    }
}

// A replaced patch can span both departing and retained columns. Only the
// departing cells of this version may contribute pixels to the viewport.
struct Departure {
    tile: Coord,
    fade: Fade,
    patch: Option<TerrainPatch>,
    batches: Vec<GeometryBatch>,
    bytes: u64,
}

#[derive(Default)]
pub(super) struct Transitions {
    incoming: HashMap<Coord, Fade>,
    outgoing: VecDeque<Departure>,
    covers: HashMap<Coord, (TerrainPatch, f32)>,
    retained: u64,
}

impl Transitions {
    pub fn idle(&self) -> bool {
        self.incoming.is_empty() && self.outgoing.is_empty() && self.covers.is_empty()
    }

    pub fn enter(&mut self, device: &wgpu::Device, pipelines: &Pipelines, coord: Coord) {
        let key = tile(coord);
        let index = cell(coord);
        let mut start = 0.0_f32;
        for old in self.outgoing.iter_mut().filter(|old| old.tile == key) {
            start = start.max(std::mem::take(&mut old.fade.visible[index]));
        }
        let fade = self
            .incoming
            .entry(key)
            .or_insert_with(|| Fade::new(device, pipelines, 1.0));
        fade.visible[index] = start;
    }

    // A newly merged column has already culled its neighbours' cut faces.
    // Keep those faces behind the dissolve until the new surface covers them.
    pub fn cover(&mut self, key: Coord, previous: TerrainPatch) {
        if let Some((_, remaining)) = self.covers.get_mut(&key) {
            *remaining = ENTER_SECONDS;
            return;
        }
        let bytes = previous.instances.size();
        if self.retained + bytes <= RETAINED_BYTES {
            self.retained += bytes;
            self.covers.insert(key, (previous, ENTER_SECONDS));
        }
    }

    pub fn retire(
        &mut self,
        device: &wgpu::Device,
        pipelines: &Pipelines,
        removed: &[Coord],
        replacements: &[Patch],
        patches: &mut HashMap<Coord, TerrainPatch>,
        batches: &mut Vec<GeometryBatch>,
    ) {
        let removed: HashSet<_> = removed.iter().copied().collect();
        let mut tiles = HashMap::new();
        let departure = |key| Departure {
            tile: key,
            fade: Fade::new(device, pipelines, 0.0),
            patch: None,
            batches: Vec::new(),
            bytes: 0,
        };
        for patch in replacements {
            if let Some(previous) = patches.remove(&patch.coord) {
                let mut old = departure(patch.coord);
                old.bytes = previous.instances.size();
                old.patch = Some(previous);
                tiles.insert(patch.coord, old);
            }
        }
        for batch in batches.extract_if(.., |batch| {
            batch.coord.is_some_and(|c| removed.contains(&c))
        }) {
            let key = tile(batch.coord.unwrap());
            let old = tiles.entry(key).or_insert_with(|| departure(key));
            old.bytes += batch.geometry.size();
            old.batches.push(batch);
        }
        for coord in removed {
            let key = tile(coord);
            if let Some((cover, _)) = self.covers.remove(&key) {
                self.retained -= cover.instances.size();
            }
            let start = self.incoming.get_mut(&key).map_or(1.0, |fade| {
                std::mem::replace(&mut fade.visible[cell(coord)], 1.0)
            });
            if let Some(old) = tiles.get_mut(&key) {
                old.fade.visible[cell(coord)] = start;
            }
        }
        for old in tiles.into_values() {
            if old.fade.visible.iter().all(|&p| p == 0.0) {
                continue;
            }
            if old.bytes <= RETAINED_BYTES {
                self.retained += old.bytes;
                self.outgoing.push_back(old);
            }
        }
        while self.retained > RETAINED_BYTES {
            self.retained -= self.outgoing.pop_front().unwrap().bytes;
        }
    }

    pub fn advance(&mut self, queue: &wgpu::Queue, dt: f32, reduced_motion: bool) -> bool {
        if self.idle() {
            return false;
        }
        if reduced_motion {
            *self = Self::default();
        } else {
            self.incoming
                .retain(|_, fade| fade.advance(queue, dt / ENTER_SECONDS, 1.0));
            self.covers.retain(|_, (cover, remaining)| {
                *remaining -= dt;
                if *remaining <= 0.0 {
                    self.retained -= cover.instances.size();
                }
                *remaining > 0.0
            });
            self.outgoing.retain_mut(|old| {
                let moving = old.fade.advance(queue, -dt / EXIT_SECONDS, 0.0);
                if !moving {
                    self.retained -= old.bytes;
                }
                moving
            });
        }
        true
    }

    pub fn binding(&self, key: Coord) -> Option<&wgpu::BindGroup> {
        self.incoming.get(&key).map(|fade| &fade.binding)
    }

    pub fn patches(&self) -> impl Iterator<Item = (&TerrainPatch, Option<&wgpu::BindGroup>)> {
        self.outgoing
            .iter()
            .filter_map(|old| Some((old.patch.as_ref()?, Some(&old.fade.binding))))
            .chain(
                self.covers
                    .iter()
                    .map(|(key, (cover, _))| (cover, self.binding(*key))),
            )
    }

    pub fn batches(&self) -> impl Iterator<Item = (&GeometryBatch, Option<&wgpu::BindGroup>)> {
        self.outgoing.iter().flat_map(|old| {
            old.batches
                .iter()
                .map(|batch| (batch, Some(&old.fade.binding)))
        })
    }
}
