mod emblem;
#[cfg(not(target_arch = "wasm32"))]
mod sky;
#[cfg(not(target_arch = "wasm32"))]
mod transitions;

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use parking_lot::Mutex;
use rune::compose::{Compositor, DeviceKey, Frame};
use rune::wgpu;

use crate::app::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::app::GpuResources;
#[cfg(not(target_arch = "wasm32"))]
use crate::desktop::preferences_ui::SKY;
use crate::ui::viewer_ui::WELCOME_EMBLEM;
use crate::ui::viewport::{SCENE_EFFECT, VIEWPORT};
use litematica_render::upload::OwnedBuffer;

pub(crate) fn shader_limits(adapter: &wgpu::Limits, limits: &mut wgpu::Limits) {
    // OptiFine gives packs 24 texture units, and some store large voxel volumes.
    limits.max_sampled_textures_per_shader_stage = adapter.max_sampled_textures_per_shader_stage;
    limits.max_samplers_per_shader_stage = adapter.max_samplers_per_shader_stage;
    limits.max_storage_textures_per_shader_stage = adapter.max_storage_textures_per_shader_stage;
    limits.max_storage_buffers_per_shader_stage = adapter.max_storage_buffers_per_shader_stage;
    limits.max_color_attachment_bytes_per_sample = adapter.max_color_attachment_bytes_per_sample;
    #[cfg(target_arch = "wasm32")]
    {
        limits.max_compute_workgroup_storage_size = adapter.max_compute_workgroup_storage_size;
        limits.max_compute_invocations_per_workgroup =
            adapter.max_compute_invocations_per_workgroup;
    }
    // Rune caps both buffer limits on WebGPU for mobile adapters.
    #[cfg(not(target_arch = "wasm32"))]
    {
        limits.max_storage_buffer_binding_size = adapter.max_storage_buffer_binding_size;
    }
}

#[derive(Default)]
pub(crate) struct ViewerCompositor {
    device: Option<DeviceKey>,
    blit: Option<Blit>,
    #[cfg(target_arch = "wasm32")]
    gpu: Option<crate::app::GpuSlot>,
    emblem: Option<emblem::Emblem>,
    #[cfg(not(target_arch = "wasm32"))]
    sky: Option<sky::Sky>,
    #[cfg(not(target_arch = "wasm32"))]
    previews: Option<transitions::PreviewStage>,
    #[cfg(not(target_arch = "wasm32"))]
    gpu: Option<Arc<Mutex<GpuResources>>>,
    #[cfg(not(target_arch = "wasm32"))]
    terrain_moving: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pack_settling: bool,
}

impl Compositor<App> for ViewerCompositor {
    fn features(&self) -> wgpu::Features {
        // Shader packs use these when the adapter has them and fall back otherwise.
        wgpu::Features::FLOAT32_FILTERABLE
            | wgpu::Features::RG11B10UFLOAT_RENDERABLE
            | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
    }

    fn render(&mut self, frame: &mut Frame<'_, App>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.begin_frame(frame);
        let device_key = frame.device_key();
        if self.device != Some(device_key) {
            self.device = Some(device_key);
            self.blit = None;
            self.emblem = None;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.sky = None;
                self.previews = None;
            }
            #[cfg(target_arch = "wasm32")]
            {
                self.gpu = Some(frame.rt.state.gpu.clone());
            }
            frame.rt.state.set_gpu(frame.device, frame.queue);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.draw_preferences(frame) {
            return;
        }
        let Some((rect, _)) = frame.rt.presented(VIEWPORT) else {
            if let Some((rect, _)) = frame.rt.presented(WELCOME_EMBLEM) {
                let emblem = self
                    .emblem
                    .get_or_insert_with(|| emblem::Emblem::new(frame));
                let texture = emblem.draw(frame, rect);
                let blit = self.blit.get_or_insert_with(|| Blit::new(frame.device));
                blit.bind(frame.device, 0, texture);
                blit.draw_scene(frame);
                return;
            }
            self.blit = None;
            frame.draw_ui();
            return;
        };
        self.emblem = None;
        let [_, _, width, height] = rect;
        let scale = frame.rt.env().scale;
        if width < 1.0 || height < 1.0 {
            frame.draw_ui();
            return;
        }
        let size = (
            (width * scale).round() as u32,
            (height * scale).round() as u32,
        );
        #[cfg(not(target_arch = "wasm32"))]
        let rendered = self.render_preview(frame, width, height, size);
        #[cfg(target_arch = "wasm32")]
        let rendered = frame
            .rt
            .state
            .render_preview(frame.encoder, width, height, size);
        let Some((texture, changed)) = rendered else {
            self.blit = None;
            frame.draw_ui();
            return;
        };
        let blit = self.blit.get_or_insert_with(|| Blit::new(frame.device));
        blit.bind(frame.device, 0, &texture);
        if !changed {
            frame.effects_unchanged();
        }
        blit.draw_scene(frame);
        #[cfg(target_arch = "wasm32")]
        frame.rt.state.preview_drawn();
    }

    fn partial_frames(&self) -> bool {
        true
    }

    fn release_gpu(&mut self) {
        if let Some(gpu) = &self.gpu {
            #[cfg(not(target_arch = "wasm32"))]
            {
                *gpu.lock() = GpuResources::default();
            }
            #[cfg(target_arch = "wasm32")]
            gpu.take();
        }
        *self = Self::default();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn animating(&self) -> bool {
        self.terrain_moving
            || self.pack_settling
            || self
                .previews
                .as_ref()
                .is_some_and(|previews| previews.moving)
            || self.sky.as_ref().is_some_and(|sky| sky.moving)
    }

    fn draws_own(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.sky.is_some() || self.previews.is_some() {
            return true;
        }
        self.blit.is_some()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ViewerCompositor {
    fn begin_frame(&mut self, frame: &Frame<'_, App>) {
        self.terrain_moving = false;
        self.pack_settling = false;
        if self
            .gpu
            .as_ref()
            .is_none_or(|slot| !Arc::ptr_eq(slot, &frame.rt.state.gpu))
        {
            self.gpu = Some(frame.rt.state.gpu.clone());
        }
    }

    fn draw_preferences(&mut self, frame: &mut Frame<'_, App>) -> bool {
        if let Some((rect, _)) = frame.rt.presented(SKY) {
            self.blit = None;
            self.previews = None;
            self.sky
                .get_or_insert_with(|| sky::Sky::new(frame.device, frame.queue))
                .draw(frame, rect);
            return true;
        }
        self.sky = None;
        let section = frame.rt.state.preferences_section;
        if !section.panes().is_empty()
            && let Some((rect, _)) = frame.rt.presented("preferences-scroll")
        {
            self.blit = None;
            self.previews
                .get_or_insert_with(|| transitions::PreviewStage::new(frame.device, section))
                .draw(frame, rect);
            return true;
        }
        self.previews = None;
        false
    }

    fn render_preview(
        &mut self,
        frame: &mut Frame<'_, App>,
        width: f32,
        height: f32,
        size: (u32, u32),
    ) -> Option<(wgpu::TextureView, bool)> {
        let reduced_motion = frame.rt.reduced_motion();
        let s = &mut frame.rt.state;
        let scene = s.gpu.lock().scene()?;
        let resized = s.scene_size.replace(size) != Some(size);
        let capture = s.capture.take();
        let fog = s.world_fog();
        let sun = s.world_sun();
        let background = s.preferences.world.background;
        let transition = s.preferences.world.transition;
        let highlight_cut = s.preferences.world.highlight_cut;
        let pack = s.shader_pack.clone();
        let pack_paused = s.shader_ui.paused;
        let pack_world = s.shader_world();
        let pack_minute = sun.unwrap_or(s.preferences.shader_time as f32);
        let tab = s.active_tab_mut()?;
        if resized {
            tab.camera.resize(width, height);
        }
        let mut scene = scene.lock();
        scene.set_world_fog(fog);
        scene.set_world_sun(sun);
        scene.set_world_sky(sun, background);
        scene.set_column_transition(transition);
        scene.set_highlight_cut(highlight_cut);
        scene.set_shader_pack(pack, pack_world, pack_minute);
        scene.set_shader_paused(pack_paused);
        let captured = capture.map(|capture| (capture, scene.capture(size, &tab.camera)));
        // Time spent idle or decoding a column must not skip its entrance.
        self.terrain_moving = scene.advance_terrain((frame.dt as f32).min(0.05), reduced_motion);
        let rendered = scene.encode(frame.encoder, size, &tab.camera);
        let (texture, changed) = match rendered {
            Ok(encoded) => encoded,
            Err(error) => {
                drop(scene);
                s.gpu.lock().set_scene(None);
                s.fail_preview(error.to_string());
                s.request_frame();
                return None;
            }
        };
        self.pack_settling = scene.pack_settling();
        let pack_error = scene.pack_error().map(str::to_owned);
        drop(scene);
        if let Some(error) = pack_error {
            s.fail_shader_pack(error);
            s.request_frame();
        }
        if let Some((capture, result)) = captured {
            match result {
                Ok(job) => s.finish_capture(capture, job),
                Err(error) => {
                    s.notice = Some(error.to_string());
                    s.request_frame();
                }
            }
        }
        Some((texture, changed))
    }
}

/// The viewer's effect slot in window pixels. Keep the packed fade and corner words intact.
type SceneUniform = [[[u8; 4]; 4]; 4];

fn scene_uniform(
    rect: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
    [x, y]: [f32; 2],
    [lo, hi]: [f32; 2],
) -> SceneUniform {
    [
        rect.map(f32::to_ne_bytes),
        clip.map(f32::to_ne_bytes),
        fade.map(u32::to_ne_bytes),
        [x, y, lo, hi].map(f32::to_ne_bytes),
    ]
}

/// Samples scene textures into their effect slots; each slot index binds its own texture.
struct Blit {
    slot: SlotPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    scene: OwnedBuffer,
    inputs: SceneUniform,
    bindings: Vec<Option<(wgpu::TextureView, wgpu::BindGroup)>>,
}

impl Blit {
    fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("schematic target texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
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
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let slot = SlotPipeline::new(
            device,
            "schematic viewport blit",
            &[rune::render::CLIP_WGSL, "\n", include_str!("viewport.wgsl")].concat(),
            &layout,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // Preference previews leave this zero-initialized and use their per-slot crop.
        let scene = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("viewer effect slot"),
            size: size_of::<SceneUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            slot,
            layout,
            sampler,
            scene: OwnedBuffer(scene),
            inputs: Default::default(),
            bindings: Vec::new(),
        }
    }

    fn bind(&mut self, device: &wgpu::Device, index: usize, view: &wgpu::TextureView) {
        if index >= self.bindings.len() {
            self.bindings.resize_with(index + 1, || None);
        }
        if self.bindings[index]
            .as_ref()
            .is_some_and(|(old, _)| old == view)
        {
            return;
        }
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.scene.as_entire_binding(),
                },
            ],
        });
        self.bindings[index] = Some((view.clone(), bind));
    }

    fn draw_scene(&mut self, frame: &mut Frame<'_, App>) {
        frame.prepare_ui();
        // Resolve the pass origin before drawing so the upload uses Rune's staging memory.
        if let Some(slot) = frame.effect_slot(SCENE_EFFECT)
            && let Some((target, _)) = frame.ui.effect_target(slot.index)
        {
            let (origin, _) = frame.ui.target_frame(target);
            let inputs = scene_uniform(
                slot.rect,
                slot.instance.clip,
                slot.instance.fade,
                origin,
                frame.fade_stops(),
            );
            if inputs != self.inputs {
                frame.write_buffer(&self.scene, 0, inputs.as_flattened().as_flattened());
                self.inputs = inputs;
            }
        }
        let (_, binding) = self.bindings[0].as_ref().expect("bound scene texture");
        self.slot.draw_prepared(frame, |mark, _| {
            (mark == SCENE_EFFECT).then_some((binding, 0))
        });
    }
}

fn clipped_viewport(
    [left, top, width, height]: [f32; 4],
    [right, bottom]: [f32; 2],
    scene: bool,
) -> Option<([f32; 4], u32)> {
    let x = left.max(0.0);
    let y = top.max(0.0);
    let visible = (top + height).min(bottom) - y;
    if visible <= 0.0 {
        return None;
    }
    // The viewer samples in window pixels. Scrolling previews carry their crop in the instance index.
    let (width, crop) = if scene {
        ((left + width).min(right) - x, 0)
    } else {
        let crop = crop_margins(y - top, top + height - y - visible, height);
        (width.min(right - x), crop)
    };
    (width > 0.0).then_some(([x, y, width, visible], crop))
}

/// The hidden share of a slot above and below its visible part, as unorm16s in the low and high
/// half: the instance index `viewport.wgsl` reads.
fn crop_margins(above: f32, below: f32, height: f32) -> u32 {
    let margin = |pixels: f32| (pixels / height * 65535.0).round() as u32;
    margin(above) | (margin(below) << 16)
}

struct SlotPipeline {
    label: &'static str,
    shader: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl SlotPipeline {
    fn new(
        device: &wgpu::Device,
        label: &'static str,
        wgsl: &str,
        bindings: &wgpu::BindGroupLayout,
    ) -> Self {
        Self {
            label,
            shader: litematica_render::shader(device, label, wgsl),
            layout: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(bindings)],
                immediate_size: 0,
            }),
            pipelines: HashMap::new(),
        }
    }

    /// Draws the UI, filling each effect slot whose mark `layer` maps to a bind group and
    /// instance index.
    #[cfg(not(target_arch = "wasm32"))]
    fn draw<'b>(
        &mut self,
        frame: &mut Frame<'_, App>,
        layer: impl Fn(u32, u32) -> Option<(&'b wgpu::BindGroup, u32)>,
    ) {
        frame.prepare_ui();
        self.draw_prepared(frame, layer);
    }

    fn draw_prepared<'b>(
        &mut self,
        frame: &mut Frame<'_, App>,
        layer: impl Fn(u32, u32) -> Option<(&'b wgpu::BindGroup, u32)>,
    ) {
        let clear = frame.rt.clear_color();
        frame
            .ui
            .draw_with(frame.encoder, frame.target, clear, &mut |pass, site| {
                let [x, y, width, height] = site.instance.rect;
                let rect = [x - site.origin[0], y - site.origin[1], width, height];
                let size = [site.size[0] as f32, site.size[1] as f32];
                let Some(([x, y, width, height], crop)) =
                    clipped_viewport(rect, size, site.mark == SCENE_EFFECT)
                else {
                    return;
                };
                if let Some((binding, index)) = layer(site.mark, crop) {
                    pass.set_viewport(x, y, width, height, 0.0, 1.0);
                    pass.set_pipeline(self.pipeline(frame.device, site.format));
                    pass.set_bind_group(0, binding, &[]);
                    pass.draw(0..3, index..index + 1);
                }
            });
    }

    fn pipeline(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> &wgpu::RenderPipeline {
        self.pipelines.entry(format).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(self.label),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use litematica_render::context::LiveScene;

    #[test]
    fn release_gpu_clears_the_shared_device_resources() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let slot = Arc::new(Mutex::new(GpuResources::default()));
        let mut compositor = ViewerCompositor {
            gpu: Some(Arc::clone(&slot)),
            ..ViewerCompositor::default()
        };
        slot.lock().install(
            &gpu.device,
            &gpu.queue,
            LiveScene::new(&gpu.device, &gpu.queue),
        );
        let scene = slot
            .lock()
            .factory()
            .map(LiveScene::fork)
            .expect("the factory was installed");
        let uploads = scene.upload_window(1);
        slot.lock().set_scene(Some(Arc::new(Mutex::new(scene))));

        compositor.release_gpu();

        assert!(slot.lock().device_queue().is_none());
        assert!(slot.lock().scene().is_none());
        assert!(uploads.acquire(0, &|| Ok(())).is_err());
        assert!(compositor.blit.is_none());
        assert!(compositor.sky.is_none());
        assert!(compositor.previews.is_none());
    }

    #[test]
    fn scrolling_preview_crops_only_the_hidden_rows() {
        let preview = |top, bottom| clipped_viewport([1.0, top, 2.0, 4.0], [4.0, bottom], false);
        assert_eq!(preview(1.0, 6.0), Some(([1.0, 1.0, 2.0, 4.0], 0)));
        assert_eq!(
            preview(-1.0, 4.0),
            Some(([1.0, 0.0, 2.0, 3.0], 0x0000_4000))
        );
        assert_eq!(preview(1.0, 4.0), Some(([1.0, 1.0, 2.0, 3.0], 0x4000_0000)));
        assert_eq!(
            preview(-1.0, 2.0),
            Some(([1.0, 0.0, 2.0, 2.0], 0x4000_4000))
        );
        assert_eq!(preview(-4.0, 4.0), None);
        assert_eq!(preview(4.0, 4.0), None);
    }

    #[test]
    fn scene_clips_to_the_target_without_cropping_texture_coordinates() {
        assert_eq!(
            clipped_viewport([-1.0, -1.0, 4.0, 4.0], [4.0, 2.0], true),
            Some(([0.0, 0.0, 3.0, 2.0], 0))
        );
    }

    #[test]
    fn viewer_clips_all_four_corners_in_window_pixels_inside_a_layer() {
        let clip = [12.0, 34.0, 28.0, 50.0];
        let radii = rune::render::pack_clip_radii(clip, [5.0; 4]);
        // The layer shows the inner 16x16 of the scene. A stretched texture would expose
        // its transparent border and a clip in layer coordinates would hide it entirely.
        let inputs = scene_uniform(
            [10.0, 32.0, 20.0, 20.0],
            clip,
            [0, 0, 0, radii],
            [12.0, 34.0],
            [0.0; 2],
        );
        let mut scene = [[0; 4]; 400];
        for row in scene.as_chunks_mut::<20>().0.iter_mut().skip(2).take(16) {
            row[2..18].fill([128, 0, 0, 128]);
        }
        blit_pixels([20, 20], &scene, [16, 16], inputs, |pixels, stride| {
            let pixel = |x: usize, y: usize| {
                let offset = y * stride + x * 4;
                &pixels[offset..offset + 4]
            };
            for x in [0, 15] {
                for y in [0, 15] {
                    assert_eq!(pixel(x, y), [0; 4]);
                }
                let edge = pixel(x, 2);
                assert!((1..128).contains(&edge[3]));
                assert_eq!(edge[0], edge[3]);
                assert_eq!(pixel(x, 8), [128, 0, 0, 128]);
                assert_eq!(pixel(8, x), [128, 0, 0, 128]);
            }
        });
    }

    fn blit_pixels(
        size: [u32; 2],
        pixels: &[[u8; 4]],
        output: [u32; 2],
        inputs: SceneUniform,
        inspect: impl FnOnce(&[u8], usize),
    ) {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
        let (device, queue) = (&gpu.device, &gpu.queue);
        let texture = |[width, height]: [u32; 2], usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage,
                view_formats: &[],
            })
        };
        let scene = texture(
            size,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        queue.write_texture(
            scene.as_image_copy(),
            pixels.as_flattened(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * size[0]),
                rows_per_image: None,
            },
            scene.size(),
        );
        let mut blit = Blit::new(device);
        blit.bind(device, 0, &scene.create_view(&Default::default()));

        queue.write_buffer(&blit.scene, 0, inputs.as_flattened().as_flattened());
        let target = texture(
            output,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let stride = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride) * u64::from(output[1]),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let view = target.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(blit.slot.pipeline(device, FORMAT));
            pass.set_bind_group(0, &blit.bindings[0].as_ref().expect("bound").1, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |result| result.expect("mapped"));
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the copy finished");
        let pixels = buffer.get_mapped_range(..).unwrap();

        inspect(&pixels, stride as usize);
    }
}
