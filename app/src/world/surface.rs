//! One upper surface per block for camera anchoring. The stream owns the
//! tiles; cursor rays never read GPU data or keep mesh batches alive.

use std::collections::HashMap;

use litematica_preview_core::{MeshBatch, VERTEX_STRIDE};

use super::{Column, Coord, WIDTH, WORLD_LAYERS};

const SIDE: usize = WIDTH as usize;
// The streamed -64..319 layer band fits in i16 at 1/64 block resolution.
// Rounding also removes the small UNORM16 error at full block faces.
const SCALE: f32 = 64.0;
const EMPTY: i16 = i16::MIN;

pub(super) struct Tile([i16; SIDE * SIDE]);

impl Tile {
    pub(super) fn extract((cx, _, cz): Coord, batch: &MeshBatch) -> Option<Box<Self>> {
        // RegionSession packs compact, independent block quads. A greedy
        // face may cover many cells; vertices alone miss its interior.
        debug_assert_eq!(batch.vertex_stride as usize, VERTEX_STRIDE);
        let scale = batch.extent.map(|v| v / f32::from(u16::MAX));
        let x0 = batch.origin[0] - cx as f32 * WIDTH as f32;
        let z0 = batch.origin[2] - cz as f32 * WIDTH as f32;
        let mut tile = None;
        for part in &batch.parts {
            if !part.vertex_count.is_multiple_of(4) || part.index_count != part.vertex_count / 4 * 6
            {
                continue;
            }
            let vertices = &batch.geometry[part.vertex_offset..part.index_offset];
            for quad in vertices.as_chunks::<{ 4 * VERTEX_STRIDE }>().0 {
                // Signed Y normal. Ignore walls, undersides and crossed plants.
                if quad[17] as i8 <= 0 {
                    continue;
                }
                let mut lo = [u16::MAX; 2];
                let mut hi = [0; 2];
                let mut y = 0;
                for vertex in quad.as_chunks::<VERTEX_STRIDE>().0 {
                    let value = |i: usize| u16::from_le_bytes([vertex[i], vertex[i + 1]]);
                    let x = value(0);
                    let z = value(4);
                    lo = [lo[0].min(x), lo[1].min(z)];
                    hi = [hi[0].max(x), hi[1].max(z)];
                    y = y.max(value(2));
                }
                // Sample at integer block centres in the column's local frame.
                let x = |v| ((x0 + f32::from(v) * scale[0]).ceil() as usize).min(SIDE);
                let z = |v| ((z0 + f32::from(v) * scale[2]).ceil() as usize).min(SIDE);
                let xs = x(lo[0])..x(hi[0]);
                let zs = z(lo[1])..z(hi[1]);
                if xs.is_empty() || zs.is_empty() {
                    continue;
                }
                let height = ((batch.origin[1] + f32::from(y) * scale[1]) * SCALE).round() as i16;
                let cells = tile.get_or_insert_with(|| Box::new(Self([EMPTY; SIDE * SIDE])));
                for z in zs {
                    for cell in &mut cells.0[z * SIDE + xs.start..z * SIDE + xs.end] {
                        *cell = (*cell).max(height);
                    }
                }
            }
        }
        tile
    }
}

#[derive(Default)]
pub(super) struct Heightfield {
    tiles: HashMap<Column, Box<Tile>>,
    bounds: [[f64; 2]; 3],
}

impl Heightfield {
    pub(super) fn set_bounds(&mut self, [x, _, z]: [f64; 3], radius: f32) {
        // Include the full width of columns that straddle the radius. A ray
        // from a distant orbit or orthographic near plane can skip straight
        // to this box, regardless of how much old terrain remains cached.
        let reach = f64::from(radius) + f64::from(WIDTH) + 0.5;
        self.bounds = [
            [x - reach, x + reach],
            [
                f64::from(WORLD_LAYERS.0) - 0.5,
                f64::from(WORLD_LAYERS.1) + 1.5,
            ],
            [z - reach, z + reach],
        ];
    }

    pub(super) fn insert(&mut self, (x, _, z): Coord, tile: Box<Tile>) {
        self.tiles.insert((x, z), tile);
    }

    pub(super) fn remove(&mut self, victims: &[Coord]) {
        for &(x, _, z) in victims {
            self.tiles.remove(&(x, z));
        }
    }

    pub(super) fn tile_bytes(&self, (x, _, z): Coord) -> usize {
        usize::from(self.tiles.contains_key(&(x, z))) * size_of::<Tile>()
    }

    pub(super) fn bytes(&self) -> usize {
        self.tiles.len() * size_of::<Tile>()
            + self.tiles.capacity() * size_of::<(Column, Box<Tile>)>()
    }

    pub(super) fn surface_y(&self, x: f64, z: f64) -> Option<f64> {
        if !x.is_finite() || !z.is_finite() {
            return None;
        }
        self.height((x + 0.5).floor() as i64, (z + 0.5).floor() as i64)
    }

    fn height(&self, x: i64, z: i64) -> Option<f64> {
        let width = i64::from(WIDTH);
        let column = (x.div_euclid(width) as i32, z.div_euclid(width) as i32);
        let tile = self.tiles.get(&column)?;
        let index = (z.rem_euclid(width) * width + x.rem_euclid(width)) as usize;
        let height = tile.0[index];
        (height != EMPTY).then(|| f64::from(height) / f64::from(SCALE))
    }

    /// Amanatides–Woo traversal of the heightfield in XZ. Test the flat top
    /// over each ray interval, and the vertical step when entering a cliff.
    pub(super) fn pick(&self, origin: [f64; 3], dir: [f32; 3]) -> Option<[f64; 3]> {
        if self.tiles.is_empty() {
            return None;
        }
        let dir = dir.map(f64::from);
        let mut enter: f64 = 0.0;
        let mut exit = f64::INFINITY;
        for axis in 0..3 {
            let [lo, hi] = self.bounds[axis];
            let p = origin[axis];
            let v = dir[axis];
            if !p.is_finite() || !v.is_finite() {
                return None;
            }
            if v == 0.0 {
                if !(lo..=hi).contains(&p) {
                    return None;
                }
            } else {
                let a = (lo - p) / v;
                let b = (hi - p) / v;
                enter = enter.max(a.min(b));
                exit = exit.min(a.max(b));
            }
        }
        if !exit.is_finite() || exit < enter {
            return None;
        }
        let point = |t: f64| std::array::from_fn(|i| origin[i] + dir[i] * t);
        let mut x = Axis::new(origin[0], dir[0], enter);
        let mut z = Axis::new(origin[2], dir[2], enter);
        let mut previous = None;
        loop {
            let end = x.next.min(z.next).min(exit);
            let height = self.height(x.cell, z.cell).unwrap_or(f64::NEG_INFINITY);
            if height.is_finite() {
                let y = origin[1] + enter * dir[1];
                if y <= height && previous.is_some_and(|last| last < y) {
                    return Some(point(enter));
                }
                if dir[1] != 0.0 {
                    let hit = (height - origin[1]) / dir[1];
                    if (enter..=end).contains(&hit) {
                        return Some(point(hit));
                    }
                }
            }
            if end >= exit {
                return None;
            }
            previous = Some(height);
            enter = end;
            // At a corner cross both boundaries, not either side cell.
            if x.next == end {
                x.advance();
            }
            if z.next == end {
                z.advance();
            }
        }
    }
}

struct Axis {
    cell: i64,
    step: i64,
    next: f64,
    delta: f64,
}

impl Axis {
    fn new(origin: f64, dir: f64, enter: f64) -> Self {
        let p = origin + 0.5;
        let at = p + dir * enter;
        let (cell, step) = if dir < 0.0 {
            (at.ceil() as i64 - 1, -1)
        } else {
            (at.floor() as i64, 1)
        };
        let next = if dir == 0.0 {
            f64::INFINITY
        } else {
            ((cell + i64::from(step > 0)) as f64 - p) / dir
        };
        Self {
            cell,
            step,
            next,
            delta: dir.abs().recip(),
        }
    }

    fn advance(&mut self) {
        self.cell += self.step;
        self.next += self.delta;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use litematica_preview_core::{PreviewOptions, load_chunks};

    fn field() -> Heightfield {
        let mut field = Heightfield::default();
        field.set_bounds([0.0; 3], 64.0);
        field
    }

    #[test]
    fn packed_face_covers_its_interior_until_the_column_is_evicted() {
        let pack = crate::preview::vanilla_pack().unwrap();
        let mut field = field();
        let coord = (-1, 0, 0);
        load_chunks(
            br#"{DataVersion:3953,size:[1,1,1],palette:["minecraft:stone"],data:[{pos:[0,0,0],state:"minecraft:stone"}],entities:[]}"#,
            &pack,
            PreviewOptions::default(),
            |mut batch| {
                batch.origin = [-16.5, -3.5, -0.5];
                batch.extent = [16.0, 2.0, 16.0];
                field.insert(coord, Tile::extract(coord, &batch).unwrap());
                Ok(())
            },
            |_, _| Ok(()),
            || Ok(()),
        ).unwrap();
        assert_eq!(field.surface_y(-8.0, 8.0), Some(-1.5));
        assert_eq!(field.surface_y(-0.51, 15.49), Some(-1.5));
        assert_eq!(field.surface_y(-0.5, 15.49), None);
        let origin = [-8.0, 1000.0, 8.0];
        let down = [0.0, -1.0, 0.0];
        assert_eq!(field.pick(origin, down), Some([-8.0, -1.5, 8.0]));
        let bytes = field.bytes();
        let reclaimed = field.tile_bytes(coord);
        field.remove(&[coord]);
        assert_eq!(field.bytes() + reclaimed, bytes);
        assert_eq!(field.surface_y(-8.0, 8.0), None);
        assert!(field.pick(origin, down).is_none());
    }

    #[test]
    fn diagonal_ray_skips_empty_cells_and_does_not_hit_a_corner_neighbour() {
        let mut field = field();
        let mut tile = Box::new(Tile([EMPTY; SIDE * SIDE]));
        tile.0[SIDE] = 10 * SCALE as i16;
        tile.0[3 * SIDE + 3] = 2 * SCALE as i16;
        field.insert((0, 0, 0), tile);
        assert_eq!(
            field.pick([0.0, 5.0, 0.0], [1.0, -1.0, 1.0]),
            Some([3.0, 2.0, 3.0])
        );
        assert!(field.pick([2.0, 10.0, 2.0], [0.0, -1.0, 0.0]).is_none());
        assert!(field.pick([3.0, 10.0, 3.0], [0.0, 1.0, 0.0]).is_none());
        assert!(field.pick([3.0, 10.0, 3.0], [0.0; 3]).is_none());
    }

    #[test]
    fn oblique_orthographic_ray_can_start_far_beyond_the_render_radius() {
        let mut field = field();
        let mut tile = Box::new(Tile([EMPTY; SIDE * SIDE]));
        tile.0[4 * SIDE + 4] = 2 * SCALE as i16;
        field.insert((0, 0, 0), tile);
        assert_eq!(
            field.pick([2004.0, 2002.0, 2004.0], [-1.0; 3]),
            Some([4.0, 2.0, 4.0])
        );
    }

    #[test]
    fn horizontal_ray_from_a_distant_eye_hits_the_first_exposed_step() {
        let mut field = field();
        let mut tile = Box::new(Tile([0; SIDE * SIDE]));
        tile.0[2] = 6 * SCALE as i16;
        tile.0[3] = 3 * SCALE as i16;
        field.insert((0, 0, 0), tile);
        assert_eq!(
            field.pick([10_000.0, 4.0, 0.0], [-1.0, 0.0, 0.0]),
            Some([2.5, 4.0, 0.0])
        );
        assert!(field.pick([10_000.0, 7.0, 0.0], [-1.0, 0.0, 0.0]).is_none());
    }
}
