//! Reversible batching of Core's opaque, tiled block faces. Atlas, cutout and
//! blended geometry stays in its original per-chunk draw order.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use litematica_preview_core::{CutGroup, CutSide, MeshBatch, MeshPart, PreviewInfo, VERTEX_STRIDE};

use super::{Coord, WIDTH, WORLD_LAYERS};

const HEIGHT: i32 = WORLD_LAYERS.1 - WORLD_LAYERS.0 + 1;
const SPAN: i32 = 4;

pub(crate) struct Patch {
    pub coord: Coord,
    pub bounds: ([f32; 3], [f32; 3]),
    pub instances: Vec<u8>,
    pub draws: Vec<(u32, Range<u32>)>,
}

#[derive(Default)]
pub(crate) struct TerrainUpdate {
    pub patches: Vec<Patch>,
    pub cuts: Vec<CutUpdate>,
}

pub(crate) struct CutUpdate {
    pub coord: Coord,
    pub part_index: usize,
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
        let mut chunk = Chunk::extract(coord, batch);
        if chunk.faces.is_empty() && chunk.cut_parts.is_empty() {
            return TerrainUpdate::default();
        }
        let mut cuts = Vec::new();
        for side in 0..4 {
            let at = neighbour(coord, side);
            if let Some(other) = self.chunks.get_mut(&at) {
                chunk.cover(coord, side, other, &mut cuts);
                self.replaced
                    .add(other.cover(at, side ^ 1, &chunk, &mut cuts));
            }
        }
        self.replaced.add(chunk.replaced);
        self.retained += chunk.bytes();
        let mut dirty = HashSet::new();
        self.mark(coord, &chunk, &mut dirty);
        self.chunks.insert(coord, chunk);
        TerrainUpdate {
            patches: self.rebuild(dirty),
            cuts,
        }
    }

    pub fn remove(&mut self, coords: &[Coord]) -> TerrainUpdate {
        let mut dirty = HashSet::new();
        for &coord in coords {
            if let Some(chunk) = self.chunks.remove(&coord) {
                self.replaced.subtract(chunk.replaced);
                self.retained -= chunk.bytes();
                self.mark(coord, &chunk, &mut dirty);
            }
        }
        let mut cuts = Vec::new();
        for &coord in coords {
            for side in 0..4 {
                let at = neighbour(coord, side);
                if let Some(other) = self.chunks.get_mut(&at) {
                    self.replaced
                        .subtract(other.restore(at, side ^ 1, &mut cuts));
                }
            }
        }
        TerrainUpdate {
            patches: self.rebuild(dirty),
            cuts,
        }
    }

    // Limit re-uploads and keep frustum tests local even in dense terrain.
    fn tile((x, y, z): Coord) -> Coord {
        let base = |n: i32| (n + SPAN / 2).div_euclid(SPAN) * SPAN - SPAN / 2;
        (base(x), y, base(z))
    }

    fn mark(&self, coord: Coord, chunk: &Chunk, dirty: &mut HashSet<Coord>) {
        if chunk.faces.is_empty() {
            return;
        }
        dirty.insert(Self::tile(coord));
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
                dirty.insert(Self::tile(other));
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

struct Chunk {
    faces: Box<[Quad]>,
    cuts: [Vec<u16>; 4],
    cut_masks: HashMap<(usize, CutGroup), Vec<u16>>,
    cut_parts: Vec<CutPart>,
    replaced: Counts,
}

struct CutPart {
    part_index: usize,
    side: usize,
    group: CutGroup,
    cells: Vec<CutCell>,
    original: Vec<u8>,
    hidden: usize,
}

#[derive(Clone, Copy, Default)]
struct CutCell {
    row: u16,
    bit: u16,
}

impl CutCell {
    fn decode(batch: &MeshBatch, bytes: &[u8], (x, _, z): Coord, side: usize) -> Self {
        let (axis, column, horizontal) = if side < 2 { (0, x, z) } else { (2, z, x) };
        let plane = (column + (side & 1) as i32) * WIDTH;
        // The two windings of a water wall share a cell. Its top can slope
        // or fall below half a block, so only the bottom identifies the row.
        let low = |axis: usize| {
            let offset = axis * 2;
            let value = bytes
                .as_chunks::<VERTEX_STRIDE>()
                .0
                .iter()
                .map(|v| u16::from_le_bytes([v[offset], v[offset + 1]]))
                .min()
                .unwrap();
            let position = batch.origin[axis] + f32::from(value) * (batch.extent[axis] / 65535.0);
            (position + 0.5).round() as i32
        };
        let row = low(1) - WORLD_LAYERS.0;
        let cell = low(2 - axis) - horizontal * WIDTH;
        if !(0..HEIGHT).contains(&row) || !(0..WIDTH).contains(&cell) || low(axis) != plane {
            return Self::default();
        }
        Self {
            row: row as u16,
            bit: 1 << cell,
        }
    }
}

impl Chunk {
    fn bytes(&self) -> usize {
        size_of_val(&*self.faces)
            + self
                .cuts
                .iter()
                .map(|mask| size_of_val(mask.as_slice()))
                .sum::<usize>()
            + self
                .cut_masks
                .values()
                .map(|mask| size_of_val(mask.as_slice()))
                .sum::<usize>()
            + size_of_val(self.cut_parts.as_slice())
            + self
                .cut_parts
                .iter()
                .map(|part| size_of_val(part.cells.as_slice()) + part.original.len())
                .sum::<usize>()
    }

    fn extract(coord: Coord, batch: &mut MeshBatch) -> Self {
        let mut faces = Vec::new();
        let mut cuts: [Vec<u16>; 4] = Default::default();
        let mut kept = 0;
        let mut replaced = Counts::default();
        let stride = batch.vertex_stride as usize;
        let original = batch.geometry.len();
        // Beyond this range f32 no longer distinguishes half-block corners.
        let aligned = batch
            .origin
            .iter()
            .chain(&batch.info.max)
            .all(|p| p.abs() < 8_388_608.0);
        batch.parts.retain_mut(|part| {
            let start = part.vertex_offset;
            let end = (part.index_offset + (part.index_count * part.index_size) as usize)
                .next_multiple_of(4);
            // Core emits independent, uniformly tinted quads for opaque repeat
            // materials. Atlas slot zero also contains arbitrary model geometry.
            if aligned
                && part.alpha_mode == 0
                && part.texture_index != 0
                && stride == VERTEX_STRIDE
                && part.vertex_count.is_multiple_of(4)
                && part.index_count == part.vertex_count / 4 * 6
            {
                let vertices = &batch.geometry[start..part.index_offset];
                for bytes in vertices.as_chunks::<{ 4 * VERTEX_STRIDE }>().0 {
                    let face = Quad::decode(bytes, batch.origin, batch.extent, part.texture_index);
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
        batch.info.part_count = batch.parts.len() as u32;
        replaced.quads = faces.len();
        replaced.bytes = original - kept + replaced.parts * size_of::<MeshPart>();
        let mut chunk = Self {
            faces: faces.into_boxed_slice(),
            cuts,
            cut_masks: HashMap::new(),
            cut_parts: Vec::new(),
            replaced,
        };
        if aligned && stride == VERTEX_STRIDE {
            chunk.extract_cuts(coord, batch);
        }
        chunk
    }

    // Part indices must refer to the compacted batch uploaded to the GPU.
    fn extract_cuts(&mut self, coord: Coord, batch: &MeshBatch) {
        for (part_index, part) in batch.parts.iter().enumerate() {
            let side = match part.cut_side {
                CutSide::NegX => 0,
                CutSide::PosX => 1,
                CutSide::NegZ => 2,
                CutSide::PosZ => 3,
                CutSide::None => continue,
            };
            if part.alpha_mode != 2 || part.cut_group == CutGroup::None {
                continue;
            }
            let mask = self
                .cut_masks
                .entry((side, part.cut_group))
                .or_insert_with(|| vec![0; HEIGHT as usize]);
            let cells = batch.geometry[part.vertex_offset..part.index_offset]
                .as_chunks::<{ 4 * VERTEX_STRIDE }>()
                .0
                .iter()
                .map(|bytes| {
                    let cell = CutCell::decode(batch, bytes, coord, side);
                    mask[cell.row as usize] |= cell.bit;
                    cell
                })
                .collect();
            let end = part.index_offset + (part.index_count * part.index_size) as usize;
            self.cut_parts.push(CutPart {
                part_index,
                side,
                group: part.cut_group,
                cells,
                original: batch.geometry[part.index_offset..end].to_vec(),
                hidden: 0,
            });
        }
    }

    fn cover(
        &mut self,
        coord: Coord,
        side: usize,
        other: &Chunk,
        updates: &mut Vec<CutUpdate>,
    ) -> Counts {
        let mut hidden = Counts::default();
        let opaque = &other.cuts[side ^ 1];
        for part in self.cut_parts.iter_mut().filter(|part| part.side == side) {
            let same = other.cut_masks.get(&(side ^ 1, part.group));
            if same.is_none() && opaque.is_empty() {
                continue;
            }
            let covered = |cell: &CutCell| {
                let row = cell.row as usize;
                (opaque.get(row).copied().unwrap_or(0) | same.map_or(0, |mask| mask[row]))
                    & cell.bit
                    != 0
            };
            let Some(first) = part.cells.iter().position(covered) else {
                continue;
            };
            let quad_bytes = part.original.len() / part.cells.len();
            let mut indices = Vec::new();
            indices.extend_from_slice(&part.original[..first * quad_bytes]);
            for (i, cell) in part.cells.iter().enumerate().skip(first + 1) {
                if !covered(cell) {
                    indices.extend_from_slice(&part.original[i * quad_bytes..][..quad_bytes]);
                }
            }
            part.hidden = part.cells.len() - indices.len() / quad_bytes;
            hidden.quads += part.hidden;
            hidden.parts += usize::from(indices.is_empty());
            updates.push(CutUpdate {
                coord,
                part_index: part.part_index,
                indices,
            });
        }
        self.replaced.add(hidden);
        hidden
    }

    fn restore(&mut self, coord: Coord, side: usize, updates: &mut Vec<CutUpdate>) -> Counts {
        let mut restored = Counts::default();
        for part in &mut self.cut_parts {
            if part.side != side || part.hidden == 0 {
                continue;
            }
            restored.quads += part.hidden;
            restored.parts += usize::from(part.hidden == part.cells.len());
            part.hidden = 0;
            updates.push(CutUpdate {
                coord,
                part_index: part.part_index,
                indices: part.original.clone(),
            });
        }
        self.replaced.subtract(restored);
        restored
    }

    fn visible(&self, coord: Coord, masks: [&[u16]; 4], out: &mut Vec<Quad>) {
        for &face in &self.faces {
            let Some((side, base)) = face.cut(coord) else {
                out.push(face);
                continue;
            };
            let mask = masks[side];
            if mask.is_empty() {
                out.push(face);
                continue;
            }
            // Opposite greedy rectangles need not have the same subdivision.
            let bits = face.row_bits(base[0]);
            for v in face.lo[1]..face.hi[1] {
                let mut exposed = bits & !mask[(v - base[1]) as usize];
                while exposed != 0 {
                    let start = exposed.trailing_zeros();
                    let end = start + (exposed >> start).trailing_ones();
                    out.push(Quad {
                        lo: [base[0] + start as i32, v],
                        hi: [base[0] + end as i32, v + 1],
                        ..face
                    });
                    exposed &= (u32::MAX << end) as u16;
                }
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
    fn decode(bytes: &[u8], origin: [f32; 3], extent: [f32; 3], texture: u32) -> Self {
        let normal = bytes[16..20].try_into().unwrap();
        let tint = bytes[20..24].try_into().unwrap();
        let [axis, u, v] = axes(normal);
        let position = |corner: usize, axis: usize| {
            let i = corner * VERTEX_STRIDE + axis * 2;
            let p = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
            (origin[axis] + f32::from(p) * (extent[axis] / 65535.0) + 0.5).round() as i32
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

    fn row_bits(self, origin: i32) -> u16 {
        ((1_u32 << (self.hi[0] - origin)) - (1_u32 << (self.lo[0] - origin))) as u16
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
    fn pack(coord: Coord, faces: &[Quad]) -> Self {
        let mut instances = Vec::with_capacity(24 * faces.len());
        let mut draws: Vec<(u32, Range<u32>)> = Vec::new();
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for (i, face) in faces.iter().enumerate() {
            let [n, u, v] = axes(face.normal);
            let mut corner = [0.0; 3];
            corner[n] = face.plane as f32 - 0.5;
            corner[u] = face.lo[0] as f32 - 0.5;
            corner[v] = face.lo[1] as f32 - 0.5;
            for axis in 0..3 {
                min[axis] = min[axis].min(corner[axis]);
                max[axis] = max[axis].max(corner[axis]);
                instances.extend_from_slice(&corner[axis].to_le_bytes());
            }
            for (index, axis) in [u, v].into_iter().enumerate() {
                max[axis] = max[axis].max(face.hi[index] as f32 - 0.5);
                let length = (face.hi[index] - face.lo[index]) as u16;
                instances.extend_from_slice(&length.to_le_bytes());
            }
            instances.extend_from_slice(&face.normal);
            instances.extend_from_slice(&face.tint);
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
            bounds: (min, max),
            instances,
            draws,
        }
    }
}

#[cfg(test)]
mod tests;
