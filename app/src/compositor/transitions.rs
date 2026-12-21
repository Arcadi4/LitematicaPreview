use rune::compose::Frame;
use rune::wgpu;

use super::Blit;
use crate::app::App;
use crate::preferences_ui::{TRANSITION_EFFECT, transition_pane_key};
use crate::render::scene::ColumnTransition;
use crate::world::demo::TransitionPreviews;

/// The transitions preferences page: every [`ColumnTransition`] playing live in its pane,
/// the camera leaning toward the pointer.
pub(super) struct TransitionStage {
    previews: TransitionPreviews,
    blit: Blit,
    aim: [f32; 2],
}

impl TransitionStage {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self {
            previews: TransitionPreviews::new(device, queue),
            blit: Blit::new(device),
            aim: [0.0; 2],
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame<'_, App>, stage: [f32; 4]) {
        let rt = &frame.rt;
        let reduced_motion = rt.reduced_motion();
        let scale = rt.env().scale;
        let lighting = rt.state.preferences.lighting.frame();
        let panes = ColumnTransition::ALL.map(|t| rt.presented(transition_pane_key(t)));
        let [x, y, w, h] = stage;
        let target = rt
            .pointer()
            .filter(|&(px, py)| px >= x && px < x + w && py >= y && py < y + h)
            .map_or([0.0; 2], |(px, py)| {
                [
                    ((px - x) / w.max(1.0) * 2.0 - 1.0).clamp(-1.0, 1.0),
                    ((py - y) / h.max(1.0) * 2.0 - 1.0).clamp(-1.0, 1.0),
                ]
            });
        let dt = (frame.dt as f32).min(0.05);
        if reduced_motion {
            self.aim = [0.0; 2];
        } else {
            let follow = -(-6.0 * dt).exp_m1();
            for (aim, target) in self.aim.iter_mut().zip(target) {
                *aim += (target - *aim) * follow;
            }
        }
        let Some(path) = &rt.state.world_demo else {
            return;
        };
        if let Err(error) = self.previews.advance(dt, reduced_motion, path) {
            eprintln!("The transition previews failed to stream: {error}");
        }
        for (index, (transition, pane)) in ColumnTransition::ALL.into_iter().zip(panes).enumerate()
        {
            let Some(([_, _, width, height], _)) = pane else {
                continue;
            };
            let size = (
                (width * scale).round().max(1.0) as u32,
                (height * scale).round().max(1.0) as u32,
            );
            match self.previews.encode(
                frame.encoder,
                transition,
                size,
                lighting,
                self.aim,
                reduced_motion,
            ) {
                Ok(Some(view)) => self.blit.bind(frame.device, index, &view),
                Ok(None) => {}
                Err(error) => eprintln!("The {transition:?} preview failed to render: {error}"),
            }
        }
        let Blit { slot, bindings, .. } = &mut self.blit;
        slot.draw(frame, |mark| {
            let index = mark.checked_sub(TRANSITION_EFFECT)? as usize;
            let (_, binding) = bindings.get(index)?.as_ref()?;
            Some((binding, 0))
        });
    }
}
