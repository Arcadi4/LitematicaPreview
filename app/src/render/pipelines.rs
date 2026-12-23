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

use crate::render::camera::{Camera, FrameCamera};
use crate::render::lighting::{FrameLighting, LIGHT_UNIFORM_BYTES};
use crate::render::scene::ColumnTransition;
use rune::wgpu;

/// Uniform byte length of the shader `Camera` struct: `mat4x4<f32>` plus the
/// 16-aligned offset and section vector.
pub const CAMERA_UNIFORM_BYTES: u64 = 96;
/// Batch origin and extent, each followed by one horizontal chunk coordinate.
pub const PART_UNIFORM_BYTES: u64 = 32;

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

pub struct Pipelines {
    part_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    /// Grid uses a zero offset; scene geometry is relative to the render origin.
    grid_camera_buffer: wgpu::Buffer,
    scene_camera_buffer: wgpu::Buffer,
    light_buffer: wgpu::Buffer,
    grid_camera: wgpu::BindGroup,
    scene_camera: wgpu::BindGroup,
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
        let model = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene shaders"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(include_str!(
                "model.wgsl"
            ))),
        });
        let grid = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("grid shaders"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(include_str!("grid.wgsl"))),
        });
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
        let light_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene lighting uniform"),
            size: LIGHT_UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&light_buffer, 0, &FrameLighting::default().encode());
        let grid_camera = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("grid camera bind group"),
            layout: &camera_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: grid_camera_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: light_buffer.as_entire_binding(),
                },
            ],
        });
        let scene_camera = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene camera bind group"),
            layout: &camera_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: scene_camera_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: light_buffer.as_entire_binding(),
                },
            ],
        });
        let terrain_part_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terrain part uniform"),
            size: PART_UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut terrain_part_bytes = [0u8; PART_UNIFORM_BYTES as usize];
        for axis in 0..3 {
            let at = 16 + axis * 4;
            terrain_part_bytes[at..at + 4].copy_from_slice(&1.0f32.to_le_bytes());
        }
        queue.write_buffer(&terrain_part_buffer, 0, &terrain_part_bytes);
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
        let (_, settled) = column_uniform(device, &motion_layout);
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
            part_layout,
            texture_layout,
            grid_camera_buffer,
            scene_camera_buffer,
            light_buffer,
            grid_camera,
            scene_camera,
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

    pub(super) fn column_motion(&self, device: &wgpu::Device) -> (wgpu::Buffer, wgpu::BindGroup) {
        column_uniform(device, &self.motion_layout)
    }

    /// Uploads both camera uniforms, including the grid's zero offset.
    pub fn write_cameras(&self, queue: &wgpu::Queue, grid: FrameCamera, scene: FrameCamera) {
        queue.write_buffer(&self.grid_camera_buffer, 0, &grid.encode());
        queue.write_buffer(&self.scene_camera_buffer, 0, &scene.encode());
    }

    /// Uploads the lighting used by the next scene pass.
    pub fn write_lighting(&self, queue: &wgpu::Queue, lighting: FrameLighting) {
        self.write_environment(queue, lighting, None, ColumnTransition::default());
    }

    pub(super) fn write_environment(
        &self,
        queue: &wgpu::Queue,
        lighting: FrameLighting,
        fog: Option<&Camera>,
        transition: ColumnTransition,
    ) {
        let mut bytes = lighting.encode();
        if let Some(camera) = fog {
            // Perspective rays diverge from the eye; parallel rays share one direction.
            let (mode, [x, _, z]) = if camera.is_orthographic() {
                (2.0_f32, camera.forward())
            } else {
                (1.0_f32, camera.render_eye())
            };
            bytes[20..24].copy_from_slice(&mode.to_le_bytes());
            bytes[24..28].copy_from_slice(&x.to_le_bytes());
            bytes[28..32].copy_from_slice(&z.to_le_bytes());
        }
        let [style, travel] = transition.uniform();
        bytes[32..36].copy_from_slice(&style.to_le_bytes());
        bytes[36..40].copy_from_slice(&travel.to_le_bytes());
        queue.write_buffer(&self.light_buffer, 0, &bytes);
    }

    pub(crate) fn grid_camera(&self) -> &wgpu::BindGroup {
        &self.grid_camera
    }

    pub(crate) fn scene_camera(&self) -> &wgpu::BindGroup {
        &self.scene_camera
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

fn column_uniform(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("column motion"),
        size: super::scene::transition::UNIFORM_BYTES as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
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
