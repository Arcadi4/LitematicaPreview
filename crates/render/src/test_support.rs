#![cfg(not(target_arch = "wasm32"))]

use std::sync::LazyLock;

use litematica_preview_core::{
    BlockRule, CutGroup, CutSide, Liquid, MeshBatch, MeshPart, MeshStream, PartClass, PreviewInfo,
    PreviewOptions, SHADER_VERTEX_STRIDE, ShaderRules, Texture, VERTEX_STRIDE, decode_with_options,
    mesh_config,
};
use nucleation::formats::limits::DecodeLimits;
use nucleation::meshing::ResourcePackSource;
use rune::wgpu;

use crate::camera::Camera;
use crate::capture::CaptureJob;
use crate::capture::PreviewImage;
use crate::context::{LiveScene, TARGET_FORMAT};
use crate::terrain::{Caps, Coord, TerrainUpdate, WIDTH};

/// Maps nothing, which still selects the shader layout.
pub struct Unmapped;

impl ShaderRules for Unmapped {
    fn block(&self, _: &str, _: &[(&str, &str)]) -> BlockRule {
        BlockRule::default()
    }

    fn entity(&self, _: &str) -> i32 {
        -1
    }
}

pub(crate) static PACK: LazyLock<ResourcePackSource> = LazyLock::new(|| {
    ResourcePackSource::from_bytes(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/pack.zip"
    )))
    .unwrap()
});

/// Meshes blocks given by name and position, with `rules` in the layout of shader packs.
pub fn mesh(blocks: &[(&str, Vec<[i32; 3]>)], rules: Option<&dyn ShaderRules>) -> MeshBatch {
    let palette: Vec<_> = blocks
        .iter()
        .map(|(name, _)| format!("\"minecraft:{name}\""))
        .collect();
    let data: Vec<_> = blocks
        .iter()
        .flat_map(|(name, cells)| {
            cells
                .iter()
                .map(move |[x, y, z]| format!("{{pos:[{x},{y},{z}],state:\"minecraft:{name}\"}}"))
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
    let limits = DecodeLimits::default();
    let source = decode_with_options(schematic.as_bytes(), &limits, options, current).unwrap();
    let config = mesh_config();
    let mut stream = match rules {
        Some(rules) => MeshStream::with_rules(&source, &PACK, &config, rules, 1, &current),
        None => MeshStream::new(&source, &PACK, &config, 1, &current),
    }
    .unwrap();
    let mut batch = stream.next(&current).unwrap().unwrap();
    assert_eq!(batch.vertex_stride == 44, rules.is_some());
    if batch.textures.is_empty() {
        batch.textures.push(stream.take_atlas());
    }
    batch
}

/// A default batch in the shader layout: open to the sky, with every other attribute zero.
pub fn shaded(mut batch: MeshBatch) -> MeshBatch {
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

/// One blended face per height, side by side along Z on the column's +X boundary.
pub fn cut_cells(coord: Coord, group: CutGroup, heights: &[f32]) -> MeshBatch {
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

pub const SIDE: u32 = 256;

/// A grey column with one part per `([low, high], layer)`: a square between those block
/// edges on both axes, facing up from the top of a layer in `0..=4`.
pub fn column((x, z): (i32, i32), squares: &[([f32; 2], i32)]) -> MeshBatch {
    let origin = [x as f32 * 16.0 - 0.5, 0.5, z as f32 * 16.0 - 0.5];
    let extent = [16.0, 4.0, 16.0];
    let max = std::array::from_fn(|axis| origin[axis] + extent[axis]);
    let mut geometry = Vec::new();
    let mut parts = Vec::new();
    for &([low, high], layer) in squares {
        let vertex_offset = geometry.len();
        for [x, z] in [[low, low], [low, high], [high, high], [high, low]] {
            for (value, extent) in [x, layer as f32, z].into_iter().zip(extent) {
                let value = (value / extent * 65535.0).round() as u16;
                geometry.extend_from_slice(&value.to_le_bytes());
            }
            geometry.extend_from_slice(&[0; 10]);
            geometry.extend_from_slice(&[0, 127, 0, 0]);
            geometry.extend_from_slice(&[255; 4]);
        }
        let index_offset = geometry.len();
        for index in [0u16, 1, 2, 0, 2, 3] {
            geometry.extend_from_slice(&index.to_le_bytes());
        }
        parts.push(MeshPart {
            vertex_offset,
            index_offset,
            vertex_count: 4,
            index_count: 6,
            index_size: 2,
            alpha_mode: 0,
            texture_index: 0,
            cut_side: CutSide::None,
            cut_group: CutGroup::None,
            min: origin,
            max,
            liquid: None,
            cap: false,
            class: PartClass::Terrain,
        });
    }
    MeshBatch {
        geometry,
        vertex_stride: 24,
        vertex_count: parts.len() as u32 * 4,
        index_count: parts.len() as u32 * 6,
        parts,
        textures: vec![Texture {
            index: 0,
            width: 1,
            height: 1,
            pixels: vec![128, 128, 128, 255],
            repeat: false,
        }],
        origin,
        extent,
        source_min: origin,
        source_max: max,
        chunk_coord: Some((x, 0, z)),
        caps: Vec::new(),
        shaded_caps: None,
        info: PreviewInfo {
            min: origin,
            max,
            ..PreviewInfo::default()
        },
    }
}

pub fn load(gpu: &rune::Gpu, batch: &MeshBatch, caps: Caps) -> LiveScene {
    let mut scene = LiveScene::new(&gpu.device, &gpu.queue);
    scene.prepare(batch.info.min, batch.info.max);
    attach(&mut scene, batch, caps);
    scene
}

pub(crate) fn attach(scene: &mut LiveScene, batch: &MeshBatch, caps: Caps) {
    let bytes = batch.geometry.len() + caps.instances.len() + 4;
    let permit = scene
        .upload_window(1)
        .acquire(bytes, &|| Ok(()))
        .expect("an empty window admits the batch");
    let mut update = TerrainUpdate {
        caps,
        ..TerrainUpdate::default()
    };
    scene
        .update_terrain(Some(batch), &[], &mut update, permit)
        .expect("the batch is well formed");
}

pub fn capture(scene: &mut LiveScene, camera: &Camera) -> Vec<u8> {
    let job = scene.capture((SIDE, SIDE), camera).unwrap();
    job.finish().unwrap().into_rgba()
}

pub fn animated_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scene: &mut LiveScene,
    camera: &Camera,
    dt: f32,
) -> PreviewImage {
    scene.advance_terrain(dt, false);
    let mut encoder = device.create_command_encoder(&Default::default());
    let (view, _) = scene.encode(&mut encoder, (128, 128), camera).unwrap();
    read_frame(device, queue, encoder, view.texture())
}

/// Submits `encoder` and reads back its 128 pixel wide target.
pub fn read_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut encoder: wgpu::CommandEncoder,
    texture: &wgpu::Texture,
) -> PreviewImage {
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
