//! Render pipelines and shared camera uniforms.
//!
//! Pipeline families selected by `scene.rs`:
//! * `grid` — depth-tested, no blending;
//! * `terrain` (desktop) — instanced opaque greedy quads with back-face culling;
//! * one [`MeshPipelines`] per [`MeshLayout`] — opaque with back-face culling,
//!   cutout without culling, transparent with back-face culling, blending and
//!   no depth writes. Every translucent face is wound outward — two-sided
//!   sprites are emitted as reversed duplicates — so culling draws each surface
//!   once and translucent layers still stack in blend order.

use crate::preferences::WorldSettings;
use crate::render::Shared;
use crate::render::camera::{Camera, FrameCamera};
use crate::render::daylight::Daylight;
use crate::render::scene::ColumnTransition;
use crate::render::sun::{SHADOW_SIDE, ShadowView};
use crate::render::upload::{OwnedBuffer, OwnedView};
use litematica_preview_core::{SHADER_VERTEX_STRIDE, VERTEX_STRIDE};
use rune::wgpu;
use std::sync::OnceLock;

/// Uniform byte length of the shader `Camera` struct: `mat4x4<f32>` plus the
/// 16-aligned offset and section vector.
pub const CAMERA_UNIFORM_BYTES: u64 = 96;
/// Batch origin and extent, each followed by one horizontal chunk coordinate.
pub const PART_UNIFORM_BYTES: u64 = 32;
/// The shader `Environment` struct: fog and dimension, motion, sun projection and sun.
const ENVIRONMENT_UNIFORM_BYTES: u64 = 112;
/// Both ends of the streaming diameter, including the two-column margin on each side.
pub(super) const GROUND_COLUMNS: u32 = 2 * (WorldSettings::MAX_DISTANCE + 2) + 1;
/// One texel per block row, arranged as a square to fit downlevel texture limits.
pub(super) const GROUND_TILE: u32 = 4;
const _: () = assert!(GROUND_TILE * GROUND_TILE == WorldSettings::COLUMN_BLOCKS);
// Web binds the same layout but never uploads or samples streamed ground.
pub(super) const GROUND_SIDE: u32 = if cfg!(target_arch = "wasm32") {
    1
} else {
    GROUND_COLUMNS * GROUND_TILE
};

/// 24-byte compact vertex: UNORM16x4 position, float2 uv, SNORM8x4 normal,
/// UNORM8x4 color — the attribute offsets from core's `MeshPart` packing.
const COMPACT_VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: 24,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm16x4,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 8,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Snorm8x4,
            offset: 16,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm8x4,
            offset: 20,
            shader_location: 3,
        },
    ],
};

/// 28-byte wide vertex: float3 position, float2 uv, SNORM8x4 normal, UNORM8x4
/// color — the absolute-position layout used above the quantization extent.
const FLOAT_VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: 28,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 12,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Snorm8x4,
            offset: 20,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm8x4,
            offset: 24,
            shader_location: 3,
        },
    ],
};

/// The [`SHADER_VERTEX_STRIDE`] vertex as far as the built-in lighting reads it: the compact
/// attributes, then UNORM8x4 block light, sky light and ambient occlusion.
const SHADED_VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: SHADER_VERTEX_STRIDE as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm16x4,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 8,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Snorm8x4,
            offset: 16,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm8x4,
            offset: 20,
            shader_location: 3,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm8x4,
            offset: 24,
            shader_location: 4,
        },
    ],
};

/// The vertex layout of a Core batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MeshLayout {
    /// Positions normalized within the batch.
    Compact,
    /// Absolute positions.
    Float,
    /// [`Self::Compact`] followed by the attributes shader packs read.
    Shaded,
}

impl MeshLayout {
    pub(crate) fn of_stride(stride: u32) -> Option<Self> {
        const FLOAT_STRIDE: usize = FLOAT_VERTEX_LAYOUT.array_stride as usize;
        match stride as usize {
            VERTEX_STRIDE => Some(Self::Compact),
            FLOAT_STRIDE => Some(Self::Float),
            SHADER_VERTEX_STRIDE => Some(Self::Shaded),
            _ => None,
        }
    }

    fn vertex(
        self,
    ) -> (
        &'static str,
        &'static str,
        wgpu::VertexBufferLayout<'static>,
    ) {
        match self {
            Self::Compact => ("compact", "vertex_compact", COMPACT_VERTEX_LAYOUT),
            Self::Float => ("float", "vertex_float", FLOAT_VERTEX_LAYOUT),
            Self::Shaded => ("shaded", "vertex_shaded", SHADED_VERTEX_LAYOUT),
        }
    }
}

/// Grid vertex: a bare float3 position.
const GRID_VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: 12,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x3,
        offset: 0,
        shader_location: 0,
    }],
};

/// 24-byte terrain instance: chunk XZ, local XZ and layer, width/height,
/// normal and tint. See `Patch::pack`.
#[cfg(not(target_arch = "wasm32"))]
const TERRAIN_INSTANCE_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: 24,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Sint32x2,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Uint8x2,
            offset: 8,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Sint16,
            offset: 10,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Uint16x2,
            offset: 12,
            shader_location: 3,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Snorm8x4,
            offset: 16,
            shader_location: 4,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Unorm8x4,
            offset: 20,
            shader_location: 5,
        },
    ],
};

/// The shadow map and the scene bindings that sample it.
struct Shadow {
    map: OwnedView,
    scene_camera: wgpu::BindGroup,
}

/// What one scene writes while it encodes a frame. Scenes sharing a command buffer need their
/// own, because buffer writes land before any of the recorded passes run.
struct Views {
    /// Grid uses a zero offset; scene geometry is relative to the render origin.
    grid_camera_buffer: OwnedBuffer,
    scene_camera_buffer: OwnedBuffer,
    sun_camera_buffer: OwnedBuffer,
    environment_buffer: OwnedBuffer,
    grid_camera: wgpu::BindGroup,
    scene_camera: wgpu::BindGroup,
    sun_camera: wgpu::BindGroup,
    ground: OwnedView,
    _unshadowed: OwnedView,
    /// Created by the first sunlit scene.
    shadow: OnceLock<Shadow>,
}

impl Views {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        depth_format: wgpu::TextureFormat,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
    ) -> Self {
        let create_camera = |label: &str| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: CAMERA_UNIFORM_BYTES,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let grid_camera_buffer = create_camera("grid camera uniform");
        let scene_camera_buffer = create_camera("scene camera uniform");
        let sun_camera_buffer = create_camera("sun camera uniform");
        let environment_buffer = written_uniform(
            device,
            queue,
            "scene environment uniform",
            &[0; ENVIRONMENT_UNIFORM_BYTES as usize],
        );
        // The layout needs a map even when nothing samples it.
        let unshadowed = shadow_map(device, depth_format, 1);
        let ground = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("cut ground"),
                size: wgpu::Extent3d {
                    width: GROUND_SIDE,
                    height: GROUND_SIDE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R32Uint,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let bind_camera = |label, camera| {
            camera_bindings(
                device,
                label,
                layout,
                camera,
                &environment_buffer,
                (&unshadowed, sampler),
                &ground,
            )
        };
        let grid_camera = bind_camera("grid camera bind group", &grid_camera_buffer);
        let scene_camera = bind_camera("scene camera bind group", &scene_camera_buffer);
        let sun_camera = bind_camera("sun camera bind group", &sun_camera_buffer);
        Self {
            grid_camera_buffer: OwnedBuffer(grid_camera_buffer),
            scene_camera_buffer: OwnedBuffer(scene_camera_buffer),
            sun_camera_buffer: OwnedBuffer(sun_camera_buffer),
            environment_buffer: OwnedBuffer(environment_buffer),
            grid_camera,
            scene_camera,
            sun_camera,
            ground: OwnedView(ground),
            _unshadowed: OwnedView(unshadowed),
            shadow: OnceLock::new(),
        }
    }
}

/// The pipelines that draw one [`MeshLayout`].
struct MeshPipelines {
    /// By alpha mode.
    scene: [wgpu::RenderPipeline; 3],
    /// Opaque and cutout casters, compiled on their first shadow draw.
    shadow: [OnceLock<wgpu::RenderPipeline>; 2],
}

/// Compiles the pipelines that share `model.wgsl` and the scene layout.
#[derive(Clone)]
struct SceneCompiler {
    model: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    samples: u32,
    surface_format: wgpu::TextureFormat,
    depth_format: wgpu::TextureFormat,
}

impl SceneCompiler {
    fn mesh(&self, device: &wgpu::Device, layout: MeshLayout) -> MeshPipelines {
        let (name, entry_point, vertices) = layout.vertex();
        let back = Some(wgpu::Face::Back);
        MeshPipelines {
            scene: [
                ("opaque", back, 0),
                ("cutout", None, 1),
                ("transparent", back, 2),
            ]
            .map(|(kind, cull, alpha_mode)| {
                let label = format!("{kind} {name} mesh");
                self.scene(
                    device,
                    &label,
                    entry_point,
                    vertices.clone(),
                    cull,
                    alpha_mode,
                )
            }),
            shadow: Default::default(),
        }
    }

    fn scene(
        &self,
        device: &wgpu::Device,
        label: &str,
        entry_point: &str,
        vertices: wgpu::VertexBufferLayout<'static>,
        cull: Option<wgpu::Face>,
        alpha_mode: u32,
    ) -> wgpu::RenderPipeline {
        let blended = alpha_mode == 2;
        let blend = if blended {
            // Straight-alpha source-over: stored RGB is premultiplied and alpha
            // is coverage, so the view composites over any backdrop.
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::SrcAlpha,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
            }
        } else {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        };
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.model,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(vertices)],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: cull,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                depth_write_enabled: Some(!blended),
                ..depth_stencil(self.depth_format)
            }),
            multisample: multisample(self.samples),
            fragment: Some(wgpu::FragmentState {
                module: &self.model,
                entry_point: Some("fragment_scene"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("alpha_mode", f64::from(alpha_mode))],
                    ..Default::default()
                },
                targets: &[Some(wgpu::ColorTargetState {
                    format: self.surface_format,
                    blend: Some(blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    fn shadow(
        &self,
        device: &wgpu::Device,
        label: &str,
        entry_point: &str,
        vertices: wgpu::VertexBufferLayout<'static>,
        alpha_mode: u32,
    ) -> wgpu::RenderPipeline {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.model,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(vertices)],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                // Depth is reversed, so a negative slope pushes casters away from the sun.
                bias: wgpu::DepthBiasState {
                    constant: 0,
                    slope_scale: -1.5,
                    clamp: 0.0,
                },
                ..depth_stencil(self.depth_format)
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &self.model,
                entry_point: Some("fragment_shadow"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("alpha_mode", f64::from(alpha_mode))],
                    ..Default::default()
                },
                targets: &[],
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

fn depth_stencil(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::Greater),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

fn multisample(samples: u32) -> wgpu::MultisampleState {
    wgpu::MultisampleState {
        count: samples,
        mask: !0,
        alpha_to_coverage_enabled: false,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(super) struct TerrainPipelines {
    pub(super) opaque: wgpu::RenderPipeline,
    pub(super) interior: wgpu::RenderPipeline,
    pub(super) shadow: wgpu::RenderPipeline,
    pub(super) part: wgpu::BindGroup,
}

#[cfg(not(target_arch = "wasm32"))]
impl TerrainPipelines {
    fn new(
        compiler: &SceneCompiler,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        part_layout: &wgpu::BindGroupLayout,
    ) -> Self {
        // Terrain carries its own transform per instance, but shares the part layout.
        let mut bytes = [0u8; PART_UNIFORM_BYTES as usize];
        for axis in 0..3 {
            let at = 16 + axis * 4;
            bytes[at..at + 4].copy_from_slice(&1.0f32.to_le_bytes());
        }
        let buffer = written_uniform(device, queue, "terrain part uniform", &bytes);
        let part = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terrain part bind group"),
            layout: part_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        let scene = |label, cull| {
            compiler.scene(
                device,
                label,
                "vertex_terrain",
                TERRAIN_INSTANCE_LAYOUT,
                cull,
                0,
            )
        };
        Self {
            opaque: scene("opaque terrain", Some(wgpu::Face::Back)),
            interior: scene("opaque terrain interior", None),
            shadow: compiler.shadow(
                device,
                "terrain shadow",
                "vertex_terrain",
                TERRAIN_INSTANCE_LAYOUT,
                0,
            ),
            part,
        }
    }
}

/// Compiled pipelines and the state they share, cheap to clone.
#[derive(Clone)]
pub struct Pipelines {
    views: Shared<Views>,
    /// Compiled by the first scene with a sky.
    daylight: Shared<OnceLock<Daylight>>,
    depth_format: wgpu::TextureFormat,
    camera_layout: wgpu::BindGroupLayout,
    shadow_sampler: wgpu::Sampler,
    part_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    #[cfg(not(target_arch = "wasm32"))]
    motion_layout: wgpu::BindGroupLayout,
    pub(super) settled: wgpu::BindGroup,
    #[cfg(target_arch = "wasm32")]
    _settled_buffer: std::rc::Rc<OwnedBuffer>,
    clamp_sampler: wgpu::Sampler,
    repeat_sampler: wgpu::Sampler,
    grid_pipeline: wgpu::RenderPipeline,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) terrain: TerrainPipelines,
    compiler: SceneCompiler,
    compact: Shared<MeshPipelines>,
    float: Shared<MeshPipelines>,
    /// Compiled by [`Self::prepare`]; most sessions never use a shader pack.
    shaded: Shared<OnceLock<MeshPipelines>>,
}

impl Pipelines {
    /// `samples` is the MSAA count the renderer negotiated (1 or 4);
    /// `surface_format` must be an sRGB format and `depth_format` the depth
    /// format the targets use.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        samples: u32,
        surface_format: wgpu::TextureFormat,
        depth_format: wgpu::TextureFormat,
    ) -> Self {
        let model = super::shader(device, "scene shaders", include_str!("model.wgsl"));
        let grid = super::shader(device, "grid shaders", include_str!("grid.wgsl"));
        let camera_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("camera layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let part_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("batch transform layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    // Even at offset zero, D3D12 binds a dynamic uniform without a view heap slot.
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(PART_UNIFORM_BYTES),
                },
                count: None,
            }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("block texture layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        // sRGB textures decode to linear in the shader.
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::GreaterEqual),
            ..Default::default()
        });
        let views = Views::new(device, queue, depth_format, &camera_layout, &shadow_sampler);
        // NEAREST filtering, no mips; atlas and material samplers differ only
        // in address mode.
        let sampler = |label, mode| wgpu::SamplerDescriptor {
            label: Some(label),
            address_mode_u: mode,
            address_mode_v: mode,
            address_mode_w: mode,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        };
        let clamp_sampler = device.create_sampler(&sampler(
            "block atlas sampler",
            wgpu::AddressMode::ClampToEdge,
        ));
        let repeat_sampler = device.create_sampler(&sampler(
            "block material sampler",
            wgpu::AddressMode::Repeat,
        ));

        let motion_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("column motion"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let (_settled_buffer, settled) = column_uniform(device, queue, &motion_layout);
        let scene_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene layout"),
            bind_group_layouts: &[
                Some(&camera_layout),
                Some(&part_layout),
                Some(&texture_layout),
                Some(&motion_layout),
            ],
            immediate_size: 0,
        });
        let grid_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("grid layout"),
            bind_group_layouts: &[Some(&camera_layout)],
            immediate_size: 0,
        });
        let compiler = SceneCompiler {
            model,
            layout: scene_layout,
            samples,
            surface_format,
            depth_format,
        };
        let compact = Shared::new(compiler.mesh(device, MeshLayout::Compact));
        let float = Shared::new(compiler.mesh(device, MeshLayout::Float));
        let grid_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("grid pipeline"),
            layout: Some(&grid_layout),
            vertex: wgpu::VertexState {
                module: &grid,
                entry_point: Some("vertex_grid"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(GRID_VERTEX_LAYOUT)],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(depth_stencil(depth_format)),
            multisample: multisample(samples),
            fragment: Some(wgpu::FragmentState {
                module: &grid,
                entry_point: Some("fragment_grid"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        Self {
            depth_format,
            camera_layout,
            shadow_sampler,
            views: Shared::new(views),
            daylight: Shared::default(),
            #[cfg(not(target_arch = "wasm32"))]
            terrain: TerrainPipelines::new(&compiler, device, queue, &part_layout),
            part_layout,
            texture_layout,
            #[cfg(not(target_arch = "wasm32"))]
            motion_layout,
            settled,
            #[cfg(target_arch = "wasm32")]
            _settled_buffer: std::rc::Rc::new(OwnedBuffer(_settled_buffer)),
            clamp_sampler,
            repeat_sampler,
            grid_pipeline,
            compiler,
            compact,
            float,
            shaded: Shared::default(),
        }
    }

    /// The same pipelines with cameras, environment and shadow map of their own.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn sibling(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let views = Views::new(
            device,
            queue,
            self.depth_format,
            &self.camera_layout,
            &self.shadow_sampler,
        );
        Self {
            views: Shared::new(views),
            ..self.clone()
        }
    }

    pub(super) fn daylight(
        &self,
        device: &wgpu::Device,
        samples: u32,
        color: wgpu::TextureFormat,
    ) -> Daylight {
        self.daylight
            .get_or_init(|| Daylight::new(device, samples, color, self.depth_format))
            .sibling(device)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn column_motion(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        column_uniform(device, queue, &self.motion_layout)
    }

    /// Uploads both camera uniforms, including the grid's zero offset.
    pub fn write_cameras(&self, queue: &wgpu::Queue, grid: FrameCamera, scene: FrameCamera) {
        queue.write_buffer(&self.views.grid_camera_buffer, 0, &grid.encode());
        queue.write_buffer(&self.views.scene_camera_buffer, 0, &scene.encode());
    }

    /// Uploads the blocks that a cut goes through, laid out by `Scene::ground`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn write_ground(&self, queue: &wgpu::Queue, texels: &[u8]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: self.views.ground.texture(),
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            texels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(GROUND_SIDE * 4),
                rows_per_image: None,
            },
            self.views.ground.texture().size(),
        );
    }

    /// Uploads the sun's camera and returns the shadow map to render into.
    pub(super) fn begin_shadow(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &FrameCamera,
    ) -> &wgpu::TextureView {
        queue.write_buffer(&self.views.sun_camera_buffer, 0, &frame.encode());
        let shadow = self.views.shadow.get_or_init(|| {
            let side = SHADOW_SIDE.min(device.limits().max_texture_dimension_2d);
            let map = shadow_map(device, self.depth_format, side);
            let scene_camera = camera_bindings(
                device,
                "sunlit scene camera bind group",
                &self.camera_layout,
                &self.views.scene_camera_buffer,
                &self.views.environment_buffer,
                (&map, &self.shadow_sampler),
                &self.views.ground,
            );
            Shadow {
                map: OwnedView(map),
                scene_camera,
            }
        });
        &shadow.map
    }

    /// Uploads the environment used by the next built-in scene pass.
    pub(super) fn write_environment(
        &self,
        queue: &wgpu::Queue,
        dimension: i32,
        fog: Option<&Camera>,
        transition: ColumnTransition,
        sun: Option<(&ShadowView, &FrameCamera)>,
    ) {
        let mut bytes = [0u8; ENVIRONMENT_UNIFORM_BYTES as usize];
        if let Some(camera) = fog {
            // Perspective rays diverge from the eye; parallel rays share one direction.
            let (mode, [x, _, z]) = if camera.is_orthographic() {
                (2.0_f32, camera.forward())
            } else {
                (1.0_f32, camera.render_eye())
            };
            bytes[0..4].copy_from_slice(&mode.to_le_bytes());
            bytes[4..8].copy_from_slice(&x.to_le_bytes());
            bytes[8..12].copy_from_slice(&z.to_le_bytes());
        }
        bytes[12..16].copy_from_slice(&dimension.to_le_bytes());
        let [style, travel] = transition.uniform();
        bytes[16..20].copy_from_slice(&style.to_le_bytes());
        bytes[20..24].copy_from_slice(&travel.to_le_bytes());
        if let Some((view, frame)) = sun {
            let values = frame.view_projection.into_iter().chain(view.toward);
            for (slot, value) in bytes[32..]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(values.chain([view.texel()]))
            {
                slot.copy_from_slice(&value.to_le_bytes());
            }
        }
        queue.write_buffer(&self.views.environment_buffer, 0, &bytes);
    }

    pub(crate) fn grid_camera(&self) -> &wgpu::BindGroup {
        &self.views.grid_camera
    }

    pub(crate) fn scene_camera(&self) -> &wgpu::BindGroup {
        self.views
            .shadow
            .get()
            .map_or(&self.views.scene_camera, |shadow| &shadow.scene_camera)
    }

    pub(crate) fn sun_camera(&self) -> &wgpu::BindGroup {
        &self.views.sun_camera
    }

    /// Compiles what drawing batches of `layout` needs. Call before the first such draw.
    pub(crate) fn prepare(&self, device: &wgpu::Device, layout: MeshLayout) {
        if layout == MeshLayout::Shaded {
            self.shaded
                .get_or_init(|| self.compiler.mesh(device, layout));
        }
    }

    fn mesh(&self, layout: MeshLayout) -> &MeshPipelines {
        match layout {
            MeshLayout::Compact => &self.compact,
            MeshLayout::Float => &self.float,
            MeshLayout::Shaded => self
                .shaded
                .get()
                .expect("uploading a shaded batch prepares its pipelines"),
        }
    }

    /// The shadow pipeline for a batch's layout and a part's opaque or cutout alpha mode.
    pub(crate) fn shadow_pipeline(
        &self,
        device: &wgpu::Device,
        layout: MeshLayout,
        alpha_mode: u32,
    ) -> &wgpu::RenderPipeline {
        let mode = usize::from(alpha_mode != 0);
        self.mesh(layout).shadow[mode].get_or_init(|| {
            let (name, entry_point, vertices) = layout.vertex();
            let label = format!("{name} mesh shadow");
            self.compiler
                .shadow(device, &label, entry_point, vertices, mode as u32)
        })
    }

    pub(crate) fn bind_part(
        &self,
        device: &wgpu::Device,
        uniform: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh batch transform"),
            layout: &self.part_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        })
    }

    pub(crate) fn bind_texture(
        &self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
        repeat: bool,
    ) -> wgpu::BindGroup {
        let sampler = if repeat {
            &self.repeat_sampler
        } else {
            &self.clamp_sampler
        };
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("block texture"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        })
    }

    pub(crate) fn grid_pipeline(&self) -> &wgpu::RenderPipeline {
        &self.grid_pipeline
    }

    /// The scene pipeline for a batch's layout and a part's alpha mode.
    pub(crate) fn scene_pipeline(
        &self,
        layout: MeshLayout,
        alpha_mode: u32,
    ) -> &wgpu::RenderPipeline {
        &self.mesh(layout).scene[alpha_mode as usize]
    }
}

fn shadow_map(device: &wgpu::Device, format: wgpu::TextureFormat, side: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow map"),
            size: wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn camera_bindings(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    camera: &wgpu::Buffer,
    environment: &wgpu::Buffer,
    (shadow, sampler): (&wgpu::TextureView, &wgpu::Sampler),
    ground: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: camera.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: environment.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(shadow),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(ground),
            },
        ],
    })
}

/// A uniform holding `bytes`. Rune's Vulkan backend leaves old memory in new buffers, unlike
/// WebGPU, so one that may be read before its first update has to start here.
fn written_uniform(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    bytes: &[u8],
) -> wgpu::Buffer {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: bytes.len() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buffer, 0, bytes);
    buffer
}

fn column_uniform(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = written_uniform(
        device,
        queue,
        "column motion",
        &[0; super::scene::transition::UNIFORM_BYTES],
    );
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("column motion"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    });
    (buffer, group)
}
