use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use litematica_preview_core::{Liquid, MeshBatch, SHADER_VERTEX_STRIDE, VERTEX_STRIDE};

use super::{Column, Coord, WIDTH, WORLD_LAYERS};
use crate::section::HiddenLiquids;

const SIDE: usize = WIDTH as usize;
const SECTION: usize = 16;
const SECTIONS: usize = (WORLD_LAYERS.1 - WORLD_LAYERS.0 + 1) as usize / SECTION;
// Quantising to 1/64 block removes UNORM16 error at layer boundaries.
const SCALE: f32 = 64.0;

#[derive(Clone, Copy, PartialEq)]
enum Top {
    /// Covers its whole block.
    Full,
    Partial,
    Liquid(Liquid),
}

struct Surface {
    cell: u8,
    height: i16,
    top: Top,
}

impl Surface {
    /// Whether this is the top of a full block that stands on `below`.
    fn covers(&self, below: &Self) -> bool {
        self.cell == below.cell
            && self.top == Top::Full
            && below.top == Top::Full
            && self.height == below.height + SCALE as i16
            && below.height.rem_euclid(SCALE as i16) == SCALE as i16 / 2
    }
}

/// Blocks of a column, by layer.
#[derive(Clone)]
pub(crate) struct Cells {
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
    fn add(&mut self, layer: usize, xs: Range<usize>, zs: Range<usize>) {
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

    fn contains(&self, y: i32, x: usize, z: usize) -> bool {
        self.rows(y)[z] & (1 << x) != 0
    }

    #[cfg(test)]
    pub(crate) fn flat(y: i32, xs: Range<usize>, zs: Range<usize>) -> Self {
        let mut cells = Self::default();
        cells.add((y - WORLD_LAYERS.0) as usize, xs, zs);
        cells
    }
}

#[derive(Default)]
pub(super) struct Tile {
    surfaces: Vec<Surface>,
    /// Opaque blocks with a block right above them.
    ground: Arc<Cells>,
    /// Other solid blocks whose tops only a cut exposes.
    loose: Cells,
    water: Cells,
    lava: Cells,
}

impl Tile {
    pub(super) fn extract((cx, _, cz): Coord, batch: &MeshBatch) -> Option<Box<Self>> {
        let stride = batch.vertex_stride as usize;
        debug_assert!(matches!(stride, VERTEX_STRIDE | SHADER_VERTEX_STRIDE));
        let scale = batch.extent.map(|v| v / f32::from(u16::MAX));
        let x0 = batch.origin[0] - cx as f32 * WIDTH as f32;
        let z0 = batch.origin[2] - cz as f32 * WIDTH as f32;
        let mut tile = Self::default();
        for part in &batch.parts {
            if !part.vertex_count.is_multiple_of(4) || part.index_count != part.vertex_count / 4 * 6
            {
                continue;
            }
            let vertices = &batch.geometry[part.vertex_offset..part.index_offset];
            for quad in vertices.chunks_exact(4 * stride) {
                if quad[17] as i8 <= 0 {
                    continue;
                }
                let mut lo = [u16::MAX; 2];
                let mut hi = [0; 2];
                let mut y = 0;
                for vertex in quad.chunks_exact(stride) {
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
                let whole =
                    |axis: usize, size: usize| f32::from(hi[axis] - lo[axis]) * scale[size] > 0.99;
                let top = match part.liquid {
                    Some(liquid) => Top::Liquid(liquid),
                    None if whole(0, 0) && whole(1, 2) => Top::Full,
                    None => Top::Partial,
                };
                if part.cap && part.alpha_mode == 0 && part.liquid.is_none() {
                    Arc::make_mut(&mut tile.ground).add(layer(height), xs, zs);
                } else {
                    tile.add(xs, zs, height, top, part.cap);
                }
            }
        }
        for row in batch.shaded_caps.iter().flat_map(|caps| caps.tops()) {
            let x = (row.x - cx * WIDTH) as usize;
            let z = (row.z - cz * WIDTH) as usize;
            let (xs, zs) = (x..x + row.length as usize, z..z + 1);
            let height = ((row.y as f32 + 0.5) * SCALE) as i16;
            let top = row.liquid.map_or(Top::Full, Top::Liquid);
            if top == Top::Full && row.alpha_mode == 0 {
                Arc::make_mut(&mut tile.ground).add(layer(height), xs, zs);
            } else {
                tile.add(xs, zs, height, top, true);
            }
        }
        tile.finish()
    }

    pub(super) fn ground(&self) -> Arc<Cells> {
        Arc::clone(&self.ground)
    }

    fn add(&mut self, xs: Range<usize>, zs: Range<usize>, height: i16, top: Top, cap: bool) {
        if cap {
            let cells = match top {
                Top::Full | Top::Partial => &mut self.loose,
                Top::Liquid(Liquid::Water) => &mut self.water,
                Top::Liquid(Liquid::Lava) => &mut self.lava,
            };
            cells.add(layer(height), xs, zs);
        } else {
            for z in zs {
                self.surfaces.extend(xs.clone().map(|x| Surface {
                    cell: (z * SIDE + x) as u8,
                    height,
                    top,
                }));
            }
        }
    }

    #[cfg(test)]
    pub(super) fn flat(surfaces: &[(f32, bool)]) -> Box<Self> {
        let mut tile = Self::default();
        for &(y, cap) in surfaces {
            tile.add(0..SIDE, 0..SIDE, (y * SCALE) as i16, Top::Full, cap);
        }
        tile.finish().expect("a tile holds a surface")
    }

    fn finish(mut self) -> Option<Box<Self>> {
        self.surfaces
            .sort_unstable_by_key(|s| (s.cell, Reverse(s.height)));
        self.surfaces.shrink_to_fit();
        let ground = Arc::make_mut(&mut self.ground);
        // Core sees through some solid blocks, such as grass, and caps nothing below them.
        for pair in self.surfaces.windows(2) {
            if pair[0].covers(&pair[1]) {
                let [x, z] = [pair[1].cell as usize % SIDE, pair[1].cell as usize / SIDE];
                ground.add(layer(pair[1].height), x..x + 1, z..z + 1);
            }
        }
        for cells in [ground, &mut self.loose, &mut self.water, &mut self.lava] {
            cells.masks.shrink_to_fit();
        }
        (!self.surfaces.is_empty() || self.cells().any(|cells| !cells.masks.is_empty()))
            .then(|| Box::new(self))
    }

    fn cells(&self) -> impl Iterator<Item = &Cells> {
        [&*self.ground, &self.loose, &self.water, &self.lava].into_iter()
    }

    fn bytes(&self) -> usize {
        let masks: usize = self.cells().map(|cells| cells.masks.capacity()).sum();
        size_of::<Self>()
            + size_of::<Cells>()
            + self.surfaces.capacity() * size_of::<Surface>()
            + masks * size_of::<[[u16; SIDE]; SECTION]>()
    }

    fn height(
        &self,
        x: usize,
        z: usize,
        ceiling: Option<i32>,
        hidden: HiddenLiquids,
    ) -> Option<f64> {
        let mut limit = i16::MAX;
        if let Some(y) = ceiling {
            let plane = f64::from(y) + 0.5;
            if self.ground.contains(y, x, z)
                || self.loose.contains(y, x, z)
                || !hidden.water && self.water.contains(y, x, z)
                || !hidden.lava && self.lava.contains(y, x, z)
            {
                return Some(plane);
            }
            limit = (plane * f64::from(SCALE)) as i16;
        }
        let cell = (z * SIDE + x) as u8;
        let first = self
            .surfaces
            .partition_point(|s| s.cell < cell || s.cell == cell && s.height > limit);
        self.surfaces[first..]
            .iter()
            .take_while(|s| s.cell == cell)
            .find(|s| !matches!(s.top, Top::Liquid(liquid) if hidden.hides(liquid)))
            .map(|s| f64::from(s.height) / f64::from(SCALE))
    }
}

/// The index of the layer whose blocks end at `height`.
fn layer(height: i16) -> usize {
    let y = (i32::from(height) - SCALE as i32 / 2) / SCALE as i32;
    (y - WORLD_LAYERS.0) as usize
}

#[derive(Default)]
pub(super) struct Heightfield {
    tiles: HashMap<Column, Box<Tile>>,
    retained: usize,
    bounds: [[f64; 2]; 3],
}

impl Heightfield {
    pub(super) fn set_bounds(&mut self, [x, _, z]: [f64; 3], radius: f32) {
        // Columns that straddle the radius still contribute their full width.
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
        self.retained += tile.bytes();
        if let Some(old) = self.tiles.insert((x, z), tile) {
            self.retained -= old.bytes();
        }
    }

    pub(super) fn remove(&mut self, victims: &[Coord]) {
        for &(x, _, z) in victims {
            if let Some(tile) = self.tiles.remove(&(x, z)) {
                self.retained -= tile.bytes();
            }
        }
    }

    pub(super) fn tile_bytes(&self, (x, _, z): Coord) -> usize {
        self.tiles.get(&(x, z)).map_or(0, |tile| tile.bytes())
    }

    pub(super) fn bytes(&self) -> usize {
        self.retained + self.tiles.capacity() * size_of::<(Column, Box<Tile>)>()
    }

    pub(super) fn surface_y(
        &self,
        x: f64,
        z: f64,
        ceiling: Option<i32>,
        hidden: HiddenLiquids,
    ) -> Option<f64> {
        if !x.is_finite() || !z.is_finite() {
            return None;
        }
        self.height(
            (x + 0.5).floor() as i64,
            (z + 0.5).floor() as i64,
            ceiling,
            hidden,
        )
    }

    fn height(&self, x: i64, z: i64, ceiling: Option<i32>, hidden: HiddenLiquids) -> Option<f64> {
        let width = i64::from(WIDTH);
        let column = (x.div_euclid(width) as i32, z.div_euclid(width) as i32);
        let tile = self.tiles.get(&column)?;
        tile.height(
            x.rem_euclid(width) as usize,
            z.rem_euclid(width) as usize,
            ceiling,
            hidden,
        )
    }

    pub(super) fn pick(
        &self,
        origin: [f64; 3],
        dir: [f32; 3],
        ceiling: Option<i32>,
        hidden: HiddenLiquids,
    ) -> Option<[f64; 3]> {
        if self.tiles.is_empty() {
            return None;
        }
        let dir = dir.map(f64::from);
        let mut enter: f64 = 0.0;
        let mut exit = f64::INFINITY;
        let mut bounds = self.bounds;
        if let Some(y) = ceiling {
            bounds[1][1] = bounds[1][1].min(f64::from(y) + 0.5);
            if bounds[1][1] < bounds[1][0] {
                return None;
            }
        }
        for axis in 0..3 {
            let [lo, hi] = bounds[axis];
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
            let height = self
                .height(x.cell, z.cell, ceiling, hidden)
                .unwrap_or(f64::NEG_INFINITY);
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
pub(crate) mod tests {
    use super::*;
    use litematica_preview_core::{
        BlockRule, MeshStream, PreviewOptions, ShaderRules, decode_with_options, load_chunks,
        mesh_config,
    };

    const VISIBLE: HiddenLiquids = HiddenLiquids {
        water: false,
        lava: false,
    };

    fn add(tile: &mut Tile, x: usize, z: usize, y: f32, liquid: Option<Liquid>, cap: bool) {
        let top = liquid.map_or(Top::Full, Top::Liquid);
        tile.add(x..x + 1, z..z + 1, (y * SCALE) as i16, top, cap);
    }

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
        assert_eq!(field.surface_y(-8.0, 8.0, None, VISIBLE), Some(-1.5));
        assert_eq!(field.surface_y(-0.51, 15.49, None, VISIBLE), Some(-1.5));
        assert_eq!(field.surface_y(-0.5, 15.49, None, VISIBLE), None);
        let origin = [-8.0, 1000.0, 8.0];
        let down = [0.0, -1.0, 0.0];
        assert_eq!(
            field.pick(origin, down, None, VISIBLE),
            Some([-8.0, -1.5, 8.0])
        );
        let bytes = field.bytes();
        let reclaimed = field.tile_bytes(coord);
        field.remove(&[coord]);
        assert_eq!(field.bytes() + reclaimed, bytes);
        assert_eq!(field.tile_bytes(coord), 0);
        assert_eq!(field.surface_y(-8.0, 8.0, None, VISIBLE), None);
        assert!(field.pick(origin, down, None, VISIBLE).is_none());
    }

    /// Maps nothing, which still selects the shader layout.
    pub(crate) struct Unmapped;

    impl ShaderRules for Unmapped {
        fn block(&self, _: &str, _: &[(&str, &str)]) -> BlockRule {
            BlockRule::default()
        }

        fn entity(&self, _: &str) -> i32 {
            -1
        }
    }

    /// Meshes blocks given by name and position, with `rules` in the layout of shader packs.
    pub(crate) fn mesh(
        blocks: &[(&str, Vec<[i32; 3]>)],
        rules: Option<&dyn ShaderRules>,
    ) -> MeshBatch {
        let palette: Vec<_> = blocks
            .iter()
            .map(|(name, _)| format!("\"minecraft:{name}\""))
            .collect();
        let data: Vec<_> = blocks
            .iter()
            .flat_map(|(name, cells)| {
                cells.iter().map(move |[x, y, z]| {
                    format!("{{pos:[{x},{y},{z}],state:\"minecraft:{name}\"}}")
                })
            })
            .collect();
        let schematic = format!(
            "{{DataVersion:3953,size:[4,4,4],palette:[{}],data:[{}],entities:[]}}",
            palette.join(","),
            data.join(",")
        );
        let current = || Ok(());
        let options = PreviewOptions {
            chunk_size: Some(16),
            ..PreviewOptions::default()
        };
        let limits = crate::preview::decode_limits();
        let source = decode_with_options(schematic.as_bytes(), &limits, options, current).unwrap();
        let pack = crate::preview::vanilla_pack().unwrap();
        let config = mesh_config();
        let mut stream = match rules {
            Some(rules) => MeshStream::with_rules(&source, &pack, &config, rules, 1, &current),
            None => MeshStream::new(&source, &pack, &config, 1, &current),
        }
        .unwrap();
        let mut batch = stream.next(&current).unwrap().unwrap();
        assert_eq!(batch.vertex_stride == 44, rules.is_some());
        if batch.textures.is_empty() {
            batch.textures.push(stream.take_atlas());
        }
        batch
    }

    fn heights(batch: &MeshBatch) -> Heightfield {
        let mut field = field();
        let coord = batch.chunk_coord.unwrap();
        field.insert(coord, Tile::extract(coord, batch).unwrap());
        field
    }

    #[test]
    fn the_shader_layout_gives_the_same_heights_as_the_default_one() {
        let blocks = [
            (
                "stone",
                vec![[0, 0, 0], [1, 0, 0], [2, 0, 0], [3, 0, 0], [0, 0, 1]],
            ),
            ("white_carpet", vec![[0, 1, 0]]),
            ("enchanting_table", vec![[1, 1, 0]]),
            ("water", vec![[2, 1, 0]]),
            ("oak_planks", vec![[3, 3, 0]]),
        ];
        let samples = |rules: Option<&dyn ShaderRules>| {
            let field = heights(&mesh(&blocks, rules));
            let dry = HiddenLiquids {
                water: true,
                lava: false,
            };
            let mut heights = Vec::new();
            for ceiling in [None, Some(0), Some(1), Some(2), Some(3)] {
                for (x, z) in (0..5).flat_map(|x| [(x, 0), (x, 1)]) {
                    for hidden in [VISIBLE, dry] {
                        let (x, z) = (f64::from(x), f64::from(z));
                        heights.push(field.surface_y(x, z, ceiling, hidden));
                    }
                }
            }
            assert_eq!(field.surface_y(3.0, 0.0, None, VISIBLE), Some(3.5));
            assert_eq!(field.surface_y(3.0, 0.0, Some(2), VISIBLE), Some(0.5));
            assert_eq!(field.surface_y(0.0, 0.0, None, VISIBLE), Some(0.5625));
            heights
        };
        assert_eq!(samples(Some(&Unmapped)), samples(None));
    }

    #[test]
    fn cuts_through_the_shader_layout_expose_solid_layers() {
        let column = |x: i32| (0..4).map(|y| [x, y, 0]).collect();
        let blocks = [("stone", column(0)), ("water", column(1))];
        let field = heights(&mesh(&blocks, Some(&Unmapped)));
        for layer in 0..3 {
            for x in [0.0, 1.0] {
                let height = field.surface_y(x, 0.0, Some(layer), VISIBLE);
                assert_eq!(height, Some(f64::from(layer) + 0.5));
            }
        }
    }

    #[test]
    fn cuts_expose_solid_layers_but_leave_cave_floors_and_slabs_at_their_height() {
        let mut field = field();
        let mut tile = Tile::default();
        tile.add(0..SIDE, 0..SIDE, (18.5 * SCALE) as i16, Top::Full, false);
        tile.add(0..SIDE, 0..SIDE, (-4.5 * SCALE) as i16, Top::Full, false);
        tile.add(1..SIDE, 0..SIDE, (-0.5 * SCALE) as i16, Top::Full, true);
        add(&mut tile, 0, 1, -1.0, None, false);
        add(&mut tile, 0, 1, -0.5 + 1.0 / SCALE, None, false);
        let coord = (0, 0, 0);
        field.insert(coord, tile.finish().unwrap());
        assert_eq!(field.surface_y(1.0, 0.0, None, VISIBLE), Some(18.5));
        assert_eq!(field.surface_y(15.0, 15.0, Some(-1), VISIBLE), Some(-0.5));
        assert_eq!(field.surface_y(0.0, 0.0, Some(-1), VISIBLE), Some(-4.5));
        assert_eq!(field.surface_y(0.0, 1.0, Some(-1), VISIBLE), Some(-1.0));
        assert_eq!(field.surface_y(0.0, 1.0, Some(0), VISIBLE), Some(-0.484375));
        assert_eq!(field.surface_y(1.0, 0.0, Some(-5), VISIBLE), Some(-4.5));
        assert_eq!(field.surface_y(1.0, 0.0, Some(-6), VISIBLE), None);
        let bytes = field.bytes();
        let reclaimed = field.tile_bytes(coord);
        field.remove(&[coord]);
        assert_eq!(field.bytes() + reclaimed, bytes);
    }

    #[test]
    fn hiding_a_liquid_exposes_its_bed_without_hiding_the_other_liquid() {
        let mut field = field();
        let mut tile = Tile::default();
        for (x, liquid) in [Liquid::Water, Liquid::Lava].into_iter().enumerate() {
            add(&mut tile, x, 0, 0.5, None, false);
            add(&mut tile, x, 0, 1.5, Some(liquid), true);
            add(&mut tile, x, 0, 2.25, Some(liquid), false);
        }
        field.insert((0, 0, 0), tile.finish().unwrap());
        let no_water = HiddenLiquids {
            water: true,
            lava: false,
        };
        let no_lava = HiddenLiquids {
            water: false,
            lava: true,
        };
        for (cut, top) in [(None, 2.25), (Some(1), 1.5)] {
            assert_eq!(field.surface_y(0.0, 0.0, cut, no_water), Some(0.5));
            assert_eq!(field.surface_y(1.0, 0.0, cut, no_water), Some(top));
            assert_eq!(field.surface_y(0.0, 0.0, cut, no_lava), Some(top));
            assert_eq!(field.surface_y(1.0, 0.0, cut, no_lava), Some(0.5));
        }
    }

    #[test]
    fn a_block_counts_as_ground_only_right_below_another_full_block() {
        let mut tile = Tile::default();
        for x in 0..4 {
            add(&mut tile, x, 0, 0.5, None, false);
        }
        add(&mut tile, 0, 0, 1.5, None, false);
        tile.add(1..2, 0..1, (1.5 * SCALE) as i16, Top::Partial, false);
        add(&mut tile, 2, 0, 2.5, None, false);
        add(&mut tile, 3, 0, 1.5, Some(Liquid::Water), false);
        let ground = tile.finish().unwrap().ground();
        assert_eq!(ground.rows(0)[0], 0b0001);
        assert_eq!(ground.rows(1), [0; SIDE]);
    }

    #[test]
    fn diagonal_ray_passes_over_a_cut_hill_and_lands_beyond_it() {
        let mut field = field();
        let mut tile = Tile::default();
        add(&mut tile, 1, 1, 6.5, None, false);
        add(&mut tile, 1, 1, 2.5, None, true);
        add(&mut tile, 3, 3, 2.0, None, false);
        field.insert((0, 0, 0), tile.finish().unwrap());
        let origin = [0.0, 5.0, 0.0];
        let dir = [1.0, -1.0, 1.0];
        assert_eq!(
            field.pick(origin, dir, None, VISIBLE),
            Some([0.5, 4.5, 0.5])
        );
        assert_eq!(
            field.pick(origin, dir, Some(2), VISIBLE),
            Some([3.0, 2.0, 3.0])
        );
        assert_eq!(
            field.pick([1.0, 5.0, 1.0], [0.0, -1.0, 0.0], Some(2), VISIBLE),
            Some([1.0, 2.5, 1.0])
        );
    }

    #[test]
    fn diagonal_ray_skips_empty_cells_and_does_not_hit_a_corner_neighbour() {
        let mut field = field();
        let mut tile = Tile::default();
        add(&mut tile, 0, 1, 10.0, None, false);
        add(&mut tile, 3, 3, 2.0, None, false);
        field.insert((0, 0, 0), tile.finish().unwrap());
        assert_eq!(
            field.pick([0.0, 5.0, 0.0], [1.0, -1.0, 1.0], None, VISIBLE),
            Some([3.0, 2.0, 3.0])
        );
        assert!(
            field
                .pick([2.0, 10.0, 2.0], [0.0, -1.0, 0.0], None, VISIBLE)
                .is_none()
        );
        assert!(
            field
                .pick([3.0, 10.0, 3.0], [0.0, 1.0, 0.0], None, VISIBLE)
                .is_none()
        );
        assert!(
            field
                .pick([3.0, 10.0, 3.0], [0.0; 3], None, VISIBLE)
                .is_none()
        );
    }

    #[test]
    fn oblique_orthographic_ray_can_start_far_beyond_the_render_radius() {
        let mut field = field();
        let mut tile = Tile::default();
        add(&mut tile, 4, 4, 2.0, None, false);
        field.insert((0, 0, 0), tile.finish().unwrap());
        assert_eq!(
            field.pick([2004.0, 2002.0, 2004.0], [-1.0; 3], None, VISIBLE),
            Some([4.0, 2.0, 4.0])
        );
    }

    #[test]
    fn horizontal_ray_from_a_distant_eye_hits_the_first_exposed_step() {
        let mut field = field();
        let mut tile = Tile::default();
        tile.add(0..SIDE, 0..SIDE, 0, Top::Full, false);
        add(&mut tile, 2, 0, 6.0, None, false);
        add(&mut tile, 3, 0, 3.0, None, false);
        add(&mut tile, 4, 0, 5.0, Some(Liquid::Water), false);
        field.insert((0, 0, 0), tile.finish().unwrap());
        let hidden = HiddenLiquids {
            water: true,
            lava: false,
        };
        assert_eq!(
            field.pick([10_000.0, 4.0, 0.0], [-1.0, 0.0, 0.0], None, hidden),
            Some([2.5, 4.0, 0.0])
        );
        assert!(
            field
                .pick([10_000.0, 7.0, 0.0], [-1.0, 0.0, 0.0], None, VISIBLE)
                .is_none()
        );
    }
}
