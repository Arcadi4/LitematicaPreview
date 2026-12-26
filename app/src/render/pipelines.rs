//! Render pipelines and shared camera uniforms.
//!
//! Pipeline families selected by `scene.rs`:
//! * `grid` — depth-tested, no blending;
//! * `terrain` — instanced opaque greedy quads with back-face culling;
//! * `compact_*` / `float_*` — opaque with back-face culling, cutout without
//!   culling, transparent with back-face culling, blending and no depth
//!   writes. Every translucent face is wound outward — two-sided sprites are
//!   emitted as reversed duplicates — so culling draws each surface once and
//!   translucent layers still stack in blend order.

use crate::preferences::WorldSettings;
use crate::render::camera::{Camera, FrameCamera};
use crate::render::daylight::Daylight;
use crate::render::scene::ColumnTransition;
use crate::render::sun::{SHADOW_SIDE, ShadowView};
use rune::wgpu;
use std::sync::{Arc, OnceLock};

/// Uniform byte length of the shader `Camera` struct: `mat4x4<f32>` plus the
/// 16-aligned offset and section vector.
pub const CAMERA_UNIFORM_BYTES: u64 = 96;
/// Batch origin and extent, each followed by one horizontal chunk coordinate.
pub const PART_UNIFORM_BYTES: u64 = 32;
/// The shader `Environment` struct: fog, motion, sun projection and sun.
const ENVIRONMENT_UNIFORM_BYTES: u64 = 112;
/// Columns along each axis that [`Pipelines::write_ground`] covers before it wraps.
pub(super) const GROUND_COLUMNS: u32 = 128;
const _: () = assert!(GROUND_COLUMNS > 2 * (WorldSettings::MAX_DISTANCE + 2));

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
    map: wgpu::TextureView,
    scene_camera: wgpu::BindGroup,
}

/// What one scene writes while it encodes a frame. Scenes sharing a command buffer need their
/// own, because buffer writes land before any of the recorded passes run.
struct Views {
    /// Grid uses a zero offset; scene geometry is relative to the render origin.
    grid_camera_buffer: wgpu::Buffer,
    scene_camera_buffer: wgpu::Buffer,
    sun_camera_buffer: wgpu::Buffer,
    environment_buffer: wgpu::Buffer,
    grid_camera: wgpu::BindGroup,
    scene_camera: wgpu::BindGroup,
    sun_camera: wgpu::BindGroup,
    ground: wgpu::Texture,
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
        let ground = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cut ground"),
            size: wgpu::Extent3d {
                width: GROUND_COLUMNS,
                height: GROUND_COLUMNS * WorldSettings::COLUMN_BLOCKS,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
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
            grid_camera_buffer,
            scene_camera_buffer,
            sun_camera_buffer,
            environment_buffer,
            grid_camera,
            scene_camera,
            sun_camera,
            ground,
            shadow: OnceLock::new(),
        }
    }
}

/// Compiled pipelines and the state they share, cheap to clone.
#[derive(Clone)]
pub struct Pipelines {
    views: Arc<Views>,
    /// Compiled by the first scene with a sky.
    daylight: Arc<OnceLock<Daylight>>,
    depth_format: wgpu::TextureFormat,
    camera_layout: wgpu::BindGroupLayout,
    shadow_sampler: wgpu::Sampler,
    terrain_shadow: wgpu::RenderPipeline,
    compact_shadow: [wgpu::RenderPipeline; 2],
    float_shadow: [wgpu::RenderPipeline; 2],
    part_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    /// Terrain carries its own transform per instance, but shares the part layout.
    terrain_part: wgpu::BindGroup,
    motion_layout: wgpu::BindGroupLayout,
    pub(super) settled: wgpu::BindGroup,
    clamp_sampler: wgpu::Sampler,
    repeat_sampler: wgpu::Sampler,
    grid_pipeline: wgpu::RenderPipeline,
    terrain_pipeline: wgpu::RenderPipeline,
    terrain_interior: wgpu::RenderPipeline,
    compact_back: wgpu::RenderPipeline,
    compact_nocull: wgpu::RenderPipeline,
    compact_blend: wgpu::RenderPipeline,
    float_back: wgpu::RenderPipeline,
    float_nocull: wgpu::RenderPipeline,
    float_blend: wgpu::RenderPipeline,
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
        let mut terrain_part_bytes = [0u8; PART_UNIFORM_BYTES as usize];
        for axis in 0..3 {
            let at = 16 + axis * 4;
            terrain_part_bytes[at..at + 4].copy_from_slice(&1.0f32.to_le_bytes());
        }
        let terrain_part_buffer =
            written_uniform(device, queue, "terrain part uniform", &terrain_part_bytes);
        let terrain_part = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terrain part bind group"),
            layout: &part_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: terrain_part_buffer.as_entire_binding(),
            }],
        });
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
        let (_, settled) = column_uniform(device, queue, &motion_layout);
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
        let depth_stencil = wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        };
        let multisample = wgpu::MultisampleState {
            count: samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        };
        // Straight-alpha source-over: stored RGB is premultiplied and alpha
        // is coverage, so the view composites over any backdrop.
        let blend = wgpu::BlendState {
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
        };
        let target = wgpu::ColorTargetState {
            format: surface_format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        };
        let blend_target = wgpu::ColorTargetState {
            format: surface_format,
            blend: Some(blend),
            write_mask: wgpu::ColorWrites::ALL,
        };
        let scene_pipeline = |label: &'static str,
                              layout: &wgpu::PipelineLayout,
                              entry_point: &'static str,
                              vertex_layout: wgpu::VertexBufferLayout<'static>,
                              cull: Option<wgpu::Face>,
                              alpha_mode: u32,
                              multisample: wgpu::MultisampleState| {
            let blended = alpha_mode == 2;
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &model,
                    entry_point: Some(entry_point),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(vertex_layout)],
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
                    ..depth_stencil.clone()
                }),
                multisample,
                fragment: Some(wgpu::FragmentState {
                    module: &model,
                    entry_point: Some("fragment_scene"),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &[("alpha_mode", f64::from(alpha_mode))],
                        ..Default::default()
                    },
                    targets: &[Some(if blended {
                        blend_target.clone()
                    } else {
                        target.clone()
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let compact_back = scene_pipeline(
            "opaque compact mesh",
            &scene_layout,
            "vertex_compact",
            COMPACT_VERTEX_LAYOUT,
            Some(wgpu::Face::Back),
            0,
            multisample,
        );
        let compact_nocull = scene_pipeline(
            "cutout compact mesh",
            &scene_layout,
            "vertex_compact",
            COMPACT_VERTEX_LAYOUT,
            None,
            1,
            multisample,
        );
        let compact_blend = scene_pipeline(
            "transparent compact mesh",
            &scene_layout,
            "vertex_compact",
            COMPACT_VERTEX_LAYOUT,
            Some(wgpu::Face::Back),
            2,
            multisample,
        );
        let float_back = scene_pipeline(
            "opaque float mesh",
            &scene_layout,
            "vertex_float",
            FLOAT_VERTEX_LAYOUT,
            Some(wgpu::Face::Back),
            0,
            multisample,
        );
        let float_nocull = scene_pipeline(
            "cutout float mesh",
            &scene_layout,
            "vertex_float",
            FLOAT_VERTEX_LAYOUT,
            None,
            1,
            multisample,
        );
        let float_blend = scene_pipeline(
            "transparent float mesh",
            &scene_layout,
            "vertex_float",
            FLOAT_VERTEX_LAYOUT,
            Some(wgpu::Face::Back),
            2,
            multisample,
        );
        let terrain_pipeline = scene_pipeline(
            "opaque terrain",
            &scene_layout,
            "vertex_terrain",
            TERRAIN_INSTANCE_LAYOUT,
            Some(wgpu::Face::Back),
            0,
            multisample,
        );
        let terrain_interior = scene_pipeline(
            "opaque terrain interior",
            &scene_layout,
            "vertex_terrain",
            TERRAIN_INSTANCE_LAYOUT,
            None,
            0,
            multisample,
        );
        let shadow_pipeline = |label: &'static str,
                               entry_point: &'static str,
                               vertex_layout: wgpu::VertexBufferLayout<'static>,
                               alpha_mode: u32| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&scene_layout),
                vertex: wgpu::VertexState {
                    module: &model,
                    entry_point: Some(entry_point),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(vertex_layout)],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    // Depth is reversed, so a negative slope pushes casters away from the sun.
                    bias: wgpu::DepthBiasState {
                        constant: 0,
                        slope_scale: -1.5,
                        clamp: 0.0,
                    },
                    ..depth_stencil.clone()
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &model,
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
        };
        let terrain_shadow = shadow_pipeline(
            "terrain shadow",
            "vertex_terrain",
            TERRAIN_INSTANCE_LAYOUT,
            0,
        );
        let compact_shadow = [0, 1].map(|alpha_mode| {
            shadow_pipeline(
                "compact mesh shadow",
                "vertex_compact",
                COMPACT_VERTEX_LAYOUT,
                alpha_mode,
            )
        });
        let float_shadow = [0, 1].map(|alpha_mode| {
            shadow_pipeline(
                "float mesh shadow",
                "vertex_float",
                FLOAT_VERTEX_LAYOUT,
                alpha_mode,
            )
        });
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
            depth_stencil: Some(wgpu::DepthStencilState {
                depth_write_enabled: Some(true),
                ..depth_stencil
            }),
            multisample,
            fragment: Some(wgpu::FragmentState {
                module: &grid,
                entry_point: Some("fragment_grid"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    blend: None,
                    ..target
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        Self {
            depth_format,
            camera_layout,
            shadow_sampler,
            views: Arc::new(views),
            daylight: Arc::default(),
            terrain_shadow,
            compact_shadow,
            float_shadow,
            part_layout,
            texture_layout,
            terrain_part,
            motion_layout,
            settled,
            clamp_sampler,
            repeat_sampler,
            grid_pipeline,
            terrain_pipeline,
            terrain_interior,
            compact_back,
            compact_nocull,
            compact_blend,
            float_back,
            float_nocull,
            float_blend,
        }
    }

    /// The same pipelines with cameras, environment and shadow map of their own.
    pub(super) fn sibling(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let views = Views::new(
            device,
            queue,
            self.depth_format,
            &self.camera_layout,
            &self.shadow_sampler,
        );
        Self {
            views: Arc::new(views),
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
    pub(super) fn write_ground(&self, queue: &wgpu::Queue, texels: &[u8]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.views.ground,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            texels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(GROUND_COLUMNS * 4),
                rows_per_image: None,
            },
            self.views.ground.size(),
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
            Shadow { map, scene_camera }
        });
        &shadow.map
    }

    /// Uploads the fog, column motion and sun used by the next scene pass.
    pub(super) fn write_environment(
        &self,
        queue: &wgpu::Queue,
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

    pub(crate) fn terrain_shadow(&self) -> &wgpu::RenderPipeline {
        &self.terrain_shadow
    }

    /// The shadow pipeline for a part's vertex stride and opaque or cutout alpha mode.
    pub(crate) fn shadow_pipeline(&self, compact: bool, alpha_mode: u32) -> &wgpu::RenderPipeline {
        let pipelines = if compact {
            &self.compact_shadow
        } else {
            &self.float_shadow
        };
        &pipelines[usize::from(alpha_mode != 0)]
    }

    pub(crate) fn terrain_part(&self) -> &wgpu::BindGroup {
        &self.terrain_part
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

    pub(crate) fn terrain_pipeline(&self) -> &wgpu::RenderPipeline {
        &self.terrain_pipeline
    }

    /// [`Self::terrain_pipeline`] without back-face culling; see
    /// [`ColumnTransition::shows_interior`].
    pub(crate) fn terrain_interior(&self) -> &wgpu::RenderPipeline {
        &self.terrain_interior
    }

    /// The scene pipeline for a part's vertex stride and alpha mode.
    pub(crate) fn scene_pipeline(&self, compact: bool, alpha_mode: u32) -> &wgpu::RenderPipeline {
        match (compact, alpha_mode) {
            (true, 2) => &self.compact_blend,
            (true, 0) => &self.compact_back,
            (true, _) => &self.compact_nocull,
            (false, 2) => &self.float_blend,
            (false, 0) => &self.float_back,
            (false, _) => &self.float_nocull,
        }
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
    ground: &wgpu::Texture,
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
                resource: wgpu::BindingResource::TextureView(
                    &ground.create_view(&wgpu::TextureViewDescriptor::default()),
                ),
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
