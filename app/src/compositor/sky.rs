use rune::compose::Frame;
use rune::wgpu;

use super::SlotPipeline;
use crate::app::App;
use crate::desktop::preferences_ui::{SKY_EFFECT, SKY_LIGHT_EFFECT, THEME_DOCK};

pub(super) struct Sky {
    slot: SlotPipeline,
    uniforms: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    bake: wgpu::ComputePipeline,
    heights: wgpu::TextureView,
    bodies: wgpu::TextureView,
    sampler: wgpu::Sampler,
    horizon: Option<Horizon>,
    twilight: Twilight,
    aim: [f32; 2],
    pub(super) moving: bool,
    inputs: Option<SkyInputs>,
}

/// What the sky paints when it holds still; equal inputs draw the same pixels.
#[derive(Clone, Copy, PartialEq)]
struct SkyInputs {
    window: [f32; 2],
    night: bool,
    pane: [f32; 4],
    dock: [f32; 4],
    selections: [[f32; 4]; 2],
    nav: [f32; 4],
}

const HORIZON_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

struct Horizon {
    size: [u32; 2],
    read: wgpu::BindGroup,
}

#[derive(Default)]
struct Twilight {
    night: Option<bool>,
    phase: f32,
}

impl Twilight {
    fn advance(&mut self, night: bool, animate: bool, dt: f64) -> f32 {
        let previous = self.night.replace(night);
        let target = f32::from(night);
        if !animate || previous.is_none() {
            self.phase = target;
        } else if previous == Some(night) && self.phase != target {
            // The change frame's elapsed time belongs to the previous theme. On reversal,
            // retrace the same curve from the last painted phase.
            let step = (dt / 0.35) as f32;
            self.phase = (self.phase + if night { step } else { -step }).clamp(0.0, 1.0);
        }
        let t = self.phase;
        t * t * (3.0 - 2.0 * t)
    }
}

impl Sky {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let sampled = |sample_type| wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let color = |filterable| sampled(wgpu::TextureSampleType::Float { filterable });
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("celestial scene"),
            entries: &[
                entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT, uniform),
                entry(1, fragment, color(false)),
                entry(4, fragment, color(true)),
                entry(
                    5,
                    fragment,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let slot = SlotPipeline::new(device, "celestial scene", include_str!("sky.wgsl"), &layout);
        // Rune's direct Metal backend treats a missing pipeline layout as zero bind groups.
        let compute = wgpu::ShaderStages::COMPUTE;
        let bake_bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("overworld horizon"),
            entries: &[
                entry(0, compute, uniform),
                entry(2, compute, sampled(wgpu::TextureSampleType::Uint)),
                entry(
                    3,
                    compute,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: HORIZON_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
            ],
        });
        let bake_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("overworld horizon"),
            bind_group_layouts: &[Some(&bake_bindings)],
            immediate_size: 0,
        });
        let bake = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("overworld horizon"),
            layout: Some(&bake_layout),
            module: &slot.shader,
            entry_point: Some("bake_horizon"),
            compilation_options: Default::default(),
            cache: None,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("celestial layout"),
            size: size_of::<[[f32; 4]; 7]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let texture = |label, width, height, format, data: &[u8]| {
            let size = wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            };
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                texture.as_image_copy(),
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(data.len() as u32 / height),
                    rows_per_image: None,
                },
                size,
            );
            texture.create_view(&Default::default())
        };
        let atlas = image::load_from_memory(crate::resources::SKY_BODIES)
            .expect("bundled sky sprites are a PNG")
            .into_rgba8();
        let bodies = texture(
            "sky sprites",
            atlas.width(),
            atlas.height(),
            wgpu::TextureFormat::Rgba8UnormSrgb,
            &atlas,
        );
        let terrain = texture(
            "overworld heights",
            MAP_SIZE as u32,
            MAP_SIZE as u32,
            wgpu::TextureFormat::Rg8Uint,
            terrain().as_flattened(),
        );
        Self {
            slot,
            uniforms,
            layout,
            bake,
            heights: terrain,
            bodies,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            horizon: None,
            twilight: Twilight::default(),
            aim: [0.0; 2],
            moving: false,
            inputs: None,
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame<'_, App>, pane: [f32; 4]) {
        let rt = &frame.rt;
        let rect = |key| rt.presented(key).map_or([0.0; 4], |(r, _)| r);
        let env = rt.env();
        let scale = env.scale;
        let night = rt.state.preferences.theme.is_dark(env.system_dark);
        self.moving = !rt.reduced_motion();
        if self.moving {
            let [x, y, w, h] = pane;
            let viewport = rt.viewport();
            let target = rt
                .pointer()
                .filter(|&(px, py)| px >= 0.0 && px < viewport.0 && py >= 0.0 && py < viewport.1)
                .map_or([0.0; 2], |(px, py)| {
                    let aim = |p: f32, center: f32, span: f32| {
                        (p - center) / (if p < center { center } else { span - center }).max(1.0)
                    };
                    [
                        aim(px, x + 0.5 * w, viewport.0),
                        aim(py, y + 0.5 * h, viewport.1),
                    ]
                });
            let follow = (-(-18.0 * frame.dt).exp_m1()) as f32;
            for (aim, target) in self.aim.iter_mut().zip(target) {
                *aim += (target - *aim) * follow;
            }
        } else {
            self.aim = [0.0; 2];
        }
        let inputs = SkyInputs {
            window: [frame.size.0 as f32 / scale, frame.size.1 as f32 / scale],
            night,
            pane,
            dock: rect(THEME_DOCK),
            selections: [rect("theme/indicator"), rect("language/indicator")],
            nav: rect("section-Appearance"),
        };
        if !self.moving && self.inputs == Some(inputs) {
            frame.effects_unchanged();
        } else {
            self.inputs = (!self.moving).then_some(inputs);
            let uniforms = [
                [
                    inputs.window[0],
                    inputs.window[1],
                    self.twilight.advance(night, self.moving, frame.dt),
                    if self.moving { rt.t as f32 } else { 0.0 },
                ],
                pane,
                inputs.dock,
                inputs.selections[0],
                inputs.selections[1],
                inputs.nav,
                [self.aim[0], self.aim[1], 0.0, 0.0],
            ];
            let bytes = uniforms.map(|v| v.map(f32::to_ne_bytes));
            frame.write_buffer(&self.uniforms, 0, bytes.as_flattened().as_flattened());
            let size = [
                pane[2].ceil().max(1.0) as u32,
                (pane[3] * 0.375).ceil().max(1.0) as u32,
            ];
            if self.horizon.as_ref().is_none_or(|h| h.size != size) {
                self.horizon = Some(self.bake_horizon(frame, size));
            }
        }
        let horizon = &self
            .horizon
            .as_ref()
            .expect("the horizon target exists")
            .read;
        self.slot.draw(frame, |mark, _| match mark {
            SKY_EFFECT => Some((horizon, 0)),
            SKY_LIGHT_EFFECT => Some((horizon, 1)),
            _ => None,
        });
    }

    fn bake_horizon(&self, frame: &mut Frame<'_, App>, size: [u32; 2]) -> Horizon {
        let device = frame.device;
        let view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("overworld horizon"),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: 2 * size[1], // Day above night, one dispatch for both.
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HORIZON_FORMAT,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let uniform = wgpu::BindGroupEntry {
            binding: 0,
            resource: self.uniforms.as_entire_binding(),
        };
        let texture = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        let bind = |layout: &wgpu::BindGroupLayout, entries: &[wgpu::BindGroupEntry<'_>]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("overworld horizon"),
                layout,
                entries,
            })
        };
        let write = bind(
            &self.bake.get_bind_group_layout(0),
            &[
                uniform.clone(),
                texture(2, &self.heights),
                texture(3, &view),
            ],
        );
        let mut pass = frame
            .encoder
            .begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("overworld horizon"),
                timestamp_writes: None,
            });
        pass.set_pipeline(&self.bake);
        pass.set_bind_group(0, &write, &[]);
        pass.dispatch_workgroups(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        Horizon {
            size,
            read: bind(
                &self.layout,
                &[
                    uniform,
                    texture(1, &self.bodies),
                    texture(4, &view),
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            ),
        }
    }
}

const MAP_SIZE: usize = 128;

// Each column stores ground elevation and the top of its spruce canopy (zero for open sky).
fn terrain() -> [[u8; 2]; MAP_SIZE * MAP_SIZE] {
    let mut map = [[0; 2]; MAP_SIZE * MAP_SIZE];
    let step = std::f32::consts::TAU / MAP_SIZE as f32;
    for (i, cell) in map.iter_mut().enumerate() {
        let x = (i % MAP_SIZE) as f32 * step;
        let z = (i / MAP_SIZE) as f32 * step;
        let relief = 7.0
            + 3.4 * (2.0 * x + z.cos()).sin()
            + 2.8 * (2.0 * z - x).cos()
            + 1.7 * (4.0 * x + 3.0 * z).sin()
            + 0.8 * (6.0 * z - 3.0 * x).sin();
        cell[0] = relief.round() as u8;
    }
    let mut seed = 739u32;
    for _ in 0..120 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let x = (seed >> 8) as usize % MAP_SIZE;
        let z = (seed >> 20) as usize % MAP_SIZE;
        let ground = map[z * MAP_SIZE + x][0];
        if ground < 6 {
            continue;
        }
        for dz in -2i32..=2 {
            for dx in -2i32..=2 {
                let ring = dx.abs().max(dz.abs());
                if dx.abs() + dz.abs() == 4 {
                    continue;
                }
                let index = ((z as i32 + dz).rem_euclid(MAP_SIZE as i32) as usize) * MAP_SIZE
                    + (x as i32 + dx).rem_euclid(MAP_SIZE as i32) as usize;
                let top = ground + 7 - 2 * ring as u8;
                if top > map[index][1] & 0x7f {
                    map[index][1] = top | if ring == 0 { 0x80 } else { 0 };
                }
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::Twilight;

    #[test]
    fn twilight_reverses_from_the_painted_sky_and_respects_reduced_motion() {
        let mut sky = Twilight::default();
        assert_eq!(sky.advance(true, true, 0.0), 1.0);
        assert_eq!(sky.advance(false, true, 1.0), 1.0);
        let dawn = sky.advance(false, true, 0.14);
        assert!(dawn > 0.0 && dawn < 1.0);
        assert_eq!(sky.advance(true, true, 0.016), dawn);
        let dusk = sky.advance(true, true, 0.07);
        assert!(dusk > dawn && dusk < 1.0);
        assert_eq!(sky.advance(true, true, 0.08), 1.0);

        sky.advance(false, true, 0.016);
        sky.advance(false, true, 0.1);
        assert_eq!(sky.advance(false, false, 0.016), 0.0);
        assert_eq!(sky.advance(false, true, 0.016), 0.0);
    }
}
