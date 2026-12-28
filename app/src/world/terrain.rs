//! Reversible batching of Core's opaque, tiled block faces. Atlas, cutout and
//! blended geometry stays in its original per-chunk draw order, and so does
//! everything in the shader layout, which has no tiled faces.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use litematica_preview_core::{
    CutGroup, CutSide, MeshBatch, MeshPart, PartClass, PreviewInfo, SHADER_VERTEX_STRIDE,
    VERTEX_STRIDE,
};

use super::surface::Cells;
use super::{Coord, WIDTH, WORLD_LAYERS};

const HEIGHT: i32 = WORLD_LAYERS.1 - WORLD_LAYERS.0 + 1;
pub(crate) const SPAN: i32 = 4;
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
    pub(crate) fn vertices(self) -> Range<u32> {
        let start = self as u32 * 6;
        start..start + 6
    }
}

pub(crate) type TextureDraw = (u32, Range<u32>);

pub(crate) struct Patch {
    pub coord: Coord,
    pub role: Role,
    pub bounds: ([f32; 3], [f32; 3]),
    pub instances: Vec<u8>,
    pub draws: Vec<TextureDraw>,
}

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

impl<B> Caps<B> {
    pub fn at(&self, layer: i32) -> &[(i32, TextureDraw)] {
        at_layer(&self.draws, layer, |r| r.0)
    }
}

#[derive(Default)]
pub(crate) struct TerrainUpdate {
    pub patches: Vec<Patch>,
    pub cuts: Vec<CutUpdate>,
    pub caps: Caps,
    /// Where cuts at each layer of the new column go through solid ground.
    pub ground: Arc<Cells>,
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

#[derive(Clone, Copy, Default)]
struct Counts {
    bytes: usize,
    quads: usize,
    parts: usize,
}

impl Counts {
    fn add(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.quads += other.quads;
        self.parts += other.parts;
    }

    fn subtract(&mut self, other: Self) {
        self.bytes -= other.bytes;
        self.quads -= other.quads;
        self.parts -= other.parts;
    }
}

#[derive(Default)]
pub(super) struct Terrain {
    chunks: HashMap<Coord, Chunk>,
    patches: HashMap<Coord, Counts>,
    replaced: Counts,
    rendered: Counts,
    retained: usize,
    scratch: Vec<Quad>,
}

impl Terrain {
    pub fn resident_bytes(&self, core: usize) -> usize {
        core - self.replaced.bytes
            + self.retained
            + self.rendered.bytes
            + self.scratch.capacity() * size_of::<Quad>()
    }

    pub fn geometry_bytes(&self, coord: Coord, core: usize) -> usize {
        let Some(chunk) = self.chunks.get(&coord) else {
            return core;
        };
        // Shared draws may shrink or grow when a neighbour is released. Count
        // only the unshared storage here and reconcile after the patch rebuild.
        core - chunk.replaced.bytes + chunk.bytes()
    }

    pub fn info(&self, mut info: PreviewInfo) -> PreviewInfo {
        info.triangle_count =
            info.triangle_count - 2 * self.replaced.quads as u64 + 2 * self.rendered.quads as u64;
        info.part_count = info.part_count - self.replaced.parts as u32 + self.rendered.parts as u32;
        info
    }

    pub fn insert(&mut self, coord: Coord, batch: &mut MeshBatch) -> TerrainUpdate {
        let (chunk, caps) = Chunk::extract(coord, batch);
        let isolated = chunk.isolated();
        if isolated && chunk.cap_bytes == 0 {
            return TerrainUpdate::default();
        }
        self.replaced.add(chunk.replaced);
        self.retained += chunk.bytes();
        if isolated {
            self.chunks.insert(coord, chunk);
            return TerrainUpdate {
                caps,
                ..TerrainUpdate::default()
            };
        }
        let mut dirty = HashSet::new();
        if !chunk.faces.is_empty() {
            self.mark(coord, &chunk, &mut dirty);
        }
        let seam = self.seam(coord, &chunk);
        let has_faces = !chunk.faces.is_empty();
        self.chunks.insert(coord, chunk);
        let mut updates = if dirty.is_empty() {
            Vec::new()
        } else {
            self.rebuild(dirty)
        };
        if has_faces {
            updates.push(Patch::column(coord, &self.chunks[&coord]));
        }
        if !seam.instances.is_empty() {
            updates.push(seam);
        }
        let cuts = self.cut_updates_near(coord);
        TerrainUpdate {
            patches: updates,
            cuts,
            caps,
            ground: Arc::default(),
        }
    }

    fn seam(&mut self, coord: Coord, chunk: &Chunk) -> Patch {
        self.scratch.clear();
        for (side, mask) in chunk.cuts.iter().enumerate() {
            if mask.is_empty() {
                continue;
            }
            let at = neighbour(coord, side);
            if let Some(other) = self.chunks.get(&at) {
                other.cut_faces(at, side ^ 1, mask, &mut self.scratch);
            }
        }
        merge(&mut self.scratch, 0);
        merge(&mut self.scratch, 1);
        let mut patch = Patch::pack(coord, &self.scratch);
        patch.role = Role::Seam;
        patch
    }

    pub fn remove(&mut self, coords: &[Coord]) -> TerrainUpdate {
        let mut dirty = HashSet::new();
        let mut leaving = Vec::new();
        let mut remaining = MOTION_BYTES as usize;
        let mut affected = HashSet::new();
        let mut cuts = Vec::new();
        for &coord in coords {
            if let Some(chunk) = self.chunks.remove(&coord) {
                self.replaced.subtract(chunk.replaced);
                self.retained -= chunk.bytes();
                if chunk.isolated() {
                    continue;
                }
                if !chunk.faces.is_empty() {
                    self.mark(coord, &chunk, &mut dirty);
                }
                if !chunk.cut_parts.is_empty() {
                    cuts.push(chunk.full_cut_update(coord));
                }
                affected.insert(coord);
                for side in 0..4 {
                    affected.insert(neighbour(coord, side));
                }
                let bytes = chunk.faces.len() * 24;
                if !chunk.faces.is_empty() && bytes <= remaining {
                    remaining -= bytes;
                    leaving.push(Patch::column(coord, &chunk));
                }
            }
        }
        let mut updates = if dirty.is_empty() {
            Vec::new()
        } else {
            self.rebuild(dirty)
        };
        updates.append(&mut leaving);
        for at in affected {
            if let Some(chunk) = self.chunks.get(&at)
                && !chunk.cut_parts.is_empty()
            {
                cuts.push(self.cut_update(at, chunk));
            }
        }
        if self.chunks.is_empty() {
            self.scratch = Vec::new();
        }
        TerrainUpdate {
            patches: updates,
            cuts,
            caps: Caps::default(),
            ground: Arc::default(),
        }
    }

    fn cut_updates_near(&self, coord: Coord) -> Vec<CutUpdate> {
        let mut coords = vec![coord];
        for side in 0..4 {
            coords.push(neighbour(coord, side));
        }
        coords
            .into_iter()
            .filter_map(|at| {
                let chunk = self.chunks.get(&at)?;
                (!chunk.cut_parts.is_empty()).then(|| self.cut_update(at, chunk))
            })
            .collect()
    }

    fn cut_update(&self, coord: Coord, chunk: &Chunk) -> CutUpdate {
        let mut parts = Vec::with_capacity(chunk.cut_parts.len());
        for part in &chunk.cut_parts {
            let other = self.chunks.get(&neighbour(coord, part.side));
            let opaque = other.map_or(&[][..], |chunk| chunk.cuts[part.side ^ 1].as_slice());
            let same = other
                .and_then(|chunk| chunk.cut_masks[part.side ^ 1].get(&part.group))
                .map_or(&[][..], Vec::as_slice);
            let quad_bytes = 6 * part.index_size;
            let mut indices = Vec::with_capacity(part.original.len());
            let mut index_count = 0;
            for (quad, cell) in part.quads.iter().enumerate() {
                let covered = cell.bits != 0
                    && ((mask_bits(opaque, cell.row, cell.bits)
                        | mask_bits(same, cell.row, cell.bits))
                        & cell.bits)
                        == cell.bits;
                if covered {
                    continue;
                }
                indices.extend_from_slice(&part.original[quad * quad_bytes..][..quad_bytes]);
                index_count += 6;
            }
            parts.push(CutPartUpdate {
                part_index: part.part_index,
                index_count,
                indices,
            });
        }
        CutUpdate { coord, parts }
    }

    fn mark(&self, coord: Coord, chunk: &Chunk, dirty: &mut HashSet<Coord>) {
        dirty.insert(tile(coord));
        for side in 0..4 {
            if chunk.cuts[side].is_empty() {
                continue;
            }
            let other = neighbour(coord, side);
            if self
                .chunks
                .get(&other)
                .is_some_and(|chunk| !chunk.cuts[side ^ 1].is_empty())
            {
                dirty.insert(tile(other));
            }
        }
    }

    fn rebuild(&mut self, dirty: HashSet<Coord>) -> Vec<Patch> {
        let mut updates = Vec::with_capacity(dirty.len());
        for coord @ (x, y, z) in dirty {
            self.scratch.clear();
            for cx in x..x + SPAN {
                for cz in z..z + SPAN {
                    let at = (cx, y, cz);
                    if let Some(chunk) = self.chunks.get(&at) {
                        let masks = std::array::from_fn(|side| {
                            self.chunks
                                .get(&neighbour(at, side))
                                .map_or(&[][..], |other| &other.cuts[side ^ 1])
                        });
                        chunk.visible(at, masks, &mut self.scratch);
                    }
                }
            }
            merge(&mut self.scratch, 0);
            merge(&mut self.scratch, 1);
            let patch = Patch::pack(coord, &self.scratch);
            if let Some(old) = self.patches.remove(&coord) {
                self.rendered.subtract(old);
            }
            if !patch.instances.is_empty() {
                let counts = Counts {
                    bytes: patch.instances.len() + size_of_val(patch.draws.as_slice()),
                    parts: patch.draws.len(),
                    quads: self.scratch.len(),
                };
                self.rendered.add(counts);
                self.patches.insert(coord, counts);
            }
            updates.push(patch);
        }
        updates
    }
}

fn neighbour((x, y, z): Coord, side: usize) -> Coord {
    let (dx, dz) = [(-1, 0), (1, 0), (0, -1), (0, 1)][side];
    (x + dx, y, z + dz)
}

fn batch_bytes(batch: &MeshBatch) -> usize {
    batch.geometry.len() + size_of_val(batch.parts.as_slice()) + size_of_val(batch.caps.as_slice())
}

fn tiled(part: &MeshPart) -> bool {
    part.alpha_mode == 0
        && part.texture_index != 0
        && part.liquid.is_none()
        && part.vertex_count.is_multiple_of(4)
        && part.index_count == part.vertex_count / 4 * 6
}

impl Caps {
    fn extract(coord: Coord, batch: &mut MeshBatch) -> Self {
        let mut ranges = Vec::new();
        let mut quads = 0;
        let mut next_part = 0;
        let mut removed = 0;
        // Core orders cap ranges by part, then layer. Remap before compacting the parts.
        batch.caps.retain_mut(|range| {
            if tiled(&batch.parts[range.part]) {
                quads += range.index_count as usize / 6;
                ranges.push(*range);
                return false;
            }
            while next_part < range.part {
                removed += usize::from(tiled(&batch.parts[next_part]));
                next_part += 1;
            }
            range.part -= removed;
            true
        });
        ranges.sort_unstable_by_key(|r| (r.layer, batch.parts[r.part].texture_index));
        let mut instances = Vec::with_capacity(quads * 24);
        let mut draws: Vec<(i32, TextureDraw)> = Vec::with_capacity(ranges.len());
        let mut first = 0;
        for range in ranges {
            let part = &batch.parts[range.part];
            let texture = part.texture_index;
            let start = part.vertex_offset + range.first_index as usize / 6 * 4 * VERTEX_STRIDE;
            let count = range.index_count / 6;
            let end = start + count as usize * 4 * VERTEX_STRIDE;
            for vertices in batch.geometry[start..end]
                .as_chunks::<{ 4 * VERTEX_STRIDE }>()
                .0
            {
                Quad::decode(vertices, VERTEX_STRIDE, batch.origin, batch.extent, texture)
                    .pack(coord, &mut instances);
            }
            if let Some((layer, (slot, draw))) = draws.last_mut()
                && (*layer, *slot) == (range.layer, texture)
            {
                draw.end += count;
            } else {
                draws.push((range.layer, (texture, first..first + count)));
            }
            first += count;
        }
        Self { instances, draws }
    }
}

struct Chunk {
    faces: Box<[Quad]>,
    cuts: [Vec<u16>; 4],
    cut_masks: [HashMap<CutGroup, Vec<u16>>; 4],
    cut_parts: Vec<CutPart>,
    cap_bytes: usize,
    replaced: Counts,
}

struct CutPart {
    part_index: usize,
    side: usize,
    group: CutGroup,
    index_size: usize,
    quads: Vec<CutQuad>,
    original: Vec<u8>,
}

struct CutQuad {
    row: usize,
    bits: u16,
}

impl Chunk {
    fn bytes(&self) -> usize {
        self.cap_bytes
            + size_of_val(&*self.faces)
            + self
                .cuts
                .iter()
                .map(|mask| size_of_val(mask.as_slice()))
                .sum::<usize>()
            + self
                .cut_masks
                .iter()
                .flat_map(HashMap::values)
                .map(|mask| size_of_val(mask.as_slice()))
                .sum::<usize>()
            + self
                .cut_parts
                .iter()
                .map(|part| {
                    size_of::<CutPart>()
                        + part.quads.len() * size_of::<CutQuad>()
                        + part.original.len()
                })
                .sum::<usize>()
    }

    /// Whether no neighbour changes when this column loads or leaves.
    fn isolated(&self) -> bool {
        self.faces.is_empty()
            && self.cut_parts.is_empty()
            && self.cuts.iter().all(|mask| mask.is_empty())
    }

    fn extract(coord: Coord, batch: &mut MeshBatch) -> (Self, Caps) {
        let mut faces = Vec::new();
        let mut kept = 0;
        let mut replaced = Counts::default();
        let stride = batch.vertex_stride as usize;
        let original = batch_bytes(batch);
        // Core meshes absolute f32 positions before quantizing. Outside the
        // half-block range, keep its batches intact rather than guessing which
        // corners collapsed and cancelling the wrong cut faces.
        let aligned = batch
            .origin
            .iter()
            .chain(&batch.info.max)
            .all(|p| p.abs() < 8_388_608.0);
        let compact = aligned && stride == VERTEX_STRIDE;
        let shaded = aligned && stride == SHADER_VERTEX_STRIDE;
        let caps = if compact {
            Caps::extract(coord, batch)
        } else {
            Caps::default()
        };
        let mut cuts = if shaded {
            closed_walls(coord, batch)
        } else {
            Default::default()
        };
        batch.parts.retain_mut(|part| {
            let start = part.vertex_offset;
            let end = (part.index_offset + (part.index_count * part.index_size) as usize)
                .next_multiple_of(4);
            if compact && tiled(part) {
                if part.cap {
                    return false;
                }
                let vertices = &batch.geometry[start..part.index_offset];
                for bytes in vertices.as_chunks::<{ 4 * VERTEX_STRIDE }>().0 {
                    let face = Quad::decode(
                        bytes,
                        VERTEX_STRIDE,
                        batch.origin,
                        batch.extent,
                        part.texture_index,
                    );
                    if let Some((side, base)) = face.cut(coord) {
                        let mask = &mut cuts[side];
                        if mask.is_empty() {
                            mask.resize(HEIGHT as usize, 0);
                        }
                        let bits = face.row_bits(base[0]);
                        for v in face.lo[1]..face.hi[1] {
                            mask[(v - base[1]) as usize] |= bits;
                        }
                    }
                    faces.push(face);
                }
                replaced.parts += 1;
                batch.vertex_count -= part.vertex_count;
                batch.index_count -= part.index_count;
                return false;
            }
            if kept != start {
                batch.geometry.copy_within(start..end, kept);
                part.index_offset -= start - kept;
                part.vertex_offset = kept;
            }
            kept += end - start;
            true
        });
        batch.geometry.truncate(kept);
        batch.info.triangle_count = u64::from(batch.index_count / 3);
        batch.info.part_count -= replaced.parts as u32;
        replaced.quads = faces.len();
        replaced.bytes = original - batch_bytes(batch);
        let mut cut_masks: [HashMap<CutGroup, Vec<u16>>; 4] = Default::default();
        let mut cut_parts = Vec::new();
        if compact || shaded {
            for (part_index, part) in batch.parts.iter().enumerate() {
                if part.cap {
                    break;
                }
                if part.alpha_mode != 2
                    || part.cut_group == CutGroup::None
                    || !part.vertex_count.is_multiple_of(4)
                    || part.index_count != part.vertex_count / 4 * 6
                    || !matches!(part.index_size, 2 | 4)
                {
                    continue;
                }
                let Some(expected_side) = cut_side_index(part.cut_side) else {
                    continue;
                };
                let end = part.index_offset + (part.index_count * part.index_size) as usize;
                let Some(original) = batch.geometry.get(part.index_offset..end) else {
                    continue;
                };
                let first = part.vertex_offset;
                let mut quads = Vec::with_capacity((part.vertex_count / 4) as usize);
                for quad in 0..(part.vertex_count / 4) as usize {
                    let at = first + quad * 4 * stride;
                    let cell = batch.geometry.get(at..at + 4 * stride).and_then(|bytes| {
                        let face = Quad::decode(
                            bytes,
                            stride,
                            batch.origin,
                            batch.extent,
                            part.texture_index,
                        );
                        cut_cell(&face, coord, expected_side)
                    });
                    let Some((row, bits)) = cell else {
                        quads.push(CutQuad { row: 0, bits: 0 });
                        continue;
                    };
                    let mask = cut_masks[expected_side]
                        .entry(part.cut_group)
                        .or_insert_with(|| vec![0; HEIGHT as usize]);
                    mask[row] |= bits;
                    quads.push(CutQuad { row, bits });
                }
                cut_parts.push(CutPart {
                    part_index,
                    side: expected_side,
                    group: part.cut_group,
                    index_size: part.index_size as usize,
                    quads,
                    original: original.to_vec(),
                });
            }
        }
        // Core counts the rows. The faces of a cut change with every layer, and counting those would
        // unload columns while a cut moves. A cut through a world only has a top.
        let exposed = batch
            .shaded_caps
            .as_ref()
            .map_or(0, |caps| caps.largest_cut()[0]);
        let chunk = Self {
            faces: faces.into_boxed_slice(),
            cuts,
            cut_masks,
            cut_parts,
            cap_bytes: caps.instances.len() + size_of_val(caps.draws.as_slice()) + exposed,
            replaced,
        };
        (chunk, caps)
    }

    fn full_cut_update(&self, coord: Coord) -> CutUpdate {
        let parts = self
            .cut_parts
            .iter()
            .map(|part| CutPartUpdate {
                part_index: part.part_index,
                index_count: part.quads.len() as u32 * 6,
                indices: part.original.clone(),
            })
            .collect();
        CutUpdate { coord, parts }
    }

    fn visible(&self, coord: Coord, masks: [&[u16]; 4], out: &mut Vec<Quad>) {
        for &face in &self.faces {
            match face.cut(coord) {
                Some((side, base)) if !masks[side].is_empty() => {
                    face.split(base, masks[side], false, out);
                }
                _ => out.push(face),
            }
        }
    }

    /// The parts of this column's cut faces on `side` that `mask` covers.
    fn cut_faces(&self, coord: Coord, side: usize, mask: &[u16], out: &mut Vec<Quad>) {
        for &face in &self.faces {
            if let Some((cut, base)) = face.cut(coord)
                && cut == side
            {
                face.split(base, mask, true, out);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Quad {
    texture: u32,
    tint: [u8; 4],
    normal: [u8; 4],
    plane: i32,
    lo: [i32; 2],
    hi: [i32; 2],
}

impl Quad {
    /// `bytes` holds four compact vertices `stride` bytes apart; whatever follows the compact
    /// attributes is ignored.
    fn decode(
        bytes: &[u8],
        stride: usize,
        origin: [f32; 3],
        extent: [f32; 3],
        texture: u32,
    ) -> Self {
        let normal = bytes[16..20].try_into().unwrap();
        let tint = bytes[20..24].try_into().unwrap();
        let [axis, u, v] = axes(normal);
        let position = |corner: usize, axis: usize| {
            grid_position(&bytes[corner * stride..], origin, extent, axis).round() as i32
        };
        let a = [position(0, u), position(0, v)];
        let b = [position(2, u), position(2, v)];
        Self {
            texture,
            tint,
            normal,
            plane: position(0, axis),
            lo: [a[0].min(b[0]), a[1].min(b[1])],
            hi: [a[0].max(b[0]), a[1].max(b[1])],
        }
    }

    fn pack(self, (x, _, z): Coord, instances: &mut Vec<u8>) -> ([i32; 3], [usize; 2]) {
        let [n, u, v] = axes(self.normal);
        let mut corner = [0; 3];
        corner[n] = self.plane;
        corner[u] = self.lo[0];
        corner[v] = self.lo[1];
        // Keep the column origin separate until the shader subtracts the camera origin.
        instances.extend_from_slice(&x.to_le_bytes());
        instances.extend_from_slice(&z.to_le_bytes());
        instances.push((corner[0] - x * WIDTH) as u8);
        instances.push((corner[2] - z * WIDTH) as u8);
        instances.extend_from_slice(&(corner[1] as i16).to_le_bytes());
        for i in 0..2 {
            let length = (self.hi[i] - self.lo[i]) as u16;
            instances.extend_from_slice(&length.to_le_bytes());
        }
        instances.extend_from_slice(&self.normal);
        instances.extend_from_slice(&self.tint);
        (corner, [u, v])
    }

    fn row_bits(self, origin: i32) -> u16 {
        ((1_u32 << (self.hi[0] - origin)) - (1_u32 << (self.lo[0] - origin))) as u16
    }

    /// Splits a cut face into the row runs `mask` covers, or leaves exposed
    /// when `covered` is false. Opposite greedy rectangles need not have the
    /// same subdivision.
    fn split(self, base: [i32; 2], mask: &[u16], covered: bool, out: &mut Vec<Quad>) {
        let bits = self.row_bits(base[0]);
        for v in self.lo[1]..self.hi[1] {
            let row = mask[(v - base[1]) as usize];
            let mut selected = bits & if covered { row } else { !row };
            while selected != 0 {
                let start = selected.trailing_zeros();
                let end = start + (selected >> start).trailing_ones();
                out.push(Quad {
                    lo: [base[0] + start as i32, v],
                    hi: [base[0] + end as i32, v + 1],
                    ..self
                });
                selected &= (u32::MAX << end) as u16;
            }
        }
    }

    fn cut(self, (x, _, z): Coord) -> Option<(usize, [i32; 2])> {
        let (side, n, u) = if self.normal[0] != 0 {
            (0, x, z)
        } else if self.normal[2] != 0 {
            (2, z, x)
        } else {
            return None;
        };
        let positive = usize::from(self.normal[side] == 127);
        (self.plane == (n + positive as i32) * WIDTH)
            .then_some((side + positive, [u * WIDTH, WORLD_LAYERS.0]))
    }
}

fn axes(normal: [u8; 4]) -> [usize; 3] {
    if normal[0] != 0 {
        [0, 2, 1]
    } else if normal[1] != 0 {
        [1, 0, 2]
    } else {
        [2, 0, 1]
    }
}

/// Where a compact vertex lies along `axis`, with whole numbers at block edges.
fn grid_position(vertex: &[u8], origin: [f32; 3], extent: [f32; 3], axis: usize) -> f32 {
    let i = axis * 2;
    let p = u16::from_le_bytes([vertex[i], vertex[i + 1]]);
    origin[axis] + f32::from(p) * (extent[axis] / 65535.0) + 0.5
}

/// The boundary cells that opaque faces of a batch in the shader layout close completely, by
/// side. They hide a neighbour's translucent faces as tiled terrain does.
fn closed_walls(coord: Coord, batch: &MeshBatch) -> [Vec<u16>; 4] {
    let mut cuts: [Vec<u16>; 4] = Default::default();
    for part in &batch.parts {
        if part.alpha_mode != 0 || part.liquid.is_some() || part.class != PartClass::Terrain {
            continue;
        }
        let vertices = &batch.geometry[part.vertex_offset..part.index_offset];
        for bytes in vertices.as_chunks::<{ 4 * SHADER_VERTEX_STRIDE }>().0 {
            let Some((side, row, bits)) = closed_cell(bytes, batch, coord) else {
                continue;
            };
            let mask = &mut cuts[side];
            if mask.is_empty() {
                mask.resize(HEIGHT as usize, 0);
            }
            mask[row] |= bits;
        }
    }
    cuts
}

/// The side, row and bits of the boundary cell that a quad covers from edge to edge.
fn closed_cell(bytes: &[u8], batch: &MeshBatch, coord: Coord) -> Option<(usize, usize, u16)> {
    // Wider than a quantization step of the tallest column, narrower than a model pixel.
    const TOLERANCE: f32 = 1.0 / 64.0;
    // SNORM8 stores -1 as 129.
    if !matches!(bytes[16..19], [127 | 129, 0, 0] | [0, 0, 127 | 129]) {
        return None;
    }
    let (origin, extent) = (batch.origin, batch.extent);
    let face = Quad::decode(bytes, SHADER_VERTEX_STRIDE, origin, extent, 0);
    let (side, [first, _]) = face.cut(coord)?;
    let vertices = bytes.as_chunks::<SHADER_VERTEX_STRIDE>().0;
    let whole = vertices.iter().all(|vertex| {
        (0..3).all(|axis| {
            let position = grid_position(vertex, origin, extent, axis);
            (position - position.round()).abs() < TOLERANCE
        })
    });
    // Models may reach out of their own column.
    if !whole || face.lo[0] < first || face.hi[0] > first + WIDTH {
        return None;
    }
    let (row, bits) = cut_cell(&face, coord, side)?;
    Some((side, row, bits))
}

fn cut_side_index(side: CutSide) -> Option<usize> {
    match side {
        CutSide::NegX => Some(0),
        CutSide::PosX => Some(1),
        CutSide::NegZ => Some(2),
        CutSide::PosZ => Some(3),
        CutSide::None => None,
    }
}

fn cut_cell(face: &Quad, (x, _, z): Coord, side: usize) -> Option<(usize, u16)> {
    let (axis, chunk_axis, horizontal) = if side < 2 { (0, x, z) } else { (2, z, x) };
    if face.normal[axis] == 0 {
        return None;
    }
    let plane = (chunk_axis + i32::from(side % 2 == 1)) * WIDTH;
    if face.plane != plane {
        return None;
    }
    let base = [horizontal * WIDTH, WORLD_LAYERS.0];
    let row = face.lo[1] - base[1];
    if !(0..HEIGHT).contains(&row) || face.hi[1] - face.lo[1] != 1 {
        return None;
    }
    let bits = face.row_bits(base[0]);
    (bits != 0).then_some((row as usize, bits))
}

fn mask_bits(mask: &[u16], row: usize, bits: u16) -> u16 {
    mask.get(row).copied().unwrap_or(0) & bits
}

fn merge(faces: &mut Vec<Quad>, axis: usize) {
    let cross = 1 - axis;
    let key = |q: &Quad| {
        (
            q.texture,
            q.normal,
            q.plane,
            q.tint,
            q.lo[cross],
            q.hi[cross],
        )
    };
    faces.sort_unstable_by_key(|q| (key(q), q.lo[axis]));
    faces.dedup_by(|next, prev| {
        if prev.hi[axis] == next.lo[axis] && key(prev) == key(next) {
            prev.hi[axis] = next.hi[axis];
            true
        } else {
            false
        }
    });
}

impl Patch {
    // Translating a merged rectangle would also move its stationary neighbours.
    // Use the original closed column only while it is in flight.
    fn column(coord: Coord, chunk: &Chunk) -> Self {
        let mut patch = Self::pack(coord, &chunk.faces);
        patch.role = Role::Column;
        patch
    }

    fn pack(coord: Coord, faces: &[Quad]) -> Self {
        let mut instances = Vec::with_capacity(24 * faces.len());
        let mut draws: Vec<TextureDraw> = Vec::new();
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for (i, face) in faces.iter().enumerate() {
            let (corner, axes) = face.pack(coord, &mut instances);
            for axis in 0..3 {
                let value = corner[axis] as f32 - 0.5;
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
            }
            for (index, axis) in axes.into_iter().enumerate() {
                max[axis] = max[axis].max(face.hi[index] as f32 - 0.5);
            }
            if let Some((texture, range)) = draws.last_mut()
                && *texture == face.texture
            {
                range.end += 1;
            } else {
                draws.push((face.texture, i as u32..i as u32 + 1));
            }
        }
        Self {
            coord,
            role: Role::Merged,
            bounds: (min, max),
            instances,
            draws,
        }
    }
}

#[cfg(test)]
#[path = "terrain/tests.rs"]
pub(crate) mod tests;
