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
    for instance in patches
        .iter()
        .filter(|p| p.role == Role::Merged)
        .flat_map(|p| p.instances.as_chunks::<24>().0)
    {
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
fn entering_column_keeps_the_cut_faces_it_cancels_as_a_seam() {
    let mut terrain = Terrain::default();
    let mut near = stone([15, 0, 0]);
    let mut far = stone([16, 0, 0]);
    let mut detached = stone([40, 0, 0]);
    assert!(
        terrain
            .insert((0, 0, 0), &mut near)
            .iter()
            .all(|p| p.role != Role::Seam)
    );
    let patches = terrain.insert((1, 0, 0), &mut far);
    let seam = patches.iter().find(|p| p.role == Role::Seam).unwrap();
    assert_eq!(seam.coord, (1, 0, 0));
    let [face] = seam.instances.as_chunks::<24>().0 else {
        panic!("one cancelled face");
    };
    assert_eq!(f32::from_le_bytes(face[0..4].try_into().unwrap()), 15.5);
    assert_eq!(face[16], 127, "the near column's +X wall");
    assert!(
        terrain
            .insert((2, 0, 0), &mut detached)
            .iter()
            .all(|p| p.role != Role::Seam)
    );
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

/// Sum of rendered alpha after advancing column motion by `dt`.
fn animated_coverage(
    device: &rune::wgpu::Device,
    queue: &rune::wgpu::Queue,
    scene: &mut crate::render::context::LiveScene,
    camera: &crate::render::camera::Camera,
    dt: f32,
) -> u32 {
    use crate::render::capture::CaptureJob;
    use crate::render::context::TARGET_FORMAT;
    use rune::wgpu;

    scene.advance_terrain(dt, false);
    let mut encoder = device.create_command_encoder(&Default::default());
    let (view, _) = scene.encode(&mut encoder, (128, 128), camera).unwrap();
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
    image
        .rgba()
        .iter()
        .skip(3)
        .step_by(4)
        .map(|&a| u32::from(a))
        .sum()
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
