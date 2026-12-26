mod sky;
mod transitions;

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use rune::compose::{Compositor, DeviceKey, Frame};
use rune::wgpu;

use crate::app::{App, GpuResources, VIEWPORT};
use crate::preferences_ui::SKY;
use crate::view::SCENE_EFFECT;

#[derive(Default)]
pub(crate) struct ViewerCompositor {
    device: Option<DeviceKey>,
    blit: Option<Blit>,
    sky: Option<sky::Sky>,
    previews: Option<transitions::PreviewStage>,
    gpu: Option<Arc<Mutex<GpuResources>>>,
    terrain_moving: bool,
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
        self.terrain_moving = false;
        self.pack_settling = false;
        if self
            .gpu
            .as_ref()
            .is_none_or(|slot| !Arc::ptr_eq(slot, &frame.rt.state.gpu))
        {
            self.gpu = Some(frame.rt.state.gpu.clone());
        }
        let device_key = frame.device_key();
        if self.device != Some(device_key) {
            self.device = Some(device_key);
            self.blit = None;
            self.sky = None;
            self.previews = None;
            frame.rt.state.set_gpu(frame.device, frame.queue);
        }
        if let Some((rect, _)) = frame.rt.presented(SKY) {
            self.blit = None;
            self.previews = None;
            self.sky
                .get_or_insert_with(|| sky::Sky::new(frame.device, frame.queue))
                .draw(frame, rect);
            return;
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
            return;
        }
        self.previews = None;
        let Some((rect, _)) = frame.rt.presented(VIEWPORT) else {
            self.blit = None;
            frame.draw_ui();
            return;
        };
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
        let reduced_motion = frame.rt.reduced_motion();
        let s = &mut frame.rt.state;
        let Some(scene) = s.gpu.lock().scene() else {
            self.blit = None;
            frame.draw_ui();
            return;
        };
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
        let Some(tab) = s.active_tab_mut() else {
            frame.draw_ui();
            return;
        };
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
                frame.draw_ui();
                return;
            }
        };
        self.pack_settling = scene.pack_settling();
        let pack_error = scene.pack_error().map(str::to_owned);
        let blit = self.blit.get_or_insert_with(|| Blit::new(frame.device));
        blit.bind(frame.device, 0, &texture);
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
        if !changed {
            frame.effects_unchanged();
        }
        let Blit { slot, bindings, .. } = blit;
        let (_, binding) = bindings[0].as_ref().expect("bound preview texture");
        slot.draw(frame, |mark, crop| {
            (mark == SCENE_EFFECT).then_some((binding, crop))
        });
    }

    fn partial_frames(&self) -> bool {
        true
    }

    fn release_gpu(&mut self) {
        self.terrain_moving = false;
        self.pack_settling = false;
        self.device = None;
        self.blit = None;
        self.sky = None;
        self.previews = None;
        if let Some(gpu) = &self.gpu {
            *gpu.lock() = GpuResources::default();
        }
    }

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
        self.blit.is_some() || self.sky.is_some() || self.previews.is_some()
    }
}

/// Samples scene textures into their effect slots; each slot index binds its own texture.
struct Blit {
    slot: SlotPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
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
            ],
        });
        let slot = SlotPipeline::new(
            device,
            "schematic viewport blit",
            include_str!("viewport.wgsl"),
            &layout,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            slot,
            layout,
            sampler,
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
            ],
        });
        self.bindings[index] = Some((view.clone(), bind));
    }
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
        wgsl: &'static str,
        bindings: &wgpu::BindGroupLayout,
    ) -> Self {
        Self {
            label,
            shader: crate::render::shader(device, label, wgsl),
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
    fn draw<'b>(
        &mut self,
        frame: &mut Frame<'_, App>,
        layer: impl Fn(u32, u32) -> Option<(&'b wgpu::BindGroup, u32)>,
    ) {
        let clear = frame.rt.clear_color();
        frame.prepare_ui();
        frame
            .ui
            .draw_with(frame.encoder, frame.target, clear, &mut |pass, site| {
                let [x, y, width, height] = site.instance.rect;
                let x = (x - site.origin[0]).max(0.0);
                let top = y - site.origin[1];
                let y = top.max(0.0);
                let width = width.min(site.size[0] as f32 - x);
                let visible = (top + height).min(site.size[1] as f32) - y;
                if width > 0.0 && visible > 0.0 {
                    // The GPU viewport must fit its target, so the shader crops the texture instead.
                    let crop = crop_margins(y - top, top + height - y - visible, height);
                    let Some((binding, index)) = layer(site.mark, crop) else {
                        return;
                    };
                    let height = visible;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::context::LiveScene;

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
    fn a_partly_hidden_viewport_shows_only_the_rows_in_view() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
        const ROWS: u32 = 4;
        let (device, queue) = (&gpu.device, &gpu.queue);
        let texture = |height, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: 1,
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
            ROWS,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        let rows = [
            [10, 0, 0, 255],
            [20, 0, 0, 255],
            [30, 0, 0, 255],
            [40, 0, 0, 255],
        ];
        queue.write_texture(
            scene.as_image_copy(),
            rows.as_flattened(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: None,
            },
            scene.size(),
        );
        let mut blit = Blit::new(device);
        blit.bind(device, 0, &scene.create_view(&Default::default()));

        // One row is hidden above the window and one below it.
        let crop = crop_margins(1.0, 1.0, ROWS as f32);
        let target = texture(
            2,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let stride = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride) * 2,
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
            pass.draw(0..3, crop..crop + 1);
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

        assert_eq!([pixels[0], pixels[stride as usize]], [20, 30]);
    }
}
