//! Sky, clouds and an orbiting block sun around a scene. They share its depth buffer, so
//! terrain hides what passes behind it. Streamed worlds use only the sky, with its own sun.

use rune::wgpu;

use crate::render::camera::Camera;
use crate::render::math::{Mat4, Vec3};
#[cfg(not(target_arch = "wasm32"))]
use crate::render::math::{add3, sub3};
use crate::render::sun;

const VALUES: usize = 44;
/// Line pieces around the full orbit; see `PIECES` in daylight.wgsl.
const PIECES: u32 = 192;
const CUBE_VERTICES: u32 = 36;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct DaylightView {
    /// The orbit's centre in source space.
    pub centre: Vec3,
    pub orbit: f32,
    pub minute: f32,
    pub first: f32,
    pub last: f32,
    pub clock: f32,
    /// How strongly the sun responds to the pointer, from 0 to 1.
    pub glow: f32,
    /// In pixels.
    pub size: [f32; 2],
    pub scale: f32,
    /// Corner radius in points.
    pub corner: f32,
}

/// The shader `Daylight` struct.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct DaylightFrame {
    values: [f32; VALUES],
    hours: u32,
}

impl DaylightFrame {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new(camera: &Camera, view: &DaylightView) -> Self {
        let frame = camera.frame_camera(false);
        let [right, up] = camera.lens();
        let centre = add3(view.centre, frame.offset);
        let eye = sub3(camera.render_eye(), centre);
        let rows = [
            (right, view.clock),
            (up, view.scale),
            (camera.forward(), view.glow),
            (eye, view.orbit),
            (centre, sun::angle(view.minute)),
            (sun::direction(sun::NOON), view.corner),
            (
                [view.size[0], view.size[1], sun::angle(view.first)],
                sun::angle(view.last),
            ),
        ];
        Self::pack(
            &frame.view_projection,
            rows,
            ((view.last - view.first) / 60.0) as u32 + 1,
        )
    }

    /// A sky infinitely far from the camera, for [`Daylight::draw_behind`] alone. It depends
    /// on where the camera looks but not where it stands. Parallel views borrow the
    /// perspective lens, since their rays would all meet the sky at one point.
    ///
    /// Clouds always pass overhead. `floating_islands` adds a layer underfoot, in place of
    /// haze that fades toward the nadir.
    pub(crate) fn world(camera: &Camera, minute: f32, floating_islands: bool) -> Self {
        let [right, up] = camera.lens();
        let rows = [
            (right, 0.0),
            (up, 0.0),
            (camera.forward(), 0.0),
            // An orbit of zero selects the world sky in the shader, which reads the layer
            // underfoot from the unused eye.
            ([f32::from(floating_islands), 0.0, 0.0], 0.0),
            ([0.0; 3], sun::angle(minute)),
            (sun::direction(sun::NOON), 0.0),
            ([0.0; 3], 0.0),
        ];
        Self::pack(&[0.0; 16], rows, 0)
    }

    fn pack(view_projection: &Mat4, rows: [(Vec3, f32); 7], hours: u32) -> Self {
        let mut values = [0.0; VALUES];
        values[..16].copy_from_slice(view_projection);
        for (slot, (vector, scalar)) in values[16..].chunks_mut(4).zip(rows) {
            slot[..3].copy_from_slice(&vector);
            slot[3] = scalar;
        }
        Self { values, hours }
    }
}

#[derive(Clone)]
pub(super) struct Daylight {
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    binding: wgpu::BindGroup,
    sky: wgpu::RenderPipeline,
    path: wgpu::RenderPipeline,
    hour: wgpu::RenderPipeline,
    sun: wgpu::RenderPipeline,
    halo: wgpu::RenderPipeline,
    corners: wgpu::RenderPipeline,
}

impl Daylight {
    pub(super) fn new(
        device: &wgpu::Device,
        samples: u32,
        color: wgpu::TextureFormat,
        depth: wgpu::TextureFormat,
    ) -> Self {
        let shader = super::shader(device, "daylight shaders", include_str!("daylight.wgsl"));
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("daylight"),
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
        let (uniform, binding) = bind(device, &bindings);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("daylight"),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let over = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
        let add = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let keep = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::SrcAlpha,
            operation: wgpu::BlendOperation::Add,
        };
        let mask = wgpu::BlendState {
            color: keep,
            alpha: keep,
        };
        let pipeline = |vertex: &str, fragment: &str, blend, tested: bool, solid: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fragment),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth,
                    depth_write_enabled: Some(solid),
                    // Depth is reversed, as in the scene passes.
                    depth_compare: Some(if tested {
                        wgpu::CompareFunction::Greater
                    } else {
                        wgpu::CompareFunction::Always
                    }),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: color,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            sky: pipeline("vertex_screen", "fragment_sky", over, false, false),
            path: pipeline("vertex_path", "fragment_path", over, true, false),
            hour: pipeline("vertex_hour", "fragment_hour", over, true, true),
            sun: pipeline("vertex_sun", "fragment_sun", over, true, true),
            halo: pipeline("vertex_halo", "fragment_halo", add, true, false),
            corners: pipeline("vertex_screen", "fragment_corners", mask, false, false),
            layout: bindings,
            uniform,
            binding,
        }
    }

    /// The same pipelines with a uniform of their own.
    pub(super) fn sibling(&self, device: &wgpu::Device) -> Self {
        let (uniform, binding) = bind(device, &self.layout);
        Self {
            uniform,
            binding,
            ..self.clone()
        }
    }

    pub(super) fn write(&self, queue: &wgpu::Queue, frame: &DaylightFrame) {
        let mut bytes = [0u8; VALUES * 4];
        for (slot, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(frame.values) {
            *slot = value.to_le_bytes();
        }
        queue.write_buffer(&self.uniform, 0, &bytes);
    }

    /// Fills the target behind the scene.
    pub(super) fn draw_behind(&self, pass: &mut wgpu::RenderPass) {
        pass.set_bind_group(0, &self.binding, &[]);
        pass.set_pipeline(&self.sky);
        pass.draw(0..3, 0..1);
    }

    /// Adds the orbit and the sun after the scene has written its depth.
    pub(super) fn draw_around(&self, pass: &mut wgpu::RenderPass, frame: &DaylightFrame) {
        pass.set_bind_group(0, &self.binding, &[]);
        for (pipeline, vertices, instances) in [
            (&self.hour, CUBE_VERTICES, frame.hours),
            (&self.path, 6, PIECES),
            (&self.halo, 6, 1),
            (&self.sun, CUBE_VERTICES, 1),
            (&self.corners, 3, 1),
        ] {
            pass.set_pipeline(pipeline);
            pass.draw(0..vertices, 0..instances);
        }
    }
}

fn bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout) -> (wgpu::Buffer, wgpu::BindGroup) {
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("daylight uniform"),
        size: (VALUES * 4) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("daylight"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform.as_entire_binding(),
        }],
    });
    (uniform, binding)
}
