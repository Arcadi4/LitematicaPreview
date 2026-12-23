//! The island on the World Previews page: a camera that circles it, and a sun to grab.

use std::f32::consts::{PI, TAU};

use rune::{Drag, Phase};

use crate::preferences::WorldSettings;
use crate::render::camera::Camera;
use crate::render::daylight::{DaylightFrame, DaylightView};
use crate::render::math::{Vec3, add3, mul3};
use crate::render::sun;

/// Blocks from the island's centre to the sun.
const ORBIT: f32 = 54.0;
/// Blocks the view spans vertically at the island.
const SPAN: f32 = 122.0;
/// Blocks the view centre sits above the island's, leaving room for the sun at noon.
const LIFT: f32 = 7.0;
const FOV: f32 = 38.0;
const HOME: [f32; 2] = [0.62, 0.27];
const MIN_PITCH: f32 = 0.1;
const MAX_PITCH: f32 = 1.25;
/// Points around the sun that still grab it.
const GRAB: f32 = 34.0;
/// Radians per dragged point.
const TURN: [f32; 2] = [0.008, 0.006];
/// Seconds without input before the island drifts.
const REST: f32 = 2.5;

const FIRST: f32 = WorldSettings::MIN_SUN_MINUTE as f32;
const LAST: f32 = WorldSettings::MAX_SUN_MINUTE as f32;

#[derive(Clone, Copy, PartialEq)]
enum Gesture {
    None,
    /// Keeps the pointer where it took hold of the sun.
    Sun([f32; 2]),
    /// The last pointer position.
    Turn([f32; 2]),
}

pub(crate) struct Diorama {
    camera: Camera,
    centre: Vec3,
    size: [f32; 2],
    view: [f32; 2],
    /// Radians per second left over from a turn.
    spin: [f32; 2],
    /// The time on show, which glides to the chosen one.
    minute: f32,
    gesture: Gesture,
    /// Whether the view is gliding back to [`HOME`].
    returning: bool,
    inside: bool,
    hot: bool,
    glow: f32,
    clock: f32,
    rest: f32,
}

impl Diorama {
    pub(crate) fn new(minute: u32) -> Self {
        let mut diorama = Self {
            camera: Camera::new(),
            centre: [0.0; 3],
            size: [630.0, 400.0],
            view: HOME,
            spin: [0.0; 2],
            minute: minute as f32,
            gesture: Gesture::None,
            returning: false,
            inside: false,
            hot: false,
            glow: 0.0,
            clock: 0.0,
            rest: 0.0,
        };
        diorama.frame_island();
        diorama
    }

    pub(crate) fn camera(&self) -> &Camera {
        &self.camera
    }

    pub(crate) fn minute(&self) -> f32 {
        self.minute
    }

    pub(crate) fn holding(&self) -> bool {
        self.gesture != Gesture::None
    }

    pub(crate) fn place(&mut self, centre: Vec3) {
        if self.centre != centre {
            self.centre = centre;
            self.frame_island();
        }
    }

    pub(crate) fn resize(&mut self, size: [f32; 2]) {
        if self.size != size && size[0] >= 1.0 && size[1] >= 1.0 {
            self.size = size;
            self.frame_island();
        }
    }

    fn frame_island(&mut self) {
        let focus = add3(self.centre, [0.0, LIFT, 0.0]);
        self.camera.set_fov(FOV);
        self.camera.resize(self.size[0], self.size[1]);
        // The orbit is wider than a tall picture.
        let span = SPAN * (1.3 * self.size[1] / self.size[0]).max(1.0);
        self.camera.set_island(focus, 72.0, span, MIN_PITCH);
        self.camera.set_orientation(self.view[0], self.view[1]);
    }

    fn project(&self, minute: f32) -> [f32; 2] {
        let sun = add3(self.centre, mul3(sun::direction(minute), ORBIT));
        let [x, y] = self.camera.project(sun);
        [
            (x * 0.5 + 0.5) * self.size[0],
            (0.5 - y * 0.5) * self.size[1],
        ]
    }

    /// Where the sun appears, in points from the picture's top left.
    pub(crate) fn sun(&self) -> [f32; 2] {
        self.project(self.minute)
    }

    fn reaches_sun(&self, [x, y]: [f32; 2]) -> bool {
        let [sx, sy] = self.sun();
        (x - sx).hypot(y - sy) <= GRAB
    }

    /// The minute whose sun appears nearest to `point`. Where the path crosses itself on
    /// screen, the side the sun is already on wins.
    fn nearest(&self, point: [f32; 2]) -> f32 {
        const STAY: f32 = 0.08;
        let cost = |minute: f32| {
            let [x, y] = self.project(minute);
            (x - point[0]).hypot(y - point[1]) + (minute - self.minute).abs() * STAY
        };
        let best = |from: f32, to: f32, step: f32| {
            let count = ((to - from) / step) as u32;
            (0..=count)
                .map(|i| from + i as f32 * step)
                .min_by(|a, b| cost(*a).total_cmp(&cost(*b)))
                .unwrap_or(from)
        };
        let near = best(FIRST, LAST, 10.0);
        best((near - 10.0).max(FIRST), (near + 10.0).min(LAST), 1.0)
    }

    pub(crate) fn hover(&mut self, point: [f32; 2]) {
        self.inside = true;
        self.hot = self.reaches_sun(point);
    }

    pub(crate) fn leave(&mut self) {
        self.inside = false;
        self.hot = false;
    }

    /// Follows a drag from the `chosen` time, and returns the time it chooses while it holds
    /// the sun. A cancelled drag returns the time it started from.
    pub(crate) fn drag(&mut self, drag: &mut Drag, chosen: u32) -> Option<f32> {
        self.resize([drag.w, drag.h]);
        self.rest = 0.0;
        let point = [drag.x, drag.y];
        match (drag.phase, self.gesture) {
            (Phase::Down, _) => {
                self.spin = [0.0; 2];
                drag.data = chosen as f32;
                self.gesture = if self.reaches_sun(point) {
                    let sun = self.sun();
                    Gesture::Sun([sun[0] - point[0], sun[1] - point[1]])
                } else {
                    self.returning = drag.clicks == 2;
                    Gesture::Turn(point)
                };
                None
            }
            (Phase::Move, Gesture::Sun(hold)) => {
                self.minute = self.nearest([point[0] + hold[0], point[1] + hold[1]]);
                Some(self.minute)
            }
            (Phase::Move, Gesture::Turn(last)) => {
                self.returning &= last == point;
                let turn = [
                    (last[0] - point[0]) * TURN[0],
                    (point[1] - last[1]) * TURN[1],
                ];
                self.turn(turn);
                for (spin, turn) in self.spin.iter_mut().zip(turn) {
                    *spin += (turn * 60.0 - *spin) * 0.35;
                }
                self.gesture = Gesture::Turn(point);
                None
            }
            (Phase::Up, gesture) => {
                self.gesture = Gesture::None;
                (drag.cancelled() && matches!(gesture, Gesture::Sun(_))).then_some(drag.data)
            }
            (Phase::Move, Gesture::None) => None,
        }
    }

    fn turn(&mut self, [yaw, pitch]: [f32; 2]) {
        self.view[0] += yaw;
        self.view[1] = (self.view[1] + pitch).clamp(MIN_PITCH, MAX_PITCH);
        self.camera.set_orientation(self.view[0], self.view[1]);
    }

    /// Moves on by `dt` seconds toward `minute`, and returns whether more frames are due.
    pub(crate) fn advance(&mut self, dt: f32, minute: u32, reduced_motion: bool) -> bool {
        let ease = |rate: f32| {
            if reduced_motion {
                1.0
            } else {
                -(-rate * dt).exp_m1()
            }
        };
        let holding_sun = matches!(self.gesture, Gesture::Sun(_));
        if !holding_sun {
            self.minute += (minute as f32 - self.minute) * ease(7.0);
            if (minute as f32 - self.minute).abs() < 0.1 {
                self.minute = minute as f32;
            }
        }
        let glow = if self.hot || holding_sun { 1.0 } else { 0.0 };
        self.glow += (glow - self.glow) * ease(11.0);

        let mut turn = [0.0; 2];
        if reduced_motion {
            self.spin = [0.0; 2];
        } else {
            self.clock += dt;
            self.rest += dt;
            if self.gesture == Gesture::None {
                turn = self.spin.map(|spin| spin * dt);
                if !self.inside {
                    turn[0] += 0.05 * dt * ((self.rest - REST) * 0.5).clamp(0.0, 1.0);
                }
            }
            // A pointer that stops before it lets go leaves no spin.
            let friction = if self.gesture == Gesture::None {
                3.2
            } else {
                14.0
            };
            for spin in &mut self.spin {
                *spin *= (-friction * dt).exp();
            }
        }
        if self.returning && self.gesture == Gesture::None {
            let yaw = (HOME[0] - self.view[0] + PI).rem_euclid(TAU) - PI;
            let away = [yaw, HOME[1] - self.view[1]];
            turn = away.map(|away| away * ease(7.0));
            self.returning = away.iter().any(|away| away.abs() > 0.002);
        }
        self.turn(turn);
        !reduced_motion || self.returning || (self.glow - glow).abs() > 0.01
    }

    /// `corner` is the radius of the picture's corners in points.
    pub(crate) fn daylight(&self, size: (u32, u32), scale: f32, corner: f32) -> DaylightFrame {
        DaylightFrame::new(
            &self.camera,
            &DaylightView {
                centre: self.centre,
                orbit: ORBIT,
                minute: self.minute,
                first: FIRST,
                last: LAST,
                clock: self.clock,
                glow: self.glow,
                size: [size.0 as f32, size.1 as f32],
                scale,
                corner,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_time_follows_the_sun_from_every_side() {
        for yaw in [0.0, 0.62, 1.9, 3.1, 4.6] {
            let mut diorama = Diorama::new(12 * 60);
            diorama.view = [yaw, 0.4];
            diorama.turn([0.0; 2]);
            // Small steps, as a pointer takes them, starting where the sun is.
            for minute in (720..=1020).chain((420..=1020).rev()).step_by(6) {
                let target = diorama.project(minute as f32);
                diorama.minute = diorama.nearest(target);
                let [x, y] = diorama.sun();
                let miss = (x - target[0]).hypot(y - target[1]);
                assert!(miss < 6.0, "yaw {yaw}, minute {minute}: {miss} points off");
            }
        }
    }

    #[test]
    fn a_chosen_time_is_reached_and_a_spin_dies_out() {
        let mut diorama = Diorama::new(870);
        diorama.spin = [4.0, 0.0];
        diorama.inside = true;
        for _ in 0..240 {
            diorama.advance(1.0 / 60.0, 480, false);
        }
        assert_eq!(diorama.minute(), 480.0);
        let view = diorama.view;
        diorama.advance(1.0 / 60.0, 480, false);
        assert!((diorama.view[0] - view[0]).abs() < 1e-4);
    }

    #[test]
    fn reduced_motion_jumps_to_the_time_and_then_rests() {
        let mut diorama = Diorama::new(870);
        assert!(!diorama.advance(1.0 / 60.0, 480, true));
        assert_eq!(diorama.minute(), 480.0);
        assert_eq!(diorama.view, HOME);
    }

    #[test]
    fn the_sun_is_drawn_where_the_pointer_can_take_it() {
        use crate::render::context::{LiveScene, request_headless_device};
        use crate::world::terrain::tests::animated_frame;

        let Ok((device, queue, _)) = request_headless_device() else {
            eprintln!("No headless adapter for the sun test");
            return;
        };
        let mut scene = LiveScene::new(&device, &queue);
        for (minute, yaw) in [(450, 0.62), (720, 2.4), (960, 4.0)] {
            let mut diorama = Diorama::new(minute);
            diorama.place([800.0, 70.0, -400.0]);
            diorama.resize([128.0, 128.0]);
            diorama.view = [yaw, 0.4];
            diorama.turn([0.0; 2]);
            scene.set_daylight(diorama.daylight((128, 128), 1.0, 8.0));
            let image = animated_frame(&device, &queue, &mut scene, diorama.camera(), 0.0);
            // Only the sun is yellow: bright in red and green, short of blue.
            let yellow = |[x, y]: [f32; 2]| {
                let at = (y as usize * 128 + x as usize) * 4;
                let [r, g, b, _] = image.rgba().as_chunks::<4>().0[at / 4];
                r > 220 && g > 170 && r > b.saturating_add(20)
            };
            let sun = diorama.sun();
            assert!(yellow(sun), "no sun at {sun:?}, {minute}, yaw {yaw}");
            assert!(!yellow([sun[0], 127.0]));
        }
    }
}
