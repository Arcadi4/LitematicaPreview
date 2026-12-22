use rune::compose::Frame;
use rune::wgpu;

use super::Blit;
use crate::app::App;
use crate::preferences_ui::{PREVIEW_EFFECT, PreferencesSection, PreviewChoice, PreviewPane};
use crate::world::demo::{Preview, Sample};

pub(super) struct PreviewStage {
    section: PreferencesSection,
    previews: Vec<Option<Preview>>,
    blit: Blit,
    clock: f32,
    aim: [f32; 2],
    pub(super) moving: bool,
}

impl PreviewStage {
    pub(super) fn new(device: &wgpu::Device, section: PreferencesSection) -> Self {
        Self {
            section,
            previews: section.panes().iter().map(|_| None).collect(),
            blit: Blit::new(device),
            clock: 0.0,
            aim: [0.0; 2],
            moving: false,
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame<'_, App>, clip: [f32; 4]) {
        let rt = &frame.rt;
        let section = rt.state.preferences_section;
        if section != self.section {
            *self = Self::new(frame.device, section);
        }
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
        self.moving = false;
        let mut cycling = false;
        for (index, &pane) in section.panes().iter().enumerate() {
            let Some(([left, top, width, height], _)) = rt.presented(pane.key()) else {
                continue;
            };
            if top + height <= y
                || top >= y + h
                || left + width <= x
                || left >= x + w
                || width < 1.0
                || height < 1.0
            {
                continue;
            }
            let world = &rt.state.preferences.world;
            let (orthographic, transition) = match pane {
                PreviewPane::Sun => (rt.state.preferences.world_orthographic, None),
                PreviewPane::Choice(
                    PreviewChoice::Schematic(ortho) | PreviewChoice::World(ortho),
                ) => (ortho, None),
                PreviewPane::Choice(PreviewChoice::Transition(t)) => {
                    (rt.state.preferences.world_orthographic, Some(t))
                }
            };
            if self.previews[index].is_none() {
                let sample = match pane {
                    PreviewPane::Choice(PreviewChoice::Schematic(_)) => {
                        let Some(path) = rt.state.demos.first() else {
                            continue;
                        };
                        Sample::cottage(path)
                    }
                    _ => Sample::woodlands(&rt.state.world_demo_dir),
                };
                let Some(sample) = sample else {
                    self.moving = true;
                    continue;
                };
                let Ok(sample) = sample else {
                    continue;
                };
                match Preview::new(frame.device, frame.queue, sample, transition) {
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
            cycling |= transition.is_some() && !reduced_motion;
            let orbit = if transition.is_some() && !reduced_motion {
                self.clock * 0.12
            } else {
                0.0
            };
            let orientation = if pane == PreviewPane::Sun {
                preview.set_sun(world.sun_minute);
                // Toward the south, where the sun crosses from left to right.
                [std::f32::consts::PI, 0.62]
            } else {
                [
                    std::f32::consts::FRAC_PI_4 + orbit + self.aim[0] * 0.35,
                    0.52 - self.aim[1] * 0.16,
                ]
            };
            let size = (
                (width * scale).round().max(1.0) as u32,
                (height * scale).round().max(1.0) as u32,
            );
            let result = preview
                .advance(self.clock, dt, reduced_motion)
                .and_then(|()| preview.encode(frame.encoder, orthographic, size, orientation));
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
}
