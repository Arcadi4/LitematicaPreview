use super::*;
use crate::render::camera::Camera;
use crate::render::context::{LiveScene, request_headless_device};
use litematica_preview_core::Texture;

// Cells are (horizontal offset along the cut, layer). Water has both windings
// and a shallow top so neither the normal nor a rounded top identifies a cell.
fn wall(coord: Coord, side: CutSide, group: CutGroup, cells: &[(u16, u16)]) -> MeshBatch {
    let axis = match side {
        CutSide::NegX | CutSide::PosX => 0,
        CutSide::NegZ | CutSide::PosZ => 2,
        CutSide::None => unreachable!(),
    };
    let positive = matches!(side, CutSide::PosX | CutSide::PosZ);
    let mut origin = [
        (coord.0 * WIDTH) as f32 - 0.5,
        -0.5,
        (coord.2 * WIDTH) as f32 - 0.5,
    ];
    if positive {
        origin[axis] += WIDTH as f32;
    }
    let mut extent = [16.0; 3];
    extent[axis] = 0.0;
    let mut geometry = Vec::new();
    let mut indices = Vec::new();
    let water = group == CutGroup::Water;
    for &(u, y) in cells {
        let low = (u32::from(u) * 65535 / 16) as u16;
        let high = ((u32::from(u) + 1) * 65535 / 16) as u16;
        let bottom = y * 4096;
        let top = bottom + if water { 1024 } else { 4096 };
        for back in 0..=usize::from(water) {
            let outward = positive == (back == 0);
            let mut normal = [0; 4];
            normal[axis] = if outward { 127 } else { 129 };
            let base = (geometry.len() / VERTEX_STRIDE) as u16;
            for (horizontal, vertical) in [(low, bottom), (low, top), (high, top), (high, bottom)] {
                let mut position = [0, vertical, 0, 0];
                position[2 - axis] = horizontal;
                for value in position {
                    geometry.extend_from_slice(&value.to_le_bytes());
                }
                geometry.extend_from_slice(&[0; 8]);
                geometry.extend_from_slice(&normal);
                geometry.extend_from_slice(&[255; 4]);
            }
            let pattern = if outward == (axis == 0) {
                [0, 1, 2, 0, 2, 3]
            } else {
                [0, 2, 1, 0, 3, 2]
            };
            for index in pattern {
                indices.extend_from_slice(&(base + index).to_le_bytes());
            }
        }
    }
    let vertex_count = (geometry.len() / VERTEX_STRIDE) as u32;
    let index_count = (indices.len() / 2) as u32;
    let index_offset = geometry.len();
    geometry.extend(indices);
    let info = PreviewInfo {
        triangle_count: u64::from(index_count / 3),
        part_count: 1,
        min: origin,
        max: std::array::from_fn(|axis| origin[axis] + extent[axis]),
        ..PreviewInfo::default()
    };
    let solid = group == CutGroup::None;
    MeshBatch {
        geometry,
        vertex_stride: VERTEX_STRIDE as u32,
        parts: vec![MeshPart {
            vertex_count,
            index_count,
            texture_index: u32::from(solid),
            alpha_mode: if solid { 0 } else { 2 },
            vertex_offset: 0,
            index_offset,
            index_size: 2,
            cut_side: if solid { CutSide::None } else { side },
            cut_group: group,
            min: info.min,
            max: info.max,
        }],
        textures: vec![Texture {
            index: u32::from(solid),
            width: 1,
            height: 1,
            pixels: vec![255, 255, 255, 160],
            repeat: solid,
        }],
        origin,
        extent,
        source_min: info.min,
        source_max: info.max,
        chunk_coord: Some(coord),
        vertex_count,
        index_count,
        info,
    }
}

fn indices(update: &TerrainUpdate, coord: Coord) -> &[u8] {
    &update
        .cuts
        .iter()
        .find(|cut| cut.coord == coord)
        .unwrap()
        .indices
}

#[test]
fn water_cancels_both_windings_per_cell_and_restores_original_indices() {
    let mut terrain = Terrain::default();
    let a = (-1, 0, -1);
    let b = (0, 0, -1);
    let mut left = wall(
        a,
        CutSide::PosX,
        CutGroup::Water,
        &[(15, 0), (15, 1), (0, 0)],
    );
    let mut right = wall(b, CutSide::NegX, CutGroup::Water, &[(15, 0)]);
    assert!(terrain.insert(a, &mut left).cuts.is_empty());
    let original = &left.geometry[left.parts[0].index_offset..];
    let joined = terrain.insert(b, &mut right);
    assert_eq!(indices(&joined, a), &original[24..]);
    assert!(indices(&joined, b).is_empty());
    let info = terrain.info(PreviewInfo {
        triangle_count: 16,
        part_count: 2,
        ..PreviewInfo::default()
    });
    assert_eq!((info.triangle_count, info.part_count), (8, 1));

    let removed = terrain.remove(&[b]);
    assert_eq!(indices(&removed, a), original);
    assert_eq!(terrain.info(left.info).triangle_count, 12);
    let mut next = wall(b, CutSide::NegX, CutGroup::Water, &[(0, 0)]);
    let rejoined = terrain.insert(b, &mut next);
    assert_eq!(indices(&rejoined, a), &original[..48]);
    assert!(indices(&rejoined, b).is_empty());
    assert!(terrain.remove(&[a, b]).cuts.is_empty());
    assert_eq!(terrain.resident_bytes(0), 0);
}

#[test]
fn glass_joins_only_matching_groups_and_opaque_terrain_occludes_one_way() {
    let mut terrain = Terrain::default();
    let a = (0, 0, 1);
    let b = (0, 0, 2);
    let mut glass = wall(a, CutSide::PosZ, CutGroup::Glass, &[(1, 2)]);
    let mut water = wall(b, CutSide::NegZ, CutGroup::Water, &[(1, 2)]);
    terrain.insert(a, &mut glass);
    assert!(terrain.insert(b, &mut water).cuts.is_empty());
    assert!(terrain.remove(&[b]).cuts.is_empty());

    let mut matching = wall(b, CutSide::NegZ, CutGroup::Glass, &[(1, 2)]);
    let joined = terrain.insert(b, &mut matching);
    assert!(indices(&joined, a).is_empty());
    assert!(indices(&joined, b).is_empty());
    assert_eq!(indices(&terrain.remove(&[a]), b).len(), 12);

    let mut solid = wall(a, CutSide::PosZ, CutGroup::None, &[(1, 2)]);
    let covered = terrain.insert(a, &mut solid);
    assert!(indices(&covered, b).is_empty());
    assert_eq!(covered.patches[0].instances.len(), 24);
    assert_eq!(indices(&terrain.remove(&[a]), b).len(), 12);
}

#[test]
fn streamed_cut_draws_shrink_disappear_and_return_after_eviction() {
    let Ok((device, queue, _)) = request_headless_device() else {
        eprintln!("No headless adapter for the translucent cut test");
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
    let mut render = |coord, mut batch: Option<MeshBatch>| {
        let removed = [coord];
        let (mut update, removed) = match &mut batch {
            Some(mesh) => (terrain.insert(coord, mesh), &[][..]),
            None => (terrain.remove(&removed), &removed[..]),
        };
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        scene
            .update_terrain(batch.as_ref(), removed, &mut update, permit)
            .unwrap();
        let image = scene
            .capture((128, 128), &camera)
            .unwrap()
            .finish()
            .unwrap();
        image
            .rgba()
            .iter()
            .skip(3)
            .step_by(4)
            .copied()
            .map(u32::from)
            .sum::<u32>()
    };
    let a = (-1, 0, 0);
    let b = (0, 0, 0);
    let left = |cells: &[_]| wall(a, CutSide::PosX, CutGroup::Water, cells);
    let right = wall(b, CutSide::NegX, CutGroup::Water, &[(0, 0), (1, 0)]);
    let full = render(b, Some(right));
    let partial = render(a, Some(left(&[(0, 0)])));
    assert!(partial > 0 && partial < full);
    assert_eq!(render(a, None), full);
    assert_eq!(render(a, Some(left(&[(0, 0), (1, 0)]))), 0);
    assert_eq!(render(b, None), full);
}

use litematica_preview_core::{PreviewOptions, load_chunks};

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

#[test]
fn adjacent_stone_blocks_make_one_prism_then_regain_the_cut_face() {
    let mut terrain = Terrain::default();
    let mut left = stone([-1, 0, 0]);
    let mut right = stone([0, 0, 0]);
    let mut info = left.info;
    let first = terrain.insert((-1, 0, 0), &mut left);
    assert_eq!(first[0].instances.len(), 6 * 24);
    assert!(left.geometry.is_empty());
    info.triangle_count += right.info.triangle_count;
    info.part_count += right.info.part_count;
    let joined = terrain.insert((0, 0, 0), &mut right);
    assert_eq!(terrain.info(info).triangle_count, 12);
    assert_eq!(joined[0].bounds, ([-1.5, -0.5, -0.5], [0.5, 0.5, 0.5]));
    let wide = joined[0]
        .instances
        .as_chunks::<24>()
        .0
        .iter()
        .filter(|q| q[12] == 2)
        .count();
    assert_eq!(wide, 4, "the four sides tile across both blocks");
    let restored = terrain.remove(&[(0, 0, 0)]);
    assert_eq!(restored[0].instances, first[0].instances);
    let removed = terrain.remove(&[(-1, 0, 0)]);
    assert!(removed[0].instances.is_empty());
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
    for instance in patches.iter().flat_map(|p| p.instances.as_chunks::<24>().0) {
        let z = f32::from_le_bytes(instance[8..12].try_into().unwrap());
        if z == 31.5 && instance[18] != 0 {
            assert_eq!(instance[18], 127);
            assert_eq!(instance[14], 1);
            exposed.push(f32::from_le_bytes(instance[4..8].try_into().unwrap()));
        }
    }
    assert_eq!(exposed, [-3.5, -1.5]);
    let restored = terrain.remove(&[(0, 0, 2)]);
    let near = restored.iter().find(|p| p.coord == first[0].coord).unwrap();
    assert_eq!(near.instances, first[0].instances);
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
    assert!(terrain.insert((1, 0, 0), &mut blend).is_empty());
    assert_eq!(blend.geometry, original);
    assert_eq!(first[0].instances.len(), 6 * 24);
}
