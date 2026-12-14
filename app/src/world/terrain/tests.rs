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

#[test]
fn column_dissolve_reverses_without_fading_the_rest_of_a_merged_patch() {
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
    let min = [-1.5, -0.5, -1.5];
    let max = [0.5, 0.5, -0.5];
    camera.set_model_bounds(min, max);
    camera.resize(128.0, 128.0);
    scene.prepare(min, max);
    let mut change = |scene: &mut LiveScene, x, load| {
        let coord = (x, 0, -1);
        let permit = window.acquire(4096, &|| Ok(())).unwrap();
        if load {
            let mut batch = stone([x, 0, -1]);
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
    let frame = |scene: &mut LiveScene, dt: f32, reduced| {
        let moving = scene.advance_terrain(dt, reduced);
        let mut encoder = device.create_command_encoder(&Default::default());
        let (view, changed) = scene.encode(&mut encoder, (128, 128), &camera).unwrap();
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
        let submission = queue.submit(Some(encoder.finish()));
        let image = CaptureJob::new(
            device.clone(),
            pixels,
            submission,
            128,
            128,
            512,
            TARGET_FORMAT,
        )
        .finish()
        .unwrap();
        let coverage = image
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count();
        (coverage, moving, changed)
    };
    change(&mut scene, -1, true);
    let (single, moving, _) = frame(&mut scene, 0.0, true);
    assert!(!moving && single > 0);
    change(&mut scene, 0, true);
    let (half, moving, _) = frame(&mut scene, 0.13, false);
    assert!(moving && half > single);
    let export = scene
        .capture((128, 128), &camera)
        .unwrap()
        .finish()
        .unwrap();
    let (both, moving, _) = frame(&mut scene, 0.3, false);
    assert!(!moving && both > half);
    assert_eq!(
        export
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count(),
        both
    );
    assert_eq!(frame(&mut scene, 0.01, false), (both, false, false));
    change(&mut scene, 0, false);
    let (leaving, moving, _) = frame(&mut scene, 0.09, false);
    assert!(moving && leaving > single && leaving < both);
    change(&mut scene, 0, true);
    // Re-merging changes MSAA coverage along the shared edge.
    let reversed = frame(&mut scene, 0.0, false).0;
    assert!(reversed.abs_diff(leaving) < leaving / 100);
    assert_eq!(frame(&mut scene, 0.0, true), (both, false, true));
    change(&mut scene, 0, false);
    assert_eq!(frame(&mut scene, 0.3, false), (single, false, true));
    change(&mut scene, -1, false);
    let (last, moving, _) = frame(&mut scene, 0.09, false);
    assert!(moving && last > 0 && last < single);
    assert_eq!(frame(&mut scene, 0.3, false), (0, false, true));
}
