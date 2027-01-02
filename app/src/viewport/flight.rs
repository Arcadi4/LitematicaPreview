use rune::{Key, KeyEvent, PhysicalInput, PhysicalKeyCode, Tx};

use super::{VIEWPORT, Viewport};
use crate::app::App;
use crate::preferences::{Action, HoldKey};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FlightKey {
    Key(Option<PhysicalKeyCode>),
    Modifier(HoldKey),
}

impl App {
    pub(crate) fn toggle_flying(&mut self, tx: &mut Tx) {
        if self.spectator {
            self.release_flight(tx);
            return;
        }
        let fov = self.preferences().fov;
        let sensitivity = self.preferences().sensitivity;
        let Some(camera) = self.flight_camera() else {
            return;
        };
        camera.set_sensitivity(sensitivity);
        camera.enter_flight(fov);
        self.close_materials(tx);
        self.close_information(tx);
        self.close_view_menus();
        self.spectator = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.look_previous = None;
            tx.set_pointer_mode(rune::PointerMode::locked());
        }
        tx.focus(VIEWPORT, false);
    }

    pub(crate) fn stop_flying(&mut self) {
        if !self.spectator {
            return;
        }
        self.leave_flight();
        self.spectator = false;
        self.movement.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.look_previous = None;
        }
    }

    pub(crate) fn release_flight(&mut self, _tx: &mut Tx) {
        if self.spectator {
            self.stop_flying();
            #[cfg(not(target_arch = "wasm32"))]
            _tx.set_pointer_mode(rune::PointerMode::FREE);
        }
    }

    pub(crate) fn poll_flight(&mut self, dt: f64, tx: &mut Tx) -> bool {
        if !self.spectator {
            #[cfg(not(target_arch = "wasm32"))]
            tx.set_pointer_mode(rune::PointerMode::FREE);
            return false;
        }
        let mut changed = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            tx.set_pointer_mode(rune::PointerMode::locked());
            let [dx, dy] = tx.take_raw_pointer_motion();
            if dx != 0.0 || dy != 0.0 {
                self.look_camera(dx, dy);
                changed = true;
            }
            let _ = tx.take_raw_pointer_buttons();
        }
        if !self.movement.is_empty() || self.camera_mut().is_some_and(|camera| camera.coasting()) {
            use Action::*;
            let held = |action| self.movement.iter().any(|(key, _)| *key == action);
            let axis = |plus, minus| f32::from(held(plus)) - f32::from(held(minus));
            let (forward, right, up) = (
                axis(FlyForward, FlyBackward),
                axis(FlyRight, FlyLeft),
                axis(FlyUp, FlyDown),
            );
            if let Some(camera) = self.camera_mut() {
                camera.fly_move(forward, right, up, dt as f32);
                changed = true;
            }
            tx.wake_after(std::time::Duration::from_millis(16));
        }
        changed
    }

    fn press_flight_key(&mut self, action: Action, key: FlightKey, tx: &mut Tx) {
        if action == Action::FlyExit {
            self.release_flight(tx);
        } else if !tx.key_repeat() {
            if self.movement.is_empty() {
                self.last_poll = Some(tx.clock());
            }
            self.movement.insert((action, key));
        }
    }

    fn flight_chord(
        &mut self,
        event: &KeyEvent,
        physical: Option<PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> bool {
        let Some(action) = self.preferences().flight_action(event, tx) else {
            return false;
        };
        self.press_flight_key(action, FlightKey::Key(physical), tx);
        true
    }

    fn flight_modifier(&mut self, hold: HoldKey, down: bool, tx: &mut Tx) -> bool {
        let Some(action) = self.preferences().flight_modifier(hold) else {
            return false;
        };
        let key = FlightKey::Modifier(hold);
        if down {
            self.press_flight_key(action, key, tx);
            true
        } else {
            self.movement.remove(&(action, key))
        }
    }

    pub(crate) fn flight_input(&mut self, input: &PhysicalInput, tx: &mut Tx) -> bool {
        if !self.spectator {
            return false;
        }
        match input {
            PhysicalInput::FocusLost => {
                self.release_flight(tx);
                true
            }
            PhysicalInput::Modifiers(mods) => {
                // A flags-only change need not have a corresponding modifier key press.
                let mut changed = false;
                for hold in [
                    HoldKey::Control,
                    HoldKey::Shift,
                    HoldKey::Alt,
                    HoldKey::Super,
                ] {
                    let down = hold.held(*mods);
                    let held = self
                        .movement
                        .iter()
                        .any(|&(_, key)| key == FlightKey::Modifier(hold));
                    if held != down {
                        changed |= self.flight_modifier(hold, down, tx);
                        if !self.spectator {
                            break;
                        }
                    }
                }
                changed
            }
            PhysicalInput::Key {
                key,
                pressed: false,
                ..
            } => {
                let before = self.movement.len();
                self.movement
                    .retain(|&(_, held)| held != FlightKey::Key(Some(*key)));
                self.movement.len() != before
            }
            PhysicalInput::Key {
                key: PhysicalKeyCode::Space,
                mods,
                text: None,
                ..
            } => {
                let event = KeyEvent {
                    key: Key::Text(" ".into()),
                    mods: *mods,
                };
                self.flight_chord(&event, Some(PhysicalKeyCode::Space), tx)
            }
            _ => false,
        }
    }

    pub(crate) fn flight_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.spectator {
            return false;
        }
        if let Key::Modifier { modifier, pressed } = event.key {
            return HoldKey::from_modifier(modifier).is_some_and(|hold| {
                self.flight_modifier(hold, pressed || hold.held(event.mods), tx)
            });
        }
        self.flight_chord(event, tx.physical_key(), tx)
    }

    pub(crate) fn key_up(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if let Key::Modifier {
            modifier,
            pressed: false,
        } = event.key
        {
            return HoldKey::from_modifier(modifier).is_some_and(|hold| {
                !hold.held(event.mods) && self.flight_modifier(hold, false, tx)
            });
        }
        let before = self.movement.len();
        let physical = tx.physical_key();
        self.movement
            .retain(|&(action, held)| match (held, physical) {
                (FlightKey::Modifier(_), _) => true,
                (FlightKey::Key(Some(down)), Some(up)) => down != up,
                (FlightKey::Key(_), _) => !self.preferences.matches_release(action, event),
            });
        self.movement.len() != before
    }
}
