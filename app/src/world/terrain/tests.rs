use super::*;
use crate::world::surface::tests::{Unmapped, mesh};
use litematica_preview_core::{
    CapRange, CutGroup, CutSide, Liquid, MeshBatch, MeshPart, PartClass, PreviewInfo,
    PreviewOptions, SHADER_VERTEX_STRIDE, Texture, VERTEX_STRIDE, load_chunks,
};

fn stone([x, y, z]: [i32; 3]) -> MeshBatch {
    let mut batch = None;
    let pack = crate::preview::vanilla_pack().unwrap();
    load_chunks(
        br#"{DataVersion:3953,size:[1,1,1],palette:["minecraft:stone"],data:[{pos:[0,0,0],state:"minecraft:stone"}],entities:[]}"#,
        &pack,
        PreviewOptions::default(),
        |mesh| { batch = Some(mesh); Ok(()) },
        |_, _| Ok(()),
        || Ok(()),
    ).unwrap();
    let mut batch = batch.unwrap();
    batch.origin = [x, y, z].map(|p| p as f32 - 0.5);
    batch
}

/// A default batch in the shader layout: open to the sky, with every other attribute zero.
pub(crate) fn shaded(mut batch: MeshBatch) -> MeshBatch {
    let mut geometry = Vec::new();
    for part in &mut batch.parts {
        let vertices = &batch.geometry[part.vertex_offset..part.index_offset];
        let end = part.index_offset + (part.index_count * part.index_size) as usize;
        let indices = &batch.geometry[part.index_offset..end];
        part.vertex_offset = geometry.len();
        for vertex in vertices.as_chunks::<VERTEX_STRIDE>().0 {
            let start = geometry.len();
            geometry.extend_from_slice(vertex);
            geometry.extend_from_slice(&[0, 255, 255, 0]);
            geometry.resize(start + SHADER_VERTEX_STRIDE, 0);
        }
        part.index_offset = geometry.len();
        geometry.extend_from_slice(indices);
        geometry.resize(geometry.len().next_multiple_of(4), 0);
    }
    batch.geometry = geometry;
    batch.vertex_stride = SHADER_VERTEX_STRIDE as u32;
    batch
}

#[test]
fn adjacent_stone_blocks_make_one_prism_then_regain_the_cut_face() {
    let mut terrain = Terrain::default();
    let mut left = stone([-1, 0, 0]);
    let mut right = stone([0, 0, 0]);
    let mut info = left.info;
    let first = terrain.insert((-1, 0, 0), &mut left);
    assert_eq!(first.patches[0].instances.len(), 6 * 24);
    assert!(left.geometry.is_empty());
    info.triangle_count += right.info.triangle_count;
    info.part_count += right.info.part_count;
    let joined = terrain.insert((0, 0, 0), &mut right);
    assert_eq!(terrain.info(info).triangle_count, 12);
    assert_eq!(
        joined.patches[0].bounds,
        ([-1.5, -0.5, -0.5], [0.5, 0.5, 0.5])
    );
    let wide = joined.patches[0]
        .instances
        .as_chunks::<24>()
        .0
        .iter()
        .filter(|q| q[12] == 2)
        .count();
    assert_eq!(wide, 4, "the four sides tile across both blocks");
    let restored = terrain.remove(&[(0, 0, 0)]);
    assert_eq!(restored.patches[0].instances, first.patches[0].instances);
    let removed = terrain.remove(&[(-1, 0, 0)]);
    assert!(removed.patches[0].instances.is_empty());
    assert_eq!(terrain.info(PreviewInfo::default()).triangle_count, 0);
}

#[test]
fn partial_cover_across_tiles_only_removes_the_overlapping_strip() {
    let mut terrain = Terrain::default();
    let mut near = stone([0, -3, 31]);
    near.extent[1] = 3.0;
    let mut far = stone([0, -2, 32]);
    let first = terrain.insert((0, 0, 1), &mut near);
    let patches = terrain.insert((0, 0, 2), &mut far);
    let mut exposed = Vec::new();
    for instance in patches
        .patches
        .iter()
        .filter(|p| p.role == Role::Merged)
        .flat_map(|p| p.instances.as_chunks::<24>().0)
    {
        let chunk_z = i32::from_le_bytes(instance[4..8].try_into().unwrap());
        let z = chunk_z * WIDTH + i32::from(instance[9]);
        if z == 32 && instance[18] != 0 {
            assert_eq!(instance[18], 127);
            assert_eq!(instance[14], 1);
            exposed.push(i16::from_le_bytes(instance[10..12].try_into().unwrap()));
        }
    }
    assert_eq!(exposed, [-3, -1]);
    let restored = terrain.remove(&[(0, 0, 2)]);
    let near = restored
        .patches
        .iter()
        .find(|p| p.coord == first.patches[0].coord)
        .unwrap();
    assert_eq!(near.instances, first.patches[0].instances);
}

#[test]
fn entering_column_keeps_the_cut_faces_it_cancels_as_a_seam() {
    let mut terrain = Terrain::default();
    let mut near = stone([15, 0, 0]);
    let mut far = stone([16, 0, 0]);
    let mut detached = stone([40, 0, 0]);
    assert!(
        terrain
            .insert((0, 0, 0), &mut near)
            .patches
            .iter()
            .all(|p| p.role != Role::Seam)
    );
    let patches = terrain.insert((1, 0, 0), &mut far);
    let seam = patches
        .patches
        .iter()
        .find(|p| p.role == Role::Seam)
        .unwrap();
    assert_eq!(seam.coord, (1, 0, 0));
    let [face] = seam.instances.as_chunks::<24>().0 else {
        panic!("one cancelled face");
    };
    assert_eq!(face[8], 0, "the seam lies on the entering column's -X edge");
    assert_eq!(face[16], 127, "the near column's +X wall");
    assert!(
        terrain
            .insert((2, 0, 0), &mut detached)
            .patches
            .iter()
            .all(|p| p.role != Role::Seam)
    );
}

fn append_caps(batch: &mut MeshBatch, texture: u32, layers: &[i32]) {
    let vertex_offset = batch.geometry.len();
    for (i, &layer) in layers.iter().enumerate() {
        let y = ((layer as f32 + 0.5 - batch.origin[1]) / batch.extent[1] * 65535.0).round() as u16;
        for (x, z) in [(0, 0), (0, u16::MAX), (u16::MAX, u16::MAX), (u16::MAX, 0)] {
            for component in [x, y, z, 0] {
                batch.geometry.extend_from_slice(&component.to_le_bytes());
            }
            batch.geometry.extend_from_slice(&[0; 8]);
            batch
                .geometry
                .extend_from_slice(&[0, 127, 0, 0, 255, 255, 255, 255]);
        }
        batch.caps.push(CapRange {
            part: batch.parts.len(),
            layer,
            first_index: i as u32 * 6,
            index_count: 6,
        });
    }
    let index_offset = batch.geometry.len();
    for quad in 0..layers.len() as u16 {
        for index in [0, 1, 2, 0, 2, 3] {
            batch
                .geometry
                .extend_from_slice(&(quad * 4 + index).to_le_bytes());
        }
    }
    batch.parts.push(MeshPart {
        vertex_offset,
        index_offset,
        vertex_count: layers.len() as u32 * 4,
        index_count: layers.len() as u32 * 6,
        index_size: 2,
        alpha_mode: 0,
        texture_index: texture,
        cut_side: CutSide::None,
        cut_group: CutGroup::None,
        liquid: None,
        cap: true,
        class: PartClass::Terrain,
        min: batch.info.min,
        max: batch.info.max,
    });
}

#[test]
fn cap_only_columns_draw_one_layer_and_release_all_storage() {
    let mut terrain = Terrain::default();
    let initial = terrain.resident_bytes(0);
    let coord = (0, 0, 0);
    let mut batch = stone([0, 0, 0]);
    batch.parts.clear();
    batch.geometry.clear();
    batch.vertex_count = 0;
    batch.index_count = 0;
    batch.info.part_count = 0;
    batch.info.triangle_count = 0;
    append_caps(&mut batch, 3, &[-1, 0]);
    append_caps(&mut batch, 2, &[-1]);
    let core = batch_bytes(&batch);
    let update = terrain.insert(coord, &mut batch);
    assert!(update.patches.is_empty() && update.cuts.is_empty());
    assert!(batch.geometry.is_empty() && batch.parts.is_empty() && batch.caps.is_empty());
    let caps = update.caps;
    assert_eq!(caps.at(-1), &[(-1, (2, 0..1)), (-1, (3, 1..2))]);
    assert_eq!(caps.at(0), &[(0, (3, 2..3))]);
    assert!(caps.at(-2).is_empty() && caps.at(1).is_empty());
    for (layer, (_, range)) in &caps.draws {
        for index in range.clone() {
            let start = index as usize * 24 + 10;
            let y = i16::from_le_bytes(caps.instances[start..start + 2].try_into().unwrap());
            assert_eq!(i32::from(y), layer + 1);
        }
    }
    let retained = 3 * 24 + size_of_val(caps.draws.as_slice());
    assert_eq!(terrain.geometry_bytes(coord, core), retained);
    assert_eq!(terrain.resident_bytes(core), initial + retained);
    let info = terrain.info(PreviewInfo::default());
    assert_eq!((info.triangle_count, info.part_count), (0, 0));
    terrain.remove(&[coord]);
    assert_eq!(terrain.resident_bytes(0), initial);
}

#[test]
fn a_column_for_shader_packs_reserves_its_largest_cut() {
    let mut cells: Vec<_> = (0..3).map(|y| [1, y, 1]).collect();
    cells.extend([[2, 0, 1], [2, 1, 1]]);
    let mut batch = mesh(&[("stone", cells)], Some(&Unmapped));
    let caps = batch.shaded_caps.clone().unwrap();
    // Two blocks lie under others at the lowest layer, and one above it.
    let reserve = caps.expose(i32::MIN, 0).geometry.len();
    assert!(reserve > caps.expose(i32::MIN, 1).geometry.len());
    let (coord, core) = ((0, 0, 0), batch_bytes(&batch));
    let mut terrain = Terrain::default();
    terrain.insert(coord, &mut batch);
    assert_eq!(terrain.geometry_bytes(coord, core), core + reserve);
    assert_eq!(terrain.resident_bytes(core), core + reserve);
    terrain.remove(&[coord]);
    assert_eq!(terrain.resident_bytes(0), 0);
}

#[test]
fn caps_leave_tiles_columns_and_seams_unchanged() {
    let join = |capped: bool| {
        let mut terrain = Terrain::default();
        let mut near = stone([15, 0, 0]);
        let mut far = stone([16, 0, 0]);
        if capped {
            append_caps(&mut near, 1, &[0]);
            append_caps(&mut far, 1, &[0]);
        }
        terrain.insert((0, 0, 0), &mut near);
        let joined = terrain.insert((1, 0, 0), &mut far);
        terrain.remove(&[(0, 0, 0), (1, 0, 0)]);
        assert_eq!(terrain.resident_bytes(0), 0);
        joined
            .patches
            .into_iter()
            .map(|p| {
                // The mesher does not order the faces of one block.
                let mut instances = p.instances.as_chunks::<24>().0.to_vec();
                instances.sort_unstable();
                (p.role, p.bounds, instances, p.draws)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(join(true), join(false));
}

#[test]
fn compaction_keeps_cut_and_liquid_indices_in_their_own_parts() {
    let coord = (0, 0, 0);
    let mut batch = stone([15, 0, 0]);
    let mut water = cut_batch(coord, CutSide::PosX, CutGroup::Water);
    let mut part = water.parts[0];
    for vertex in water.geometry[..part.index_offset]
        .as_chunks_mut::<VERTEX_STRIDE>()
        .0
    {
        vertex[..2].copy_from_slice(&u16::MAX.to_le_bytes());
    }
    part.vertex_offset = batch.geometry.len();
    part.index_offset += part.vertex_offset;
    batch.geometry.extend_from_slice(&water.geometry);
    batch.parts.push(part);
    batch.vertex_count += part.vertex_count;
    batch.index_count += part.index_count;
    batch.info.part_count += 1;
    append_caps(&mut batch, 3, &[-1]);
    append_caps(&mut batch, 0, &[0]);
    append_caps(&mut batch, 2, &[0]);
    append_caps(&mut batch, 4, &[-1, 0]);
    batch.parts.last_mut().unwrap().liquid = Some(Liquid::Lava);
    let mut terrain = Terrain::default();
    let update = terrain.insert(coord, &mut batch);
    let cut = &update.cuts[0].parts[0];
    assert_eq!(batch.parts[cut.part_index].liquid, Some(Liquid::Water));
    assert_eq!(cut.index_count, 6);
    assert_eq!(batch.geometry[..water.geometry.len()], water.geometry);
    assert_eq!(
        batch.caps.iter().map(|r| r.part).collect::<Vec<_>>(),
        [1, 2, 2]
    );
    assert_eq!(batch.parts[1].texture_index, 0);
    assert_eq!(batch.parts[2].liquid, Some(Liquid::Lava));
    assert_eq!(batch.caps[2].first_index, 6);
    assert_eq!((batch.info.part_count, batch.info.triangle_count), (1, 2));
    assert_eq!(update.caps.at(0), &[(0, (2, 1..2))]);
    let mut neighbour = stone([16, 0, 0]);
    let joined = terrain.insert((1, 0, 0), &mut neighbour);
    assert_eq!(cut_index_count(&joined, coord), 0);
}

#[test]
fn opaque_repeating_lava_stays_individually_hideable() {
    let mut batch = stone([0, 0, 0]);
    for part in &mut batch.parts {
        part.liquid = Some(Liquid::Lava);
    }
    let original = batch.geometry.clone();
    let update = Terrain::default().insert((0, 0, 0), &mut batch);
    assert!(update.patches.is_empty());
    assert_eq!(batch.geometry, original);
}

fn cut_batch(coord: Coord, side: CutSide, group: CutGroup) -> MeshBatch {
    let plane = match side {
        CutSide::NegX => (coord.0 * WIDTH) as f32 - 0.5,
        CutSide::PosX => ((coord.0 + 1) * WIDTH) as f32 - 0.5,
        CutSide::NegZ => (coord.2 * WIDTH) as f32 - 0.5,
        CutSide::PosZ => ((coord.2 + 1) * WIDTH) as f32 - 0.5,
        CutSide::None => unreachable!(),
    };
    let z = (coord.2 * WIDTH) as f32;
    let x = (coord.0 * WIDTH) as f32;
    let (origin, extent, corners, normal) = match side {
        CutSide::NegX | CutSide::PosX => (
            [plane, -0.5, z - 0.5],
            [0.0, 1.0, 1.0],
            [
                [plane, -0.5, z - 0.5],
                [plane, 0.5, z - 0.5],
                [plane, 0.5, z + 0.5],
                [plane, -0.5, z + 0.5],
            ],
            [
                if matches!(side, CutSide::PosX) {
                    127
                } else {
                    129
                },
                0,
                0,
                0,
            ],
        ),
        CutSide::NegZ | CutSide::PosZ => (
            [x - 0.5, -0.5, plane],
            [1.0, 1.0, 0.0],
            [
                [x - 0.5, -0.5, plane],
                [x - 0.5, 0.5, plane],
                [x + 0.5, 0.5, plane],
                [x + 0.5, -0.5, plane],
            ],
            [
                0,
                0,
                if matches!(side, CutSide::PosZ) {
                    127
                } else {
                    129
                },
                0,
            ],
        ),
        CutSide::None => unreachable!(),
    };
    let mut geometry = Vec::new();
    for corner in corners {
        for axis in 0..3 {
            let normalized: u16 = if extent[axis] > 0.0 {
                (((corner[axis] - origin[axis]) / extent[axis] * 65535.0).round())
                    .clamp(0.0, 65535.0) as u16
            } else {
                0
            };
            geometry.extend_from_slice(&normalized.to_le_bytes());
        }
        geometry.extend_from_slice(&0u16.to_le_bytes());
        geometry.extend_from_slice(&0.0f32.to_le_bytes());
        geometry.extend_from_slice(&0.0f32.to_le_bytes());
        geometry.extend_from_slice(&normal);
        geometry.extend_from_slice(&[255, 255, 255, 255]);
    }
    let index_offset = geometry.len();
    let pattern = if matches!(side, CutSide::PosX | CutSide::NegZ) {
        [0u16, 1, 2, 0, 2, 3]
    } else {
        [0u16, 2, 1, 0, 3, 2]
    };
    for index in pattern {
        geometry.extend_from_slice(&index.to_le_bytes());
    }
    let info = PreviewInfo {
        triangle_count: 2,
        part_count: 1,
        min: origin,
        max: [
            origin[0] + extent[0],
            origin[1] + extent[1],
            origin[2] + extent[2],
        ],
        ..PreviewInfo::default()
    };
    MeshBatch {
        geometry,
        vertex_stride: VERTEX_STRIDE as u32,
        parts: vec![MeshPart {
            vertex_offset: 0,
            index_offset,
            vertex_count: 4,
            index_count: 6,
            index_size: 2,
            alpha_mode: 2,
            texture_index: 0,
            cut_side: side,
            cut_group: group,
            liquid: (group == CutGroup::Water).then_some(Liquid::Water),
            cap: false,
            class: PartClass::Terrain,
            min: info.min,
            max: info.max,
        }],
        caps: Vec::new(),
        shaded_caps: None,
        textures: vec![Texture {
            index: 0,
            pixels: vec![255; 4],
            width: 1,
            height: 1,
            repeat: false,
        }],
        origin,
        extent,
        source_min: origin,
        source_max: info.max,
        chunk_coord: Some(coord),
        vertex_count: 4,
        index_count: 6,
        info,
    }
}

/// One blended face per height, side by side along Z on the column's +X boundary.
pub(crate) fn cut_cells(coord: Coord, group: CutGroup, heights: &[f32]) -> MeshBatch {
    let plane = ((coord.0 + 1) * WIDTH) as f32 - 0.5;
    let base_z = (coord.2 * WIDTH) as f32;
    let origin = [plane, -0.5, base_z - 0.5];
    let extent = [0.0, 1.0, heights.len() as f32];
    let count = heights.len() as u32;
    let normal = [127u8, 0, 0, 0];
    let mut geometry = Vec::new();
    for (cell, &height) in heights.iter().enumerate() {
        let z = base_z + cell as f32;
        let corners = [
            [plane, -0.5, z - 0.5],
            [plane, -0.5 + height, z - 0.5],
            [plane, -0.5 + height, z + 0.5],
            [plane, -0.5, z + 0.5],
        ];
        for corner in corners {
            for axis in 0..3 {
                let normalized: u16 = if extent[axis] > 0.0 {
                    (((corner[axis] - origin[axis]) / extent[axis] * 65535.0).round())
                        .clamp(0.0, 65535.0) as u16
                } else {
                    0
                };
                geometry.extend_from_slice(&normalized.to_le_bytes());
            }
            geometry.extend_from_slice(&0u16.to_le_bytes());
            geometry.extend_from_slice(&0.0f32.to_le_bytes());
            geometry.extend_from_slice(&0.0f32.to_le_bytes());
            geometry.extend_from_slice(&normal);
            geometry.extend_from_slice(&[255, 255, 255, 255]);
        }
    }
    let index_offset = geometry.len();
    for quad in 0..count as u16 {
        for index in [0u16, 1, 2, 0, 2, 3] {
            geometry.extend_from_slice(&(quad * 4 + index).to_le_bytes());
        }
    }
    let info = PreviewInfo {
        triangle_count: u64::from(count) * 2,
        part_count: 1,
        min: origin,
        max: [
            origin[0] + extent[0],
            origin[1] + extent[1],
            origin[2] + extent[2],
        ],
        ..PreviewInfo::default()
    };
    MeshBatch {
        geometry,
        vertex_stride: VERTEX_STRIDE as u32,
        parts: vec![MeshPart {
            vertex_offset: 0,
            index_offset,
            vertex_count: count * 4,
            index_count: count * 6,
            index_size: 2,
            alpha_mode: 2,
            texture_index: 0,
            cut_side: CutSide::PosX,
            cut_group: group,
            liquid: (group == CutGroup::Water).then_some(Liquid::Water),
            cap: false,
            class: PartClass::Terrain,
            min: info.min,
            max: info.max,
        }],
        caps: Vec::new(),
        shaded_caps: None,
        textures: vec![Texture {
            index: 0,
            pixels: vec![255; 4],
            width: 1,
            height: 1,
            repeat: false,
        }],
        origin,
        extent,
        source_min: origin,
        source_max: info.max,
        chunk_coord: Some(coord),
        vertex_count: count * 4,
        index_count: count * 6,
        info,
    }
}

fn cut_index_count(update: &TerrainUpdate, coord: Coord) -> u32 {
    update
        .cuts
        .iter()
        .find(|update| update.coord == coord)
        .and_then(|update| update.parts.first())
        .map_or(u32::MAX, |part| part.index_count)
}

fn flip_x_normal(mut batch: MeshBatch) -> MeshBatch {
    for vertex in 0..batch.vertex_count as usize {
        let normal = &mut batch.geometry[vertex * VERTEX_STRIDE + 16];
        *normal = if *normal == 127 { 129 } else { 127 };
    }
    batch
}

#[test]
fn inward_facing_cut_quad_still_cancels_with_its_neighbour() {
    let mut terrain = Terrain::default();
    let mut left = flip_x_normal(cut_batch((0, 0, 0), CutSide::PosX, CutGroup::Water));
    let first = terrain.insert((0, 0, 0), &mut left);
    assert_eq!(cut_index_count(&first, (0, 0, 0)), 6);
    let mut right = cut_batch((1, 0, 0), CutSide::NegX, CutGroup::Water);
    let joined = terrain.insert((1, 0, 0), &mut right);
    assert_eq!(cut_index_count(&joined, (0, 0, 0)), 0);
    assert_eq!(cut_index_count(&joined, (1, 0, 0)), 0);
}

#[test]
fn invalid_cut_quad_stays_visible_without_disabling_its_part() {
    let mut terrain = Terrain::default();
    let mut left = cut_cells((0, 0, 0), CutGroup::Water, &[1.0, 0.1]);
    let first = terrain.insert((0, 0, 0), &mut left);
    assert_eq!(cut_index_count(&first, (0, 0, 0)), 12);
    let mut right = cut_batch((1, 0, 0), CutSide::NegX, CutGroup::Water);
    let joined = terrain.insert((1, 0, 0), &mut right);
    assert_eq!(
        cut_index_count(&joined, (0, 0, 0)),
        6,
        "the low-height quad stays visible"
    );
    assert_eq!(
        cut_index_count(&joined, (1, 0, 0)),
        0,
        "the valid cell still cancels across the cut"
    );
}

#[test]
fn translucent_cut_faces_cancel_only_while_both_columns_are_resident() {
    let mut terrain = Terrain::default();
    let mut left = cut_batch((0, 0, 0), CutSide::PosX, CutGroup::Ice);
    let first = terrain.insert((0, 0, 0), &mut left);
    assert_eq!(cut_index_count(&first, (0, 0, 0)), 6);
    let mut right = cut_batch((1, 0, 0), CutSide::NegX, CutGroup::Ice);
    let joined = terrain.insert((1, 0, 0), &mut right);
    assert_eq!(cut_index_count(&joined, (0, 0, 0)), 0);
    assert_eq!(cut_index_count(&joined, (1, 0, 0)), 0);
    let removed = terrain.remove(&[(1, 0, 0)]);
    assert_eq!(cut_index_count(&removed, (1, 0, 0)), 6);
    assert_eq!(cut_index_count(&removed, (0, 0, 0)), 6);
}

#[test]
fn opaque_cut_mask_covers_translucent_cut_faces() {
    let mut terrain = Terrain::default();
    let mut left = cut_batch((0, 0, 0), CutSide::PosX, CutGroup::Ice);
    terrain.insert((0, 0, 0), &mut left);
    let mut solid = stone([16, 0, 0]);
    let joined = terrain.insert((1, 0, 0), &mut solid);
    assert_eq!(cut_index_count(&joined, (0, 0, 0)), 0);
    let removed = terrain.remove(&[(1, 0, 0)]);
    assert_eq!(cut_index_count(&removed, (0, 0, 0)), 6);
}

#[test]
fn shader_batches_keep_their_geometry_while_cut_faces_cancel_across_columns() {
    let mut terrain = Terrain::default();
    let mut water = shaded(cut_cells((0, 0, 0), CutGroup::Water, &[1.0; 2]));
    let mut stone = shaded(stone([16, 0, 0]));
    let mut more = shaded(cut_batch((1, 0, 0), CutSide::NegX, CutGroup::Water));
    let originals = [&water, &stone, &more].map(|batch| batch.geometry.clone());

    terrain.insert((0, 0, 0), &mut water);
    for neighbour in [&mut stone, &mut more] {
        let joined = terrain.insert((1, 0, 0), neighbour);
        assert!(joined.patches.is_empty() && joined.caps.instances.is_empty());
        let cut = joined.cuts.iter().find(|cut| cut.coord == (0, 0, 0));
        let kept = &cut.unwrap().parts[0].indices;
        assert_eq!(kept[..], originals[0][water.parts[0].index_offset + 12..]);
        let alone = terrain.remove(&[(1, 0, 0)]);
        assert_eq!(cut_index_count(&alone, (0, 0, 0)), 12);
    }
    assert_eq!([water, stone, more].map(|batch| batch.geometry), originals);
    terrain.remove(&[(0, 0, 0)]);
    assert_eq!(terrain.resident_bytes(0), 0);
}

#[test]
fn a_partial_opaque_face_leaves_the_water_beside_it_visible() {
    let mut terrain = Terrain::default();
    let mut water = shaded(cut_cells((0, 0, 0), CutGroup::Water, &[1.0]));
    let mut slab = shaded(stone([16, 0, 0]));
    slab.extent[1] = 0.9375;
    terrain.insert((0, 0, 0), &mut water);
    let joined = terrain.insert((1, 0, 0), &mut slab);
    assert!(joined.patches.is_empty());
    assert_ne!(cut_index_count(&joined, (0, 0, 0)), 0);
}

#[test]
fn transparent_geometry_does_not_occlude_solid_terrain() {
    let mut terrain = Terrain::default();
    let mut solid = stone([15, 0, 0]);
    let mut blend = stone([16, 0, 0]);
    for part in &mut blend.parts {
        part.alpha_mode = 2;
    }
    let first = terrain.insert((0, 0, 0), &mut solid);
    let original = blend.geometry.clone();
    assert!(terrain.insert((1, 0, 0), &mut blend).patches.is_empty());
    assert_eq!(blend.geometry, original);
    assert_eq!(first.patches[0].instances.len(), 6 * 24);
}

/// Sum of rendered alpha after advancing column motion by `dt`.
fn animated_coverage(
    device: &rune::wgpu::Device,
    queue: &rune::wgpu::Queue,
    scene: &mut crate::render::context::LiveScene,
    camera: &crate::render::camera::Camera,
    dt: f32,
) -> u32 {
    animated_alpha(device, queue, scene, camera, dt)
        .into_iter()
        .map(u32::from)
        .sum()
}

/// Per-pixel rendered alpha after advancing column motion by `dt`.
fn animated_alpha(
    device: &rune::wgpu::Device,
    queue: &rune::wgpu::Queue,
    scene: &mut crate::render::context::LiveScene,
    camera: &crate::render::camera::Camera,
    dt: f32,
) -> Vec<u8> {
    alpha(&animated_frame(device, queue, scene, camera, dt))
}

fn alpha(image: &crate::preview_image::PreviewImage) -> Vec<u8> {
    image.rgba().iter().skip(3).step_by(4).copied().collect()
}

pub(crate) fn animated_frame(
    device: &rune::wgpu::Device,
    queue: &rune::wgpu::Queue,
    scene: &mut crate::render::context::LiveScene,
    camera: &crate::render::camera::Camera,
    dt: f32,
) -> crate::preview_image::PreviewImage {
    scene.advance_terrain(dt, false);
    let mut encoder = device.create_command_encoder(&Default::default());
    let (view, _) = scene.encode(&mut encoder, (128, 128), camera).unwrap();
    read_frame(device, queue, encoder, view.texture())
}

/// Submits `encoder` and reads back its 128 pixel wide target.
pub(in crate::world) fn read_frame(
    device: &rune::wgpu::Device,
    queue: &rune::wgpu::Queue,
    mut encoder: rune::wgpu::CommandEncoder,
    texture: &rune::wgpu::Texture,
) -> crate::preview_image::PreviewImage {
    use crate::render::capture::CaptureJob;
    use crate::render::context::TARGET_FORMAT;
    use rune::wgpu;

    let pixels = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 128 * 512,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &pixels,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(512),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    queue.submit(Some(encoder.finish()));
    CaptureJob::new(device.clone(), pixels, 128, 128, 512, TARGET_FORMAT)
        .finish()
        .unwrap()
}

#[test]
fn translated_columns_keep_the_same_seam_motion_and_fog() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, request_headless_device};

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the terrain origin test");
        return;
    };
    let factory = LiveScene::new(&device, &queue);
    let render = |shift: i32| {
        let mut scene = factory.fork();
        let window = scene.upload_window(1);
        let mut terrain = Terrain::default();
        let mut camera = Camera::new();
        let x = (shift * WIDTH) as f32;
        let z = -x;
        camera.resize(128.0, 128.0);
        camera.set_world([x + 32.0, 0.0, z + 8.0], 48.0, false);
        scene.prepare([x + 15.5, -8.5, z - 0.5], [x + 47.5, 7.5, z + 15.5]);
        scene.set_world_fog(true);
        // The second column enters across a tile boundary. Translating by
        // whole chunks must not change the transition, wall or fog samples.
        for i in [1, 2] {
            let coord = (shift + i, 0, -shift);
            let mut batch = stone([coord.0 * WIDTH, -8, coord.2 * WIDTH]);
            batch.extent = [16.0; 3];
            batch.chunk_coord = Some(coord);
            let mut patches = terrain.insert(coord, &mut batch);
            let permit = window.acquire(4096, &|| Ok(())).unwrap();
            scene
                .update_terrain(Some(&batch), &[], &mut patches, permit)
                .unwrap();
            if i == 1 {
                scene.advance_terrain(1.0, false);
            }
        }
        let entering = animated_frame(&device, &queue, &mut scene, &camera, 0.22);
        // In plan view every ray points straight down. No edge recedes,
        // even when the projected eye lies in the middle of a patch.
        camera.set_orthographic(true);
        camera.set_orientation(0.0, std::f32::consts::FRAC_PI_2);
        let top = animated_frame(&device, &queue, &mut scene, &camera, 1.0);
        scene.set_world_fog(false);
        let clear = animated_frame(&device, &queue, &mut scene, &camera, 0.0);
        assert!(
            top.rgba() == clear.rgba(),
            "vertical rays produced edge fog"
        );
        entering
    };
    let near = render(0);
    let far = render(400_000);
    assert!(
        near.rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| (1..255).contains(&p[3]))
    );
    assert!(near.rgba() == far.rgba(), "the translated frame changed");
}

#[test]
fn a_block_shades_what_lies_behind_it_from_the_sun() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, request_headless_device};

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the shadow test");
        return;
    };
    let factory = LiveScene::new(&device, &queue);
    // Brightness at the top of a block, seen from straight above.
    let top = |sun: Option<f32>, casters: &[[i32; 3]]| {
        let mut scene = factory.fork();
        let window = scene.upload_window(1);
        let mut terrain = Terrain::default();
        let mut camera = Camera::new();
        camera.resize(128.0, 128.0);
        camera.set_world([0.0, -8.0, 15.0], 48.0, true);
        camera.set_orientation(0.0, std::f32::consts::FRAC_PI_2);
        scene.prepare([-8.5, -8.5, -8.5], [8.5, 8.5, 32.5]);
        scene.set_world_sun(sun);
        for &[x, y, z] in [[0, -8, 15]].iter().chain(casters) {
            let coord = (x.div_euclid(WIDTH), 0, z.div_euclid(WIDTH));
            let mut batch = stone([x, y, z]);
            batch.chunk_coord = Some(coord);
            let mut patches = terrain.insert(coord, &mut batch);
            let permit = window.acquire(4096, &|| Ok(())).unwrap();
            scene
                .update_terrain(Some(&batch), &[], &mut patches, permit)
                .unwrap();
        }
        scene.advance_terrain(1.0, true);
        let image = animated_frame(&device, &queue, &mut scene, &camera, 0.0);
        let export = scene.capture((128, 128), &camera).unwrap();
        assert!(image.rgba() == export.finish().unwrap().rgba());
        image.rgba()[(64 * 128 + 64) * 4]
    };
    let noon = Some(12.0 * 60.0);
    let open = top(noon, &[]);
    assert_eq!(open, top(None, &[]), "sunlit tops keep their brightness");
    // The noon sun leans south, so the caster stands high to the south.
    let south = [[0, 4, 22]];
    assert!(top(noon, &south) < open - 20);
    assert_eq!(top(None, &south), open);
    // By mid-afternoon the sun has moved west, and the same shadow falls elsewhere.
    assert_eq!(top(Some(15.0 * 60.0), &south), open);
}

#[test]
fn images_do_not_depend_on_what_freed_memory_held() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, ThumbnailRenderer, request_headless_device};
    use rune::wgpu;

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the reused memory test");
        return;
    };
    let (min, max) = ([-0.5; 3], [0.5; 3]);
    let render = || {
        let mut scene = LiveScene::new(&device, &queue);
        let window = scene.upload_window(1);
        let mut camera = Camera::new();
        camera.set_model_bounds(min, max);
        camera.resize(128.0, 128.0);
        scene.prepare(min, max);
        let mut batch = stone([0; 3]);
        batch.chunk_coord = Some((0, 0, 0));
        let mut patches = Terrain::default().insert((0, 0, 0), &mut batch);
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        scene
            .update_terrain(Some(&batch), &[], &mut patches, permit)
            .unwrap();
        let export = scene.capture((128, 128), &camera).unwrap();

        let mut thumbnails = ThumbnailRenderer::from_device(&device, &queue);
        thumbnails.prepare(min, max);
        thumbnails
            .attach_checked(&stone([0; 3]), || Ok(()))
            .unwrap();
        let thumbnail = thumbnails.begin_capture_checked(128, || Ok(())).unwrap();
        [export, thumbnail].map(|job| job.finish().unwrap().rgba().to_vec())
    };
    let clean = render();
    assert!(clean.iter().all(|rgba| rgba.iter().any(|&byte| byte > 0)));

    let junk = 1.0e6_f32.to_le_bytes().repeat(1024);
    let used: Vec<_> = (0..256)
        .map(|_| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: junk.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buffer, 0, &junk);
            buffer
        })
        .collect();
    queue.submit([]);
    drop(used);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(render() == clean);
}

#[test]
fn a_sinking_column_does_not_shade_itself() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, request_headless_device};

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the sinking shadow test");
        return;
    };
    let factory = LiveScene::new(&device, &queue);
    // Brightness of a leaving block's top between two redraws of the shadow map.
    let tops = |sun: Option<f32>| {
        let mut scene = factory.fork();
        let window = scene.upload_window(1);
        let mut terrain = Terrain::default();
        let mut camera = Camera::new();
        camera.resize(128.0, 128.0);
        camera.set_world([0.0, -8.0, 15.0], 48.0, true);
        camera.set_orientation(0.0, std::f32::consts::FRAC_PI_2);
        scene.prepare([-8.5, -8.5, -8.5], [8.5, 8.5, 32.5]);
        scene.set_world_sun(sun);
        let coord = (0, 0, 0);
        let mut batch = stone([0, -8, 15]);
        batch.chunk_coord = Some(coord);
        let mut patches = terrain.insert(coord, &mut batch);
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        scene
            .update_terrain(Some(&batch), &[], &mut patches, permit)
            .unwrap();
        scene.advance_terrain(1.0, true);
        animated_frame(&device, &queue, &mut scene, &camera, 0.0);
        let mut patches = terrain.remove(&[coord]);
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        scene
            .update_terrain(None, &[coord], &mut patches, permit)
            .unwrap();
        [0.0, 0.03, 0.03].map(|dt| {
            let image = animated_frame(&device, &queue, &mut scene, &camera, dt);
            image.rgba()[(64 * 128 + 64) * 4]
        })
    };
    let open = tops(None);
    assert!(open[2] > 0, "the column is still visible");
    assert_eq!(tops(Some(12.0 * 60.0)), open);
}

#[test]
fn translucent_cut_cancel_waits_for_the_entering_neighbour_to_settle() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, request_headless_device};

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the translucent cut test");
        return;
    };
    let mut scene = LiveScene::new(&device, &queue);
    let window = scene.upload_window(1);
    let mut terrain = Terrain::default();
    let mut camera = Camera::new();
    let (min, max) = ([-2.0, -2.0, -2.0], [2.0, 2.0, 2.0]);
    camera.set_model_bounds(min, max);
    camera.resize(128.0, 128.0);
    scene.prepare(min, max);
    let load = |scene: &mut LiveScene, terrain: &mut Terrain, coord, batch: &mut MeshBatch| {
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        let mut update = terrain.insert(coord, batch);
        scene
            .update_terrain(Some(batch), &[], &mut update, permit)
            .unwrap();
    };
    let remove = |scene: &mut LiveScene, terrain: &mut Terrain, coord| {
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        let mut update = terrain.remove(&[coord]);
        scene
            .update_terrain(None, &[coord], &mut update, permit)
            .unwrap();
    };

    let mut left = cut_batch((-1, 0, 0), CutSide::PosX, CutGroup::Ice);
    load(&mut scene, &mut terrain, (-1, 0, 0), &mut left);
    let single = animated_coverage(&device, &queue, &mut scene, &camera, 1.0);
    assert!(single > 0, "the exposed translucent cut should render");

    let mut right = cut_batch((0, 0, 0), CutSide::NegX, CutGroup::Ice);
    load(&mut scene, &mut terrain, (0, 0, 0), &mut right);
    let entering = animated_coverage(&device, &queue, &mut scene, &camera, 0.0);
    assert_eq!(
        entering, single,
        "the wall must stay visible while the neighbour enters"
    );
    let settled = animated_coverage(&device, &queue, &mut scene, &camera, 1.0);
    assert_eq!(settled, 0, "both cancelled cut faces must disappear");

    remove(&mut scene, &mut terrain, (0, 0, 0));
    let restored = animated_coverage(&device, &queue, &mut scene, &camera, 1.0);
    assert_eq!(restored, single, "removing the neighbour restores the cut");
}

#[test]
fn a_cut_change_leaves_a_frame_recorded_before_it_alone() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, request_headless_device};

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the recorded cut test");
        return;
    };
    let mut scene = LiveScene::new(&device, &queue);
    let window = scene.upload_window(1);
    let mut terrain = Terrain::default();
    let mut camera = Camera::new();
    let (min, max) = ([-2.0; 3], [2.0; 3]);
    camera.set_model_bounds(min, max);
    camera.resize(128.0, 128.0);
    scene.prepare(min, max);
    let left = (-1, 0, 0);
    let right = (0, 0, 0);
    let show = |scene: &mut LiveScene, terrain: &mut Terrain, coord, mut batch| {
        let mut update = terrain.insert(coord, &mut batch);
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        scene
            .update_terrain(Some(&batch), &[], &mut update, permit)
            .unwrap();
        scene.advance_terrain(1.0, true);
    };
    let cover = || cut_batch(right, CutSide::NegX, CutGroup::Ice);
    let cells = cut_cells(left, CutGroup::Ice, &[1.0; 2]);
    show(&mut scene, &mut terrain, left, cells);
    show(&mut scene, &mut terrain, right, cover());

    let mut encoder = device.create_command_encoder(&Default::default());
    let (view, _) = scene.encode(&mut encoder, (128, 128), &camera).unwrap();
    let texture = view.texture().clone();
    let mut update = terrain.remove(&[right]);
    let permit = window.acquire(4096, &|| Ok(())).unwrap();
    scene
        .update_terrain(None, &[right], &mut update, permit)
        .unwrap();
    let recorded = alpha(&read_frame(&device, &queue, encoder, &texture));

    let both = animated_alpha(&device, &queue, &mut scene, &camera, 1.0);
    show(&mut scene, &mut terrain, right, cover());
    let one = animated_alpha(&device, &queue, &mut scene, &camera, 0.0);
    assert!(both != one && one.iter().any(|alpha| *alpha > 0));
    assert!(recorded == one, "the recorded frame drew the later cut");
}

#[test]
fn neighbouring_cut_faces_stay_while_a_column_enters_beside_a_leaving_one() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, request_headless_device};

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the seam test");
        return;
    };
    let mut scene = LiveScene::new(&device, &queue);
    let window = scene.upload_window(1);
    let mut terrain = Terrain::default();
    let mut camera = Camera::new();
    let (min, max) = ([-2.0, -25.0, -2.0], [2.0, 2.0, 2.0]);
    camera.set_model_bounds(min, max);
    camera.resize(128.0, 128.0);
    scene.prepare(min, max);
    // Shown, entering and leaving columns share one patch tile; the leaving
    // one sits outside the view.
    let mut change = |scene: &mut LiveScene, x: i32, origin: f32, load: bool| {
        let coord = (x, 0, -1);
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        if load {
            let mut batch = stone([x, 0, -1]);
            batch.extent = [4.0; 3];
            batch.origin = [origin, -0.5, -4.5];
            batch.chunk_coord = Some(coord);
            let mut patches = terrain.insert(coord, &mut batch);
            scene.update_terrain(Some(&batch), &[], &mut patches, permit)
        } else {
            let mut patches = terrain.remove(&[coord]);
            scene.update_terrain(None, &[coord], &mut patches, permit)
        }
        .unwrap();
    };
    change(&mut scene, -1, -4.5, true);
    change(&mut scene, 1, 27.5, true);
    let shown = animated_coverage(&device, &queue, &mut scene, &camera, 1.0);
    change(&mut scene, 0, -0.5, true);
    change(&mut scene, 1, 27.5, false);
    let entering = animated_coverage(&device, &queue, &mut scene, &camera, 0.001);
    assert!(
        entering.abs_diff(shown) < shown / 100,
        "{entering} vs {shown}"
    );
}

#[test]
fn fading_column_keeps_the_neighbour_walls_behind_it_covered() {
    use crate::render::camera::Camera;
    use crate::render::context::{LiveScene, request_headless_device};

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the fade test");
        return;
    };
    let mut scene = LiveScene::new(&device, &queue);
    let window = scene.upload_window(1);
    let mut terrain = Terrain::default();
    let mut camera = Camera::new();
    let (min, max) = ([-16.5, -24.5, -16.5], [31.5, 31.5, 31.5]);
    camera.set_model_bounds(min, max);
    camera.resize(128.0, 128.0);
    scene.prepare(min, max);
    let mut load = |scene: &mut LiveScene, (x, z): (i32, i32)| {
        let coord = (x, 0, z);
        let permit = window.acquire(1 << 16, &|| Ok(())).unwrap();
        let mut batch = stone([x, 0, z]);
        batch.extent = [16.0, 32.0, 16.0];
        batch.origin = [x as f32 * 16.0 - 0.5, -0.5, z as f32 * 16.0 - 0.5];
        batch.chunk_coord = Some(coord);
        let mut patches = terrain.insert(coord, &mut batch);
        scene
            .update_terrain(Some(&batch), &[], &mut patches, permit)
            .unwrap();
    };
    // A ring of settled columns around an empty one, so the camera sees
    // neighbour walls behind the centre from any orbit.
    for neighbour in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
        load(&mut scene, neighbour);
    }
    let ring = animated_alpha(&device, &queue, &mut scene, &camera, 1.0);
    load(&mut scene, (0, 0));
    let entering = animated_alpha(&device, &queue, &mut scene, &camera, 0.3);
    let uncovered = ring
        .iter()
        .zip(&entering)
        .filter(|&(&before, &during)| before == u8::MAX && during < u8::MAX)
        .count();
    let covered = ring.iter().filter(|&&a| a == u8::MAX).count();
    // Allows MSAA samples on the rim where merged faces meet the moving cell.
    assert!(
        uncovered < covered / 100,
        "{uncovered} of {covered} covered pixels lost"
    );
}

#[test]
fn columns_rise_and_sink_independently_of_the_merged_surface() {
    use crate::render::camera::Camera;
    use crate::render::capture::CaptureJob;
    use crate::render::context::{LiveScene, TARGET_FORMAT, request_headless_device};
    use rune::wgpu;

    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the column animation test");
        return;
    };
    let mut scene = LiveScene::new(&device, &queue);
    let window = scene.upload_window(1);
    let mut terrain = Terrain::default();
    let mut camera = Camera::new();
    let min = [-2.0, -25.0, -2.0];
    let max = [2.0, 2.0, 2.0];
    camera.set_model_bounds(min, max);
    camera.resize(128.0, 128.0);
    scene.prepare(min, max);
    let mut change = |scene: &mut LiveScene, x, load| {
        let coord = (x, 0, -1);
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        if load {
            let mut batch = stone([x, 0, -1]);
            batch.extent = [4.0; 3];
            batch.origin = [if x < 0 { -4.5 } else { -0.5 }, -0.5, -4.5];
            batch.chunk_coord = Some(coord);
            let mut patches = terrain.insert(coord, &mut batch);
            scene
                .update_terrain(Some(&batch), &[], &mut patches, permit)
                .unwrap();
        } else {
            let mut patches = terrain.remove(&[coord]);
            scene
                .update_terrain(None, &[coord], &mut patches, permit)
                .unwrap();
        }
    };
    let opacity = |rgba: &[u8]| {
        rgba.as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| u32::from(pixel[3]))
            .sum::<u32>()
    };
    let render = |scene: &mut LiveScene, camera: &Camera, dt: f32, reduced| {
        let moving = scene.advance_terrain(dt, reduced);
        let mut encoder = device.create_command_encoder(&Default::default());
        let (view, changed) = scene.encode(&mut encoder, (128, 128), camera).unwrap();
        let pixels = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 128 * 512,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let texture = view.texture();
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &pixels,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(512),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        queue.submit(Some(encoder.finish()));
        let image = CaptureJob::new(device.clone(), pixels, 128, 128, 512, TARGET_FORMAT)
            .finish()
            .unwrap();
        (image, moving, changed)
    };
    let frame = |scene: &mut LiveScene, dt, reduced| {
        let (image, moving, changed) = render(scene, &camera, dt, reduced);
        let mut rows = image
            .rgba()
            .as_chunks::<{ 128 * 4 }>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(y, row)| row.as_chunks::<4>().0.iter().any(|p| p[3] > 0).then_some(y));
        let first = rows.next();
        let last = rows.next_back().or(first);
        ((first, last, opacity(image.rgba())), moving, changed)
    };
    change(&mut scene, -1, true);
    let (single, moving, _) = frame(&mut scene, 0.0, true);
    assert!(!moving && single.0.is_some());
    // The block sits at the +X/+Z corner of its column. Orbiting around
    // it turns those same foreground cuts into the receding perimeter.
    let mut opposite = camera.clone();
    opposite.orbit(390.0, 0.0);
    for (view, receding) in [(&camera, false), (&opposite, true)] {
        let clear = render(&mut scene, view, 0.0, false).0;
        scene.set_world_fog(true);
        let fog = render(&mut scene, view, 0.0, false).0;
        assert!(
            clear
                .rgba()
                .iter()
                .skip(3)
                .step_by(4)
                .eq(fog.rgba().iter().skip(3).step_by(4))
        );
        assert_eq!(clear.rgba() != fog.rgba(), receding);
        scene.set_world_fog(false);
    }
    change(&mut scene, 0, true);
    let (first, moving, _) = frame(&mut scene, 0.001, false);
    assert!(moving && first.2.abs_diff(single.2) < single.2 / 100);
    let (rising, moving, _) = frame(&mut scene, 0.16, false);
    assert!(moving && rising.1 > single.1);
    assert_eq!(
        rising.0, single.0,
        "the neighbouring column must stay still"
    );
    let export = scene
        .capture((128, 128), &camera)
        .unwrap()
        .finish()
        .unwrap();
    let (both, moving, _) = frame(&mut scene, 0.5, false);
    assert!(!moving && both.1 < rising.1);
    assert!(single.2 < rising.2 && rising.2 < both.2);
    let exported_bottom = export
        .rgba()
        .as_chunks::<{ 128 * 4 }>()
        .0
        .iter()
        .rposition(|row| row.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    assert_eq!(exported_bottom, both.1);
    assert_eq!(opacity(export.rgba()), both.2);
    assert_eq!(frame(&mut scene, 0.01, false), (both, false, false));
    scene.set_world_fog(true);
    let (hazy, _, changed) = frame(&mut scene, 0.0, false);
    assert!(changed);
    assert_eq!(hazy, both);
    let clear = scene
        .capture((128, 128), &camera)
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(opacity(clear.rgba()), both.2);
    scene.set_world_fog(false);
    assert_eq!(frame(&mut scene, 0.0, false), (both, false, true));
    change(&mut scene, 0, false);
    let (initial, moving, _) = frame(&mut scene, 0.01, false);
    assert!(moving && initial.2.abs_diff(both.2) < both.2 / 50);
    let (leaving, moving, _) = frame(&mut scene, 0.16, false);
    assert!(moving && leaving.1 > both.1);
    assert!(single.2 < leaving.2 && leaving.2 < both.2);
    assert_eq!(leaving.0, single.0);
    change(&mut scene, 0, true);
    let (reversed, _, _) = frame(&mut scene, 0.0, false);
    assert_eq!((reversed.0, reversed.1), (leaving.0, leaving.1));
    // Re-merging changes MSAA coverage along the shared edge.
    assert!(reversed.2.abs_diff(leaving.2) < leaving.2 / 100);
    assert_eq!(frame(&mut scene, 0.0, true), (both, false, true));
    scene.set_world_fog(true);
    assert_eq!(frame(&mut scene, 0.0, false).0, hazy);
    scene.set_world_fog(false);
    change(&mut scene, 0, false);
    assert_eq!(frame(&mut scene, 0.5, false), (single, false, true));
    scene.set_world_fog(true);
    assert_eq!(frame(&mut scene, 0.0, false).0, single);
    scene.set_world_fog(false);
    change(&mut scene, -1, false);
    let (last, moving, _) = frame(&mut scene, 0.16, false);
    assert!(moving && last.0 > single.0);
    assert!((single.2 / 4..single.2 * 3 / 4).contains(&last.2));
    assert_eq!(
        frame(&mut scene, 0.5, false),
        ((None, None, 0), false, true)
    );
    change(&mut scene, 0, true);
    change(&mut scene, 0, false);
    assert_eq!(frame(&mut scene, 0.02, false).0.2, 0);
}
