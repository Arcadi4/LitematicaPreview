use litematica_render as render;
use rune::wgpu;

use litematica_preview_core::{
    CutGroup, CutSide, MeshBatch, MeshPart, PartClass, PreviewInfo, Texture,
};
use render::camera::{Camera, FrameCamera};
use render::pipelines::Pipelines;
use render::scene::Scene;
use render::upload::{DeviceStatus, UploadWindow};
use std::sync::Arc;

const SIZE: u32 = 64;
const ROW_BYTES: u32 = SIZE * 4;

/// Reservations account for exactly what a batch stages: the geometry buffer
/// and every first-use texture upload.
fn staged_bytes(batch: &MeshBatch) -> usize {
    batch
        .textures
        .iter()
        .try_fold(batch.geometry.len(), |bytes, texture| {
            bytes.checked_add(texture.pixels.len())
        })
        .expect("the regression batch fits the staging arithmetic")
}

fn quad(compact: bool, alpha_mode: u32, alpha: u8) -> (MeshBatch, FrameCamera) {
    let (origin, extent, scale) = if compact {
        ([32.0, 41.0, 53.0], [150.0, 120.0, 0.0], 0.01)
    } else {
        ([320.0, 410.0, 530.0], [300.0, 240.0, 0.0], 0.005)
    };
    let stride = if compact { 24 } else { 28 };
    let mut geometry = Vec::new();
    for [x, y] in [
        [0u16, 0u16],
        [u16::MAX, 0],
        [u16::MAX, u16::MAX],
        [0, u16::MAX],
    ] {
        if compact {
            for value in [x, y, 0, 0] {
                geometry.extend_from_slice(&value.to_le_bytes());
            }
        } else {
            for value in [
                origin[0] + f32::from(x) / 65535.0 * extent[0],
                origin[1] + f32::from(y) / 65535.0 * extent[1],
                origin[2],
            ] {
                geometry.extend_from_slice(&value.to_le_bytes());
            }
        }
        for value in [0.5f32, 0.5] {
            geometry.extend_from_slice(&value.to_le_bytes());
        }
        geometry.extend_from_slice(&[0, 0, 127, 0]);
        geometry.extend_from_slice(&[255; 4]);
    }
    let index_offset = geometry.len();
    for index in [0u16, 1, 2, 0, 2, 3] {
        geometry.extend_from_slice(&index.to_le_bytes());
    }
    let info = PreviewInfo {
        block_count: 1,
        triangle_count: 2,
        part_count: 1,
        texture_count: 1,
        min: origin,
        max: std::array::from_fn(|axis| origin[axis] + extent[axis]),
        ..PreviewInfo::default()
    };
    let batch = MeshBatch {
        geometry,
        vertex_stride: stride,
        parts: vec![MeshPart {
            class: PartClass::Terrain,
            vertex_count: 4,
            index_count: 6,
            texture_index: 7,
            alpha_mode,
            vertex_offset: 0,
            index_offset,
            index_size: 2,
            cut_side: CutSide::None,
            cut_group: CutGroup::None,
            min: info.min,
            max: info.max,
            liquid: None,
            cap: false,
        }],
        textures: vec![Texture {
            index: 7,
            width: 1,
            height: 1,
            pixels: vec![255, 0, 0, alpha],
            repeat: false,
        }],
        origin,
        extent,
        source_min: info.min,
        source_max: info.max,
        chunk_coord: None,
        vertex_count: 4,
        index_count: 6,
        caps: Vec::new(),
        shaded_caps: None,
        info,
    };
    // Both Core layouts describe the same screen-space quad after centering.
    // A real nonzero mesh origin catches accidentally transforming wide
    // absolute positions a second time; a planar extent catches vec3 padding.
    let camera = FrameCamera {
        view_projection: [
            scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, 0.01, 0.0, -0.75, -0.6, 0.25, 1.0,
        ],
        offset: origin.map(|value| -value),
        section: [0.0; 4],
    };
    (batch, camera)
}

fn material_strips(compact: bool) -> (MeshBatch, FrameCamera) {
    let (mut batch, camera) = quad(compact, 0, 255);
    batch.geometry.clear();
    batch.parts.clear();
    batch.textures.clear();
    for (strip_index, alpha_mode) in [0, 1, 2, 0].into_iter().enumerate() {
        let alpha = if alpha_mode == 1 { 0 } else { 128 };
        let (mut strip, _) = quad(compact, alpha_mode, alpha);
        let mut part = strip.parts.remove(0);
        for (vertex, right) in [false, true, true, false].into_iter().enumerate() {
            let fraction = (strip_index + usize::from(right)) as f32 / 4.0;
            let at = vertex * strip.vertex_stride as usize;
            if compact {
                let x = (fraction * 65535.0).round() as u16;
                strip.geometry[at..at + 2].copy_from_slice(&x.to_le_bytes());
            } else {
                let x = strip.origin[0] + fraction * strip.extent[0];
                strip.geometry[at..at + 4].copy_from_slice(&x.to_le_bytes());
            }
        }
        part.min[0] = strip.origin[0] + strip_index as f32 / 4.0 * strip.extent[0];
        part.max[0] = part.min[0] + strip.extent[0] / 4.0;
        part.vertex_offset += batch.geometry.len();
        part.index_offset += batch.geometry.len();
        part.texture_index += strip_index as u32;
        let mut texture = strip.textures.remove(0);
        texture.index = part.texture_index;
        if strip_index == 3 {
            texture.pixels = vec![0, 255, 0, alpha];
        }
        batch.geometry.extend_from_slice(&strip.geometry);
        batch.parts.push(part);
        batch.textures.push(texture);
    }
    batch.vertex_count = 16;
    batch.index_count = 24;
    batch.info.triangle_count = 8;
    batch.info.part_count = 4;
    batch.info.texture_count = 4;
    (batch, camera)
}

/// Swaps the last two indices of every triangle, so the surface winds away from
/// the camera.
fn reverse_winding(batch: &mut MeshBatch) {
    let part = batch.parts[0];
    for triangle in 0..part.index_count as usize / 3 {
        let at = part.index_offset + triangle * 6;
        let (second, third) = (at + 2, at + 4);
        let swapped = [
            batch.geometry[third],
            batch.geometry[third + 1],
            batch.geometry[second],
            batch.geometry[second + 1],
        ];
        batch.geometry[second..third + 2].copy_from_slice(&swapped);
    }
}

/// The blended quad drawn from the shared atlas, which the host cannot tell
/// apart from a greedy texture.
fn atlas_blend(compact: bool) -> (MeshBatch, FrameCamera) {
    let (mut batch, camera) = quad(compact, 2, 128);
    batch.parts[0].texture_index = 0;
    batch.textures[0].index = 0;
    (batch, camera)
}

/// The atlas quad followed by the same surface wound the other way, the way
/// the mesher emits a two-sided sprite.
fn two_sided_blend(compact: bool) -> (MeshBatch, FrameCamera) {
    let (mut batch, camera) = atlas_blend(compact);
    let (mut copy, _) = atlas_blend(compact);
    reverse_winding(&mut copy);
    let mut part = copy.parts[0];
    part.vertex_offset = batch.geometry.len();
    batch
        .geometry
        .extend_from_slice(&copy.geometry[..copy.parts[0].index_offset]);
    part.index_offset = batch.geometry.len();
    batch
        .geometry
        .extend_from_slice(&copy.geometry[copy.parts[0].index_offset..]);
    batch.parts.push(part);
    batch.info.part_count = 2;
    (batch, camera)
}

fn render_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipelines: &Pipelines,
    scene: &Scene,
    camera: FrameCamera,
    bounds: ([f32; 3], [f32; 3]),
) -> Vec<u8> {
    pipelines.write_cameras(queue, camera, camera);
    let descriptor = wgpu::TextureDescriptor {
        label: Some("scene regression target"),
        size: wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    let target = device.create_texture(&descriptor);
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene regression depth"),
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        ..descriptor
    });
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene regression readback"),
        size: u64::from(ROW_BYTES * SIZE),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene regression draw"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let mut view = Camera::new();
        view.set_model_bounds(bounds.0, bounds.1);
        scene.draw(pipelines, &mut pass, &view).unwrap();
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ROW_BYTES),
                rows_per_image: Some(SIZE),
            },
        },
        target.size(),
    );
    let submission = queue.submit([encoder.finish()]);
    let (sender, receiver) = std::sync::mpsc::channel();
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        sender.send(result).unwrap();
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(30)),
        })
        .unwrap();
    receiver.recv().unwrap().unwrap();
    let pixels = readback.get_mapped_range(..).unwrap().to_vec();
    readback.unmap();
    pixels
}

#[test]
#[ignore = "Requires a Windows Direct3D 12 hardware adapter"]
fn dx12_uploaded_meshes_render_with_wgsl_part_layout() {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        force_fallback_adapter: false,
        ..Default::default()
    }))
    .expect("A hardware Direct3D 12 adapter is required");
    println!("Adapter: {:?}", adapter.get_info());
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("scene rendering regression"),
        required_limits: wgpu::Limits {
            max_non_sampler_bindings: 32,
            ..wgpu::Limits::downlevel_webgl2_defaults()
        },
        ..Default::default()
    }))
    .unwrap();
    check_uploaded_meshes(device, queue);
}

#[test]
fn uploaded_meshes_render_on_the_window_backend() {
    let Some(gpu) = rune::Gpu::test_headless() else {
        return;
    };
    check_uploaded_meshes(gpu.device.clone(), gpu.queue.clone());
}

fn check_uploaded_meshes(device: wgpu::Device, queue: wgpu::Queue) {
    let errors = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let pipelines = Pipelines::new(
        &device,
        &queue,
        1,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Depth32Float,
    );
    let status = DeviceStatus::new(device.clone());
    let uploads = Arc::new(UploadWindow::with_device(&status, 1));
    for (compact, alpha_mode, alpha) in [
        (true, 0, 255),
        (false, 0, 255),
        (true, 1, 0),
        (true, 2, 128),
    ] {
        let (batch, camera) = quad(compact, alpha_mode, alpha);
        let bounds = (batch.info.min, batch.info.max);
        let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
        let mut scene = Scene::new(device.clone(), queue.clone());
        scene.attach_batch(&pipelines, &batch, permit).unwrap();
        drop(batch);
        // Upload-only progress must complete without relying on a rendered frame.
        uploads.drain(&|| Ok(())).unwrap();
        let image = render_pixels(&device, &queue, &pipelines, &scene, camera, bounds);
        for (x, y) in [(16, 16), (32, 32), (47, 47)] {
            let at = (y * ROW_BYTES + x * 4) as usize;
            let pixel = &image[at..at + 4];
            match alpha_mode {
                1 => assert_eq!(pixel, &[0; 4], "Cutout should discard: {pixel:?}"),
                2 => assert!(
                    (150..=200).contains(&pixel[0]) && pixel[1..3] == [0, 0] && pixel[3] == 128,
                    "Blended part should preserve texture alpha: {pixel:?}"
                ),
                _ => assert!(
                    pixel[0] > 200 && pixel[1..] == [0, 0, 255],
                    "Uploaded quad should cover ({x}, {y}), compact={compact}: {pixel:?}"
                ),
            }
        }
        for (x, y) in [(4, 32), (32, 4), (59, 32), (32, 59)] {
            let at = (y * ROW_BYTES + x * 4) as usize;
            assert_eq!(
                &image[at..at + 4],
                &[0; 4],
                "Quad should not cover ({x}, {y}), compact={compact}"
            );
        }
        println!("Rendered Core layout: compact={compact}, alpha_mode={alpha_mode}");
    }
    for compact in [true, false] {
        let (mut batch, camera) = material_strips(compact);
        let bounds = (batch.info.min, batch.info.max);
        let mut scene = Scene::new(device.clone(), queue.clone());
        // More compact batches than the test's D3D12 heap has slots, all sharing four textures.
        let rows = if compact { 40 } else { 1 };
        batch.extent[1] /= rows as f32;
        for _ in 0..rows {
            let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
            scene.attach_batch(&pipelines, &batch, permit).unwrap();
            batch.textures.clear();
            batch.origin[1] += batch.extent[1];
        }
        drop(batch);
        uploads.drain(&|| Ok(())).unwrap();
        let image = render_pixels(&device, &queue, &pipelines, &scene, camera, bounds);
        for y in [14, 32, 49] {
            let at = (y * ROW_BYTES + 14 * 4) as usize;
            assert_eq!(image[at + 3], 255, "Missing strip at row {y}");
        }
        let pixel = |x: u32| {
            let at = (32 * ROW_BYTES + x * 4) as usize;
            &image[at..at + 4]
        };
        let opaque = pixel(14);
        assert!(
            opaque[0] > 200 && opaque[1..] == [0, 0, 255],
            "Opaque must ignore texture alpha: {opaque:?}, compact={compact}",
        );
        assert_eq!(pixel(26), &[0; 4], "Cutout must discard, compact={compact}");
        let blended = pixel(38);
        assert!(
            (150..=200).contains(&blended[0]) && blended[1..3] == [0, 0] && blended[3] == 128,
            "Blended must retain its alpha mode: {blended:?}, compact={compact}",
        );
        let reused_opaque = pixel(50);
        assert!(
            reused_opaque[0] == 0 && reused_opaque[1] > 200 && reused_opaque[2..] == [0, 255],
            "Shared alpha uniforms must preserve each texture: {reused_opaque:?}, compact={compact}",
        );
    }
    // A translucent surface blends once. The duplicate the mesher emits for
    // two-sided sprites must not add a layer at the same depth, and the copy
    // winding away from the camera must not draw at all.
    let center = (32 * ROW_BYTES + 32 * 4) as usize;
    for compact in [true, false] {
        let (mut reversed, camera) = atlas_blend(compact);
        reverse_winding(&mut reversed);
        let (batch, camera_two_sided) = two_sided_blend(compact);
        for (label, batch, camera) in [
            ("back-facing", reversed, camera),
            ("two-sided", batch, camera_two_sided),
        ] {
            let bounds = (batch.info.min, batch.info.max);
            let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
            let mut scene = Scene::new(device.clone(), queue.clone());
            scene.attach_batch(&pipelines, &batch, permit).unwrap();
            drop(batch);
            uploads.drain(&|| Ok(())).unwrap();
            let image = render_pixels(&device, &queue, &pipelines, &scene, camera, bounds);
            let pixel = &image[center..center + 4];
            if label == "back-facing" {
                assert_eq!(
                    pixel, &[0; 4],
                    "A {label} blended surface must not draw: {pixel:?}, compact={compact}",
                );
                continue;
            }
            assert!(
                (150..=200).contains(&pixel[0]) && pixel[1..3] == [0, 0] && pixel[3] == 128,
                "A {label} blended surface must blend once: {pixel:?}, compact={compact}",
            );
            println!("Rendered {label} blend: compact={compact}");
        }
    }
    // At 4096 blocks these surfaces are less than one fixed-point depth
    // step apart. The nearer quad must replace the farther one and survive
    // another draw behind it.
    let mut scene = Scene::new(device.clone(), queue.clone());
    for (slot, z) in [(0, -4097.0), (1, -4096.0), (2, -4097.0)] {
        let (mut batch, _) = quad(true, 0, 255);
        batch.origin = [-3072.0, -3072.0, z];
        batch.extent = [6144.0, 6144.0, 0.0];
        batch.info.min = batch.origin;
        batch.info.max = [3072.0, 3072.0, z];
        batch.parts[0].texture_index = slot;
        batch.textures[0].index = slot;
        if slot == 1 {
            batch.textures[0].pixels = vec![0, 255, 0, 255];
        }
        let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
        scene.attach_batch(&pipelines, &batch, permit).unwrap();
    }
    uploads.drain(&|| Ok(())).unwrap();
    let camera = FrameCamera {
        view_projection: render::math::perspective(std::f32::consts::FRAC_PI_2, 1.0, 0.05),
        offset: [0.0; 3],
        section: [0.0; 4],
    };
    let bounds = ([-3072.0, -3072.0, -4097.0], [3072.0, 3072.0, -4096.0]);
    let image = render_pixels(&device, &queue, &pipelines, &scene, camera, bounds);
    assert!(image[center + 1] > 200 && image[center] == 0);

    // A one-block delta is lost if added to this absolute origin first.
    let (mut batch, mut camera) = quad(true, 0, 255);
    batch.origin[0] = 16_777_216.0;
    batch.extent[0] = 1.0;
    batch.chunk_coord = Some((1_048_576, 0, 3));
    batch.info.min[0] = batch.origin[0];
    batch.info.max[0] = batch.origin[0] + 2.0;
    camera.offset[0] = -batch.origin[0];
    camera.view_projection[0] = 1.5;
    let mut scene = Scene::new(device.clone(), queue.clone());
    let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
    scene.attach_batch(&pipelines, &batch, permit).unwrap();
    uploads.drain(&|| Ok(())).unwrap();
    let bounds = (batch.info.min, batch.info.max);
    let image = render_pixels(&device, &queue, &pipelines, &scene, camera, bounds);
    assert!(image[center] > 200, "compact local vertex collapsed");
    let error = pollster::block_on(errors.pop());
    assert!(error.is_none(), "Scene rendering validation: {error:?}");
}

/// A vertical quad covering source layers -1 through 2, mapped so world y
/// projects to `screen_y = 32 - 16 * y`. Its layer is read from fragments, so
/// a section of [1, 1] must keep exactly y in [0.5, 1.5].
fn section_quad() -> (MeshBatch, FrameCamera) {
    let origin = [-1.0, -0.5, 0.0];
    let extent = [2.0, 3.0, 0.0];
    let mut geometry = Vec::new();
    for [x, y] in [
        [0u16, 0u16],
        [u16::MAX, 0],
        [u16::MAX, u16::MAX],
        [0, u16::MAX],
    ] {
        for value in [x, y, 0, 0] {
            geometry.extend_from_slice(&value.to_le_bytes());
        }
        for value in [0.5f32, 0.5] {
            geometry.extend_from_slice(&value.to_le_bytes());
        }
        geometry.extend_from_slice(&[0, 0, 127, 0]);
        geometry.extend_from_slice(&[255; 4]);
    }
    let index_offset = geometry.len();
    for index in [0u16, 1, 2, 0, 2, 3] {
        geometry.extend_from_slice(&index.to_le_bytes());
    }
    let info = PreviewInfo {
        block_count: 1,
        triangle_count: 2,
        part_count: 1,
        texture_count: 1,
        min: origin,
        max: [origin[0] + extent[0], origin[1] + extent[1], 0.0],
        ..PreviewInfo::default()
    };
    let batch = MeshBatch {
        geometry,
        vertex_stride: 24,
        parts: vec![MeshPart {
            class: PartClass::Terrain,
            vertex_offset: 0,
            index_offset,
            vertex_count: 4,
            index_count: 6,
            index_size: 2,
            alpha_mode: 0,
            texture_index: 0,
            cut_side: CutSide::None,
            cut_group: CutGroup::None,
            min: info.min,
            max: info.max,
            liquid: None,
            cap: false,
        }],
        textures: vec![Texture {
            index: 0,
            width: 1,
            height: 1,
            pixels: vec![255; 4],
            repeat: false,
        }],
        origin,
        extent,
        source_min: info.min,
        source_max: info.max,
        chunk_coord: None,
        vertex_count: 4,
        index_count: 6,
        caps: Vec::new(),
        shaded_caps: None,
        info,
    };
    let camera = FrameCamera {
        view_projection: [
            0.5, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.5, 1.0,
        ],
        offset: [0.0; 3],
        section: [1.0, 1.0, 1.0, 0.0],
    };
    (batch, camera)
}

#[test]
fn section_clip_uses_block_cells_not_shifted_integers() {
    let Some(gpu) = rune::Gpu::test_headless() else {
        return;
    };
    let pipelines = Pipelines::new(
        &gpu.device,
        &gpu.queue,
        1,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Depth32Float,
    );
    let status = DeviceStatus::new(gpu.device.clone());
    let uploads = Arc::new(UploadWindow::with_device(&status, 1));
    let (batch, camera) = section_quad();
    let bounds = (batch.info.min, batch.info.max);
    let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
    let mut scene = Scene::new(gpu.device.clone(), gpu.queue.clone());
    scene.attach_batch(&pipelines, &batch, permit).unwrap();
    drop(batch);
    uploads.drain(&|| Ok(())).unwrap();
    let image = render_pixels(&gpu.device, &gpu.queue, &pipelines, &scene, camera, bounds);
    let pixel = |x: u32, y: u32| {
        let at = (y * ROW_BYTES + x * 4) as usize;
        &image[at..at + 4]
    };
    // World y = 1.25 (row 12) is inside the selected cell [0.5, 1.5].
    assert!(pixel(32, 12)[3] > 0, "the middle of layer 1 must stay");
    // World y = 0.75 (row 20) is still layer 1: floor(y) would drop it.
    assert!(pixel(32, 20)[3] > 0, "the lower half of layer 1 must stay");
    // World y = 1.75 (row 4) is layer 2: floor(y) would keep it.
    assert_eq!(
        pixel(32, 4),
        &[0; 4],
        "the bottom face of the block above must be discarded"
    );
}

#[test]
fn faces_meeting_at_a_block_edge_differ_in_brightness() {
    let Some(gpu) = rune::Gpu::test_headless() else {
        return;
    };
    let pipelines = Pipelines::new(
        &gpu.device,
        &gpu.queue,
        1,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Depth32Float,
    );
    let status = DeviceStatus::new(gpu.device.clone());
    let uploads = Arc::new(UploadWindow::with_device(&status, 1));
    let brightness = |normal: [i8; 3]| {
        let (mut batch, camera) = quad(true, 0, 255);
        for vertex in 0..4 {
            let at = vertex * batch.vertex_stride as usize + 16;
            batch.geometry[at..at + 3].copy_from_slice(&normal.map(|axis| axis as u8));
        }
        let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
        let mut scene = Scene::new(gpu.device.clone(), gpu.queue.clone());
        scene.attach_batch(&pipelines, &batch, permit).unwrap();
        uploads.drain(&|| Ok(())).unwrap();
        let bounds = (batch.info.min, batch.info.max);
        let image = render_pixels(&gpu.device, &gpu.queue, &pipelines, &scene, camera, bounds);
        image.iter().step_by(4).copied().max().unwrap()
    };
    let axes = [[127, 0, 0], [0, 127, 0], [0, 0, 127]];
    let sides = axes.map(|axis| [brightness(axis), brightness(axis.map(|value: i8| -value))]);
    for (first, second) in [(0, 1), (1, 2), (0, 2)] {
        for a in sides[first] {
            for b in sides[second] {
                assert!(a.abs_diff(b) >= 15, "adjacent faces blend: {sides:?}");
            }
        }
    }
}

/// Two horizontal quads at the same cut: the top face of layer 2, and the
/// bottom face of layer 3 quantized just below the boundary. Both use the
/// no-cull cutout pipeline, so only the section classifier can reject the
/// upper block's bottom face.
fn boundary_quads() -> (MeshBatch, FrameCamera) {
    let origin = [-1.0, 2.4999, -0.5];
    let extent = [2.0, 0.0001, 1.0];
    let mut geometry = Vec::new();
    for (normal_y, y, corners) in [
        (
            127u8,
            2.5f32,
            [[-1.0, -0.5], [-0.2, -0.5], [-0.2, 0.5], [-1.0, 0.5]],
        ),
        (
            129,
            2.4999,
            [[0.2, -0.5], [1.0, -0.5], [1.0, 0.5], [0.2, 0.5]],
        ),
    ] {
        for [x, z] in corners {
            let norm = |value: f32, origin: f32, extent: f32| {
                ((value - origin) / extent * 65535.0).round() as u16
            };
            for value in [
                norm(x, origin[0], extent[0]),
                norm(y, origin[1], extent[1]),
                norm(z, origin[2], extent[2]),
                0,
            ] {
                geometry.extend_from_slice(&value.to_le_bytes());
            }
            for value in [0.5f32, 0.5] {
                geometry.extend_from_slice(&value.to_le_bytes());
            }
            geometry.extend_from_slice(&[0, normal_y, 0, 0]);
            geometry.extend_from_slice(&[255; 4]);
        }
    }
    let index_offset = geometry.len();
    for base in [0u16, 4] {
        for index in [0u16, 1, 2, 0, 2, 3] {
            geometry.extend_from_slice(&(base + index).to_le_bytes());
        }
    }
    let info = PreviewInfo {
        block_count: 2,
        triangle_count: 4,
        part_count: 1,
        texture_count: 1,
        min: origin,
        max: [1.0, 2.5, 0.5],
        ..PreviewInfo::default()
    };
    let batch = MeshBatch {
        geometry,
        vertex_stride: 24,
        parts: vec![MeshPart {
            class: PartClass::Terrain,
            vertex_offset: 0,
            index_offset,
            vertex_count: 8,
            index_count: 12,
            index_size: 2,
            alpha_mode: 1,
            texture_index: 0,
            cut_side: CutSide::None,
            cut_group: CutGroup::None,
            min: info.min,
            max: info.max,
            liquid: None,
            cap: false,
        }],
        textures: vec![Texture {
            index: 0,
            width: 1,
            height: 1,
            pixels: vec![255; 4],
            repeat: false,
        }],
        origin,
        extent,
        source_min: info.min,
        source_max: info.max,
        chunk_coord: None,
        vertex_count: 8,
        index_count: 12,
        caps: Vec::new(),
        shaded_caps: None,
        info,
    };
    let camera = FrameCamera {
        view_projection: [
            0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.001, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
        offset: [0.0; 3],
        section: [2.0, 2.0, 1.0, 0.0],
    };
    (batch, camera)
}

#[test]
fn quantized_upper_bottom_face_is_not_kept_at_the_cut() {
    let Some(gpu) = rune::Gpu::test_headless() else {
        return;
    };
    let pipelines = Pipelines::new(
        &gpu.device,
        &gpu.queue,
        1,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Depth32Float,
    );
    let status = DeviceStatus::new(gpu.device.clone());
    let uploads = Arc::new(UploadWindow::with_device(&status, 1));
    let (batch, camera) = boundary_quads();
    let bounds = (batch.info.min, batch.info.max);
    let permit = uploads.acquire(staged_bytes(&batch), &|| Ok(())).unwrap();
    let mut scene = Scene::new(gpu.device.clone(), gpu.queue.clone());
    scene.attach_batch(&pipelines, &batch, permit).unwrap();
    drop(batch);
    uploads.drain(&|| Ok(())).unwrap();
    let image = render_pixels(&gpu.device, &gpu.queue, &pipelines, &scene, camera, bounds);
    let pixel = |x: u32, y: u32| {
        let at = (y * ROW_BYTES + x * 4) as usize;
        &image[at..at + 4]
    };
    assert!(
        pixel(22, 32)[3] > 0,
        "the top face of the highest visible layer must stay"
    );
    assert_eq!(
        pixel(42, 32),
        &[0; 4],
        "the bottom face of the block above the cut must be discarded"
    );
}
