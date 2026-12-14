use super::*;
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
