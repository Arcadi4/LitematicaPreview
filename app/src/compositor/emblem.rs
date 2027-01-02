use rune::compose::Frame;
use rune::image::{RgbaImage, png_rgba8};
use rune::{Color, wgpu};
use rune_kit::Kit;
use rune_light::{Glass, GlassLight, GlassRenderer, GlassSettings};

use crate::app::App;
use crate::resources::APP_ICON;
use litematica_render::upload::OwnedView;

// Two texels per logical point, including the clear space around the 56-point icon.
const SIDE: usize = 176;
const ICON: usize = 112;
const PAD: usize = (SIDE - ICON) / 2;
// Glass and the viewport blit both sample in linear light. Let the attachments encode RGB.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

pub(super) struct Emblem {
    glass: GlassRenderer,
    backdrop: OwnedView,
    fluence: OwnedView,
    output: OwnedView,
    icon: RgbaImage,
    pixels: Vec<[u8; 4]>,
    inputs: Option<Lighting>,
}

#[derive(Clone, Copy, PartialEq)]
struct Lighting {
    dark: bool,
    softbox: [f32; 2],
}

impl Emblem {
    pub(super) fn new(frame: &Frame<'_, App>) -> Self {
        let device = frame.device;
        let side = SIDE as u32;
        let texture = |label, width, usage| {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height: width,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage,
                view_formats: &[],
            });
            OwnedView(texture.create_view(&Default::default()))
        };
        let sampled = wgpu::TextureUsages::TEXTURE_BINDING;
        let icon = png_rgba8(APP_ICON).expect("the bundled app icon is a PNG");
        assert_eq!(icon.dimensions(), (ICON as u32, ICON as u32));
        Self {
            glass: GlassRenderer::new(device, side, side, FORMAT),
            backdrop: texture(
                "emblem backdrop",
                side,
                sampled | wgpu::TextureUsages::COPY_DST,
            ),
            // WebGPU initializes the single texel to black. There is no indirect light source.
            fluence: texture("emblem fluence", 1, sampled),
            output: texture(
                "emblem glass",
                side,
                sampled | wgpu::TextureUsages::RENDER_ATTACHMENT,
            ),
            icon,
            pixels: Vec::new(),
            inputs: None,
        }
    }

    // Glass samples RGB even outside the slab. Flatten only the translucent PNG edges in
    // linear light, keeping the opaque logo bytes and the surrounding Kit color intact.
    fn upload_backdrop(&mut self, queue: &wgpu::Queue, dark: bool) {
        let background = Kit::neutral(dark).c.bg_base;
        let encode = |c: Color| c.premul_srgb(1.0).map(|v| (v * 255.0).round() as u8);
        let base = encode(background);
        self.pixels.clear();
        self.pixels.resize(SIDE * SIDE, base);
        for (i, &[r, g, b, a]) in self.icon.pixels().enumerate() {
            let x = PAD + i % ICON;
            let y = PAD + i / ICON;
            self.pixels[y * SIDE + x] = match a {
                0 => continue,
                255 => [r, g, b, a],
                _ => encode(background.mix(Color::srgb_u8(r, g, b), f32::from(a) / 255.0)),
            };
        }
        let texture = self.backdrop.texture();
        queue.write_texture(
            texture.as_image_copy(),
            self.pixels.as_flattened(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIDE as u32 * 4),
                rows_per_image: None,
            },
            texture.size(),
        );
    }

    pub(super) fn draw(
        &mut self,
        frame: &mut Frame<'_, App>,
        rect: [f32; 4],
    ) -> &wgpu::TextureView {
        let rt = &frame.rt;
        let dark = rt.state.preferences.theme.is_dark(rt.env().system_dark);
        let softbox = softbox(frame, rect);
        let inputs = Lighting { dark, softbox };
        if self.inputs == Some(inputs) {
            frame.effects_unchanged();
            return &self.output;
        }
        if self.inputs.is_none_or(|old| old.dark != dark) {
            self.upload_backdrop(frame.queue, dark);
        }

        // One point of glass beyond the artwork, with continuous corners and a shallow
        // crown. The shoulder refracts the blue perimeter, not the fine lines in the mark.
        let lens = Glass::rounded(30.0, 30.0, 116.0, 116.0, -30.0)
            .thickness(6.5)
            .bevel(9.0)
            .gap(1.5)
            .dome(3.5)
            .ior(1.43)
            .dispersion(0.016)
            .frost(0.05)
            .tint([0.0024, 0.0008, 0.0003]);
        let lights = [
            GlassLight {
                pos: [softbox[0], softbox[1], 96.0, 19.0],
                color: [40.0, 44.0, 48.0, 0.0],
            },
            GlassLight {
                pos: [-10.0, 4.0, 78.0, 18.0],
                color: [68.0, 78.0, 88.0, 0.0],
            },
            GlassLight {
                pos: [174.0, 136.0, 56.0, 15.0],
                color: [32.0, 74.0, 98.0, 0.0],
            },
        ];
        let settings = GlassSettings {
            env: if dark { 1.1 } else { 1.4 },
            shadow: if dark { 0.17 } else { 0.13 },
            shadow_offset: [1.0, 6.0],
            // The shadow falls to zero at 1.6 × blur, before the slot edge on every side.
            shadow_blur: 13.0,
            caustic: 0.85,
        };
        self.glass.render(
            frame.device,
            frame.queue,
            frame.encoder,
            &[lens],
            &lights,
            settings,
            &self.backdrop,
            &self.fluence,
            &self.output,
        );
        self.inputs = Some(inputs);
        &self.output
    }
}

fn softbox(frame: &Frame<'_, App>, [x, y, w, h]: [f32; 4]) -> [f32; 2] {
    const REST: [f32; 2] = [50.0, 38.0];
    if frame.rt.reduced_motion() {
        return REST;
    }
    let Some((px, py)) = frame
        .rt
        .pointer()
        .filter(|&(px, py)| px >= x && px < x + w && py >= y && py < y + h)
    else {
        return REST;
    };
    let dx = (px - x) / w * 2.0 - 1.0;
    let dy = (py - y) / h * 2.0 - 1.0;
    // Return to the fixed studio angle in the padding without scheduling animation frames.
    let t = ((1.0 - dx.abs().max(dy.abs())) * 3.0).min(1.0);
    let follow = t * t * (3.0 - 2.0 * t);
    [
        (REST[0] + follow * (88.0 + 54.0 * dx - REST[0])).round(),
        (REST[1] + follow * (81.0 + 50.0 * dy - REST[1])).round(),
    ]
}
