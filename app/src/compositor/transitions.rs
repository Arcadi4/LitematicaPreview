use rune::compose::Frame;
use rune::{Runtime, wgpu};

use super::Blit;
use crate::app::App;
use crate::desktop::preferences_ui::{
    PREVIEW_EFFECT, PreferencesSection, PreviewChoice, PreviewPane,
};
use crate::desktop::world::demo::{Preview, Sample};
use litematica_render::context::LiveScene;

fn overlaps([left, top, width, height]: [f32; 4], [x, y, w, h]: [f32; 4]) -> bool {
    width >= 1.0
        && height >= 1.0
        && top + height > y
        && top < y + h
        && left + width > x
        && left < x + w
}

/// An empty scene for one picture, which shares the viewer's compiled pipelines.
fn scene(rt: &Runtime<App>) -> Option<LiveScene> {
    rt.state.gpu.lock().factory().map(LiveScene::sibling)
}

fn pixels(width: f32, height: f32, scale: f32) -> (u32, u32) {
    let round = |x: f32| (x * scale).round().max(1.0) as u32;
    (round(width), round(height))
}

pub(super) struct PreviewStage {
    section: PreferencesSection,
    previews: Vec<Option<Preview<'static>>>,
    blit: Blit,
    clock: f32,
    aim: [f32; 2],
    pub(super) moving: bool,
}

impl PreviewStage {
    pub(super) fn new(device: &wgpu::Device, section: PreferencesSection) -> Self {
        Self {
            section,
            previews: Vec::new(),
            blit: Blit::new(device),
            clock: 0.0,
            aim: [0.0; 2],
            moving: false,
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame<'_, App>, clip: [f32; 4]) {
        let section = frame.rt.state.preferences_section;
        if section != self.section {
            *self = Self::new(frame.device, section);
        }
        self.moving = false;
        let mut panes = section.panes();
        if section == PreferencesSection::WorldPreviews && !frame.rt.state.preferences.world.enabled
        {
            let visible = panes.partition_point(|pane| {
                matches!(pane, PreviewPane::Choice(PreviewChoice::Save(_)))
            });
            panes = &panes[..visible];
            self.clock = 0.0;
        }
        // Dropping a scene alone leaves its presentation texture bound to the effect slot.
        self.previews.resize_with(panes.len(), || None);
        self.blit.bindings.truncate(panes.len());
        if let Some(index) = panes.iter().position(|p| *p == PreviewPane::Sun) {
            self.draw_diorama(frame, index, clip);
        }
        let rt = &frame.rt;
        let reduced_motion = rt.reduced_motion();
        let scale = rt.env().scale;
        let [x, y, w, h] = clip;
        let target = rt
            .pointer()
            .filter(|&(px, py)| px >= x && px < x + w && py >= y && py < y + h)
            .map_or([0.0; 2], |(px, py)| {
                [(px - x) / w * 2.0 - 1.0, (py - y) / h * 2.0 - 1.0]
            });
        let dt = (frame.dt as f32).min(0.05);
        let mut following = false;
        if reduced_motion {
            self.aim = [0.0; 2];
        } else {
            let follow = -(-6.0 * dt).exp_m1();
            for (aim, target) in self.aim.iter_mut().zip(target) {
                *aim += (target - *aim) * follow;
                following |= (target - *aim).abs() > 0.001;
            }
        }
        let mut cycling = false;
        for (index, &pane) in panes.iter().enumerate() {
            let PreviewPane::Choice(choice) = pane else {
                continue;
            };
            let Some((rect @ [_, _, width, height], _)) = rt.presented(pane.key()) else {
                continue;
            };
            if !overlaps(rect, clip) {
                continue;
            }
            let orthographic = match choice {
                PreviewChoice::Save(_) => true,
                PreviewChoice::Schematic(ortho) | PreviewChoice::World(ortho) => ortho,
                PreviewChoice::Transition(_) => rt.state.preferences.world_orthographic,
                PreviewChoice::Background(_) => false,
            };
            if self.previews[index].is_none() {
                let sample = match choice {
                    PreviewChoice::Schematic(_) => Sample::cottage(),
                    _ => Sample::woodlands(),
                };
                let Some(sample) = sample else {
                    self.moving = true;
                    continue;
                };
                let Ok(sample) = sample else {
                    continue;
                };
                let Some(scene) = scene(rt) else {
                    continue;
                };
                match Preview::new(scene, sample, pane) {
                    Ok(preview) => self.previews[index] = Some(preview),
                    Err(error) => {
                        eprintln!("Failed to prepare {}: {error}", pane.key());
                        continue;
                    }
                }
            }
            let preview = self.previews[index]
                .as_mut()
                .expect("visible pane is ready");
            self.moving |= following;
            let orbit = if matches!(choice, PreviewChoice::Transition(_)) && !reduced_motion {
                cycling = true;
                self.clock * 0.12
            } else {
                0.0
            };
            // The backgrounds look lower and tilt less, so the horizon and the clouds overhead
            // stay above the terrain wherever the pointer is.
            let (pitch, tilt) = match choice {
                PreviewChoice::Background(_) => (0.24, 0.06),
                PreviewChoice::Save(_) => (0.72, 0.10),
                _ => (0.52, 0.16),
            };
            let orientation = [
                std::f32::consts::FRAC_PI_4 + orbit + self.aim[0] * 0.35,
                pitch - self.aim[1] * tilt,
            ];
            let size = pixels(width, height, scale);
            let result =
                preview
                    .advance(self.clock, dt, reduced_motion)
                    .and_then(|()| match choice {
                        PreviewChoice::Background(background) => preview.encode_background(
                            frame.encoder,
                            rt.state.preferences.world.sun_minute as f32,
                            background,
                            size,
                            orientation,
                        ),
                        _ => preview.encode(frame.encoder, orthographic, size, orientation),
                    });
            match result {
                Ok(view) => self.blit.bind(frame.device, index, &view),
                Err(error) => eprintln!("Failed to render {}: {error}", pane.key()),
            }
        }
        if cycling {
            self.clock += dt;
            self.moving = true;
        }
        let Blit { slot, bindings, .. } = &mut self.blit;
        slot.draw(frame, |mark, crop| {
            let index = mark.checked_sub(PREVIEW_EFFECT)? as usize;
            let (_, binding) = bindings.get(index)?.as_ref()?;
            Some((binding, crop))
        });
    }

    fn draw_diorama(&mut self, frame: &mut Frame<'_, App>, index: usize, clip: [f32; 4]) {
        let key = PreviewPane::Sun.key();
        let Some((rect @ [_, _, width, height], _)) = frame.rt.presented(key) else {
            return;
        };
        if !overlaps(rect, clip) {
            return;
        }
        let Some(sample) = Sample::woodlands() else {
            self.moving = true;
            return;
        };
        let Ok(sample) = sample else {
            return;
        };
        let preview = match &mut self.previews[index] {
            Some(preview) => preview,
            empty => {
                let Some(scene) = scene(frame.rt) else {
                    return;
                };
                match Preview::new(scene, sample, PreviewPane::Sun) {
                    Ok(preview) => empty.insert(preview),
                    Err(error) => {
                        eprintln!("Failed to prepare {key}: {error}");
                        return;
                    }
                }
            }
        };
        let reduced_motion = frame.rt.reduced_motion();
        let scale = frame.rt.env().scale;
        let state = &mut frame.rt.state;
        let diorama = &mut state.diorama;
        diorama.place(sample);
        diorama.resize([width, height]);
        self.moving = diorama.advance(
            (frame.dt as f32).min(0.05),
            state.preferences.world.sun_minute,
            reduced_motion,
        );
        let size = pixels(width, height, scale);
        let corner = rune_kit::Kit::neutral(true).radius.lg;
        match preview.encode_diorama(frame.encoder, diorama, size, scale, corner) {
            Ok(view) => self.blit.bind(frame.device, index, &view),
            Err(error) => eprintln!("Failed to render {key}: {error}"),
        }
    }
}
