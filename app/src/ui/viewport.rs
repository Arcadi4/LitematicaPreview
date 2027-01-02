//! Rune's interactive scene and camera controls, shared by both window hosts.

pub(crate) mod flight;
pub(crate) mod toolbar;

use rune::{El, GesturePhase, KeyEvent, Phase, PointerButton, Tx, WheelEvent, col, row};
use rune_kit::{Divider, Kit, MenuState};

use crate::app::App;
use crate::preferences::{Action, Preferences};
use crate::ui::layer_rail::RAIL_INSET;
use crate::ui::motion;
use crate::ui::section;
use litematica_render::camera::Camera;

pub(crate) const SCENE_EFFECT: u32 = 1;
pub(crate) const VIEWPORT: &str = "schematic-viewport";
pub(crate) const ZOOM_STEP: f32 = 0.88;
pub(crate) const CAPTION_INSET: f32 = 8.0;
pub(crate) const OVERLAY_PADDING: f32 = 4.0;

/// Hosts select the active camera. Streamed terrain can also anchor gestures to a picked point.
pub(crate) trait Viewport {
    fn camera(&self) -> Option<&Camera>;
    fn camera_mut(&mut self) -> Option<&mut Camera>;
    fn preferences(&self) -> &Preferences;
    fn drag_previous(&mut self) -> &mut [f32; 2];
    fn reduced_motion(&self) -> bool;
    fn prepare_orbit(&mut self, fitting: bool);
    fn set_projection(&mut self, orthographic: bool);
    fn flight_camera(&mut self) -> Option<&mut Camera>;
    fn leave_flight(&mut self);
    fn view_menus(&mut self) -> impl IntoIterator<Item = &mut MenuState>;

    fn close_view_menus(&mut self) -> bool {
        let mut closed = false;
        for menu in self.view_menus() {
            if menu.is_open() {
                menu.close();
                closed = true;
            }
        }
        closed
    }

    fn fit_camera(&mut self, tx: &mut Tx) {
        self.prepare_orbit(true);
        let reduced = self.reduced_motion();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if reduced {
            camera.fit();
        } else {
            camera.animate_fit(tx.clock());
            motion::next_frame(tx);
        }
    }

    fn zoom_camera(&mut self, factor: f32, tx: &mut Tx) {
        self.prepare_orbit(false);
        let reduced = self.reduced_motion();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if reduced {
            camera.zoom(factor);
        } else {
            camera.animate_zoom(factor, tx.clock());
            motion::next_frame(tx);
        }
    }
}

/// Count discrete notches before applying the control's scale to continuous motion.
/// Consume momentum without stepping, but let horizontal-only events bubble.
pub(crate) fn vertical_steps(wheel: &WheelEvent, points: impl FnOnce(f32) -> f32) -> Option<f32> {
    if wheel.momentum {
        return Some(0.0);
    }
    let dy = wheel.unrouted_dy.unwrap_or(wheel.dy);
    if wheel.ticks.unwrap_or(dy) == 0.0 {
        return None;
    }
    Some(if let Some(ticks) = wheel.ticks {
        // Browsers can report several lines for a single notch (e.g. Firefox's ±3).
        if cfg!(target_arch = "wasm32") && wheel.notch && !wheel.page && ticks.fract() == 0.0 {
            ticks.signum()
        } else {
            ticks
        }
    } else if wheel.notch {
        dy.signum()
    } else {
        points(dy)
    })
}

fn flight_steps(wheel: &WheelEvent) -> f32 {
    vertical_steps(wheel, |dy| dy / 48.0).unwrap_or_default()
}

impl App {
    fn world_camera(&self) -> Option<&Camera> {
        self.camera().filter(|camera| camera.is_world())
    }

    fn start_drag(&mut self, point: [f32; 2], panning: bool) {
        *self.drag_previous() = point;
        if self.spectator {
            return;
        }
        let Some(camera) = self.world_camera() else {
            return;
        };
        let center = camera.viewport_center();
        self.drag_height = camera.focus()[1];
        if panning {
            if let Some(hit) = self.pick(point) {
                self.drag_height = hit[1];
            }
        } else if let Some(hit) = self.pick(center)
            && let Some(camera) = self.camera_mut()
        {
            camera.anchor_orbit(hit);
        }
    }

    fn pan_camera(&mut self, dx: f32, dy: f32) {
        let from = *self.drag_previous();
        let height = self.drag_height;
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if camera.is_world() {
            camera.pan_ground(from, [from[0] + dx, from[1] + dy], height);
            self.ground_pivot(height);
        } else {
            camera.pan(dx, dy);
        }
    }

    fn zoom_at(&mut self, point: [f32; 2], factor: f32) {
        let hit = self.pick(point);
        let Some(camera) = self.camera_mut() else {
            return;
        };
        let height = hit.map_or(camera.focus()[1], |hit| hit[1]);
        camera.zoom_at(factor, point, hit);
        if camera.is_world() {
            self.ground_pivot(height);
        }
    }

    /// Keeps the pivot on the terrain at the view centre, where loading and shadows are centred.
    pub(crate) fn ground_pivot(&mut self, height: f64) {
        let Some(camera) = self.world_camera() else {
            return;
        };
        let hit = self.pick(camera.viewport_center());
        if let Some(camera) = self.camera_mut() {
            camera.ground_pivot(hit, height);
        }
    }

    fn mouse_sign(&self) -> f32 {
        if self.preferences().invert_mouse {
            -1.0
        } else {
            1.0
        }
    }

    /// Rune reports wheel-up as positive, for zooming in and stepping layers up.
    pub(crate) fn scroll_sign(&self) -> i32 {
        if self.preferences().invert_scroll {
            -1
        } else {
            1
        }
    }

    pub(crate) fn drag_camera(&mut self, dx: f32, dy: f32, panning: bool) {
        let sign = self.mouse_sign();
        if panning {
            self.pan_camera(dx * sign, dy * sign);
        } else if let Some(camera) = self.camera_mut() {
            camera.orbit(dx * sign, dy * sign);
        }
    }

    /// Turn the active spectator camera by a mouse-look delta in pixels.
    pub(crate) fn look_camera(&mut self, dx: f32, dy: f32) {
        let sign = self.mouse_sign();
        if let Some(camera) = self.camera_mut() {
            camera.fly_look(dx * sign, dy * sign);
        }
    }

    pub(crate) fn wheel_camera(&mut self, wheel: &WheelEvent, tx: &mut Tx) {
        let sign = self.scroll_sign() as f32;
        if self.spectator {
            let steps = flight_steps(wheel);
            if steps != 0.0
                && let Some(camera) = self.camera_mut()
            {
                camera.adjust_speed(steps * sign);
            }
        } else if wheel.touch {
            let point = [wheel.x, wheel.y];
            match wheel.phase {
                GesturePhase::Began => self.start_drag(point, true),
                GesturePhase::Moved => {
                    self.pan_camera(wheel.dx, wheel.dy);
                    *self.drag_previous() = point;
                }
                GesturePhase::Ended => *self.drag_previous() = [0.0; 2],
            }
        } else {
            let from = if wheel.notch && !wheel.momentum && !self.reduced_motion() {
                self.camera_mut().map(Camera::begin_zoom)
            } else {
                None
            };
            self.zoom_at([wheel.x, wheel.y], Camera::wheel_factor(-wheel.dy * sign));
            if let Some(from) = from
                && let Some(camera) = self.camera_mut()
            {
                camera.animate_zoom_from(from, tx.clock());
                motion::next_frame(tx);
            }
        }
    }
}

/// Host shortcuts and text editing get first refusal before camera navigation.
pub(crate) fn key(s: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    use Action::*;
    let bound = |action| s.preferences().matches_binding(action, event, tx);
    if bound(ToggleSpectator) {
        s.toggle_flying(tx);
        return true;
    }
    if bound(Fit) {
        s.fit_camera(tx);
        return true;
    }
    if bound(ZoomIn) || bound(ZoomOut) {
        let factor = if bound(ZoomIn) {
            ZOOM_STEP
        } else {
            ZOOM_STEP.recip()
        };
        s.zoom_camera(factor, tx);
        return true;
    }
    if tx.focused().is_some_and(|key| key != VIEWPORT) {
        return false;
    }
    if bound(LayerUp) || bound(LayerDown) {
        let step = if event.mods.shift { 8 } else { 1 };
        s.step_section(if bound(LayerUp) { step } else { -step });
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if bound(PreviousFile) {
            return s.browse_step(-1, tx);
        }
        if bound(NextFile) {
            return s.browse_step(1, tx);
        }
    }
    for (action, dx, dy) in [
        (OrbitLeft, -18.0, 0.0),
        (OrbitRight, 18.0, 0.0),
        (OrbitUp, 0.0, -18.0),
        (OrbitDown, 0.0, 18.0),
    ] {
        if bound(action) {
            if let Some(camera) = s.camera_mut() {
                camera.arrow(dx, dy, event.mods.shift);
            }
            return true;
        }
    }
    false
}

pub(crate) fn stage(spectator: bool) -> El {
    let model = rune::effect(SCENE_EFFECT)
        .key(VIEWPORT)
        .label(t!("view.viewport"))
        .role("region")
        .focusable(true)
        // Rune handles Space as focused-control activation before the window's key handler.
        .on_key(App::flight_key)
        .on_physical_input(App::flight_input)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pointer_buttons([PointerButton::Middle, PointerButton::Secondary])
        .on_drag(|s: &mut App, drag, tx| {
            let now = [drag.x, drag.y];
            let pan = tx.button() == PointerButton::Middle
                || tx.button() == PointerButton::Secondary
                || tx.mods().shift;
            match drag.phase {
                Phase::Down => {
                    s.start_drag(now, pan);
                    tx.focus(VIEWPORT, false);
                }
                Phase::Move => {
                    let [x, y] = *s.drag_previous();
                    if !s.spectator {
                        s.drag_camera(now[0] - x, now[1] - y, pan);
                    } else if cfg!(target_arch = "wasm32") {
                        // Rune suppresses absolute moves while locked. Touch and refused
                        // lock requests keep sending drags instead of relative motion.
                        s.look_camera(now[0] - x, now[1] - y);
                    }
                    *s.drag_previous() = now;
                }
                Phase::Up => *s.drag_previous() = [0.0; 2],
            }
        })
        .on_magnify(|s: &mut App, event, _| {
            if s.spectator {
                return false;
            }
            s.zoom_at([event.x, event.y], (1.0 + event.delta).recip());
            true
        });
    let model = if spectator {
        #[cfg(target_arch = "wasm32")]
        let model = model.pointer_lock(|s: &mut App, [dx, dy], _| s.look_camera(dx, dy));
        #[cfg(not(target_arch = "wasm32"))]
        let model = model.on_pointer_move_local(|s: &mut App, point, tx| {
            if !s.spectator || tx.pointer_mode() != rune::PointerMode::FREE {
                return;
            }
            let now = [point.x, point.y];
            if let Some(last) = s.look_previous.replace(now) {
                s.look_camera(now[0] - last[0], now[1] - last[1]);
            }
        });
        model
    } else {
        model
    };
    col()
        .key("preview-scene")
        .w_full()
        .h_full()
        .min_h(0.0)
        // The viewport and this parent share an origin. Rail controls get first refusal.
        .on_wheel(|s: &mut App, wheel, tx| {
            s.wheel_camera(&wheel, tx);
            true
        })
        .child(model)
}

/// Keep the controls beside the scene in the event tree, so scrolling the list
/// (even at either end) never bubbles to the camera's wheel handler.
pub(crate) fn preview(
    scene: El,
    controls: El,
    rail: Option<El>,
    materials: Option<El>,
    footer: El,
) -> El {
    let mut space = col().w_full().h(0.0).grow(1.0).items_start();
    if rail.is_some() {
        space = space.pr(section::RAIL_WIDTH + RAIL_INSET);
    }
    let inset = Some(CAPTION_INSET);
    col()
        .key("preview")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(scene.children(rail))
        .child(
            controls
                .pin(inset, inset, inset, inset)
                .gap(6.0)
                .child(space.children(materials))
                .child(footer),
        )
}

pub(crate) fn thumbnail(image: &rune::Image, size: f32) -> El {
    rune::el()
        .size(size, size)
        .radius(3.0)
        .pixels_fit(image.pixels(), rune::SurfaceFit::Fill)
}

pub(crate) fn viewport_overlay(kit: &Kit) -> El {
    row()
        .center_y()
        .padding(OVERLAY_PADDING)
        .radius(6.0)
        .fill(kit.alpha(kit.c.bg_base, 0.9))
}

pub(crate) fn control_divider(kit: &Kit) -> El {
    Divider::vertical().build(kit).h(14.0).ml(4.0).mr(4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flight_notches_ignore_pixel_scale_and_respect_vertical_routing() {
        for dy in [100.0, 200.0] {
            let wheel = WheelEvent::new(0.0, dy).notch(true);
            assert_eq!(flight_steps(&wheel), 1.0);
            assert_eq!(flight_steps(&wheel.ticks(Some(-0.5))), -0.5);
        }
        let horizontal = WheelEvent::new(-200.0, 0.0).notch(true);
        assert_eq!(flight_steps(&horizontal), 0.0);
        assert_eq!(flight_steps(&horizontal.unrouted_dy(Some(-200.0))), -1.0);
    }

    #[test]
    fn continuous_flight_scroll_keeps_fractional_steps_but_not_momentum() {
        let wheel = WheelEvent::new(0.0, -12.0).precise(true);
        assert_eq!(flight_steps(&wheel), -0.25);
        assert_eq!(flight_steps(&wheel.momentum(true)), 0.0);
    }
}
