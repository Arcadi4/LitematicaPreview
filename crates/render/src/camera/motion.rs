use super::{Camera, Point};

const GLIDE: rune::Easing = rune::Easing::cubic(0.22, 1.0, 0.36, 1.0);
const FIT_DURATION: f64 = 0.4;
const ZOOM_DURATION: f64 = 0.25;

#[derive(Clone, Copy, PartialEq)]
pub struct Pose {
    yaw: f32,
    pitch: f32,
    target: Point,
    distance: f32,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Command {
    Fit,
    Zoom,
    Preset,
}

#[derive(Clone, Copy)]
pub(super) struct Motion {
    from: Pose,
    to: Pose,
    start: f64,
    command: Command,
    progress: f32,
}

impl Pose {
    pub(super) fn resized_distance(self, camera: &Camera, old_aspect: f32) -> f32 {
        // Orbiting changes the projected bounds without changing the zoom.
        let old = camera.fit_at(self.yaw, self.pitch, old_aspect);
        let new = camera.fit_at(self.yaw, self.pitch, camera.aspect);
        if old == new {
            self.distance
        } else {
            new * (self.distance / old)
        }
    }
}

impl Motion {
    pub(super) fn resize(&mut self, camera: &Camera, old_aspect: f32) -> f32 {
        // Resize the endpoints independently and sample the same instant of the glide.
        if !camera.is_world() {
            self.from.distance = self.from.resized_distance(camera, old_aspect);
            self.to.distance = self.to.resized_distance(camera, old_aspect);
        } else if self.command == Command::Fit {
            self.to.distance = camera.fitting_distance();
        }
        self.distance()
    }

    fn distance(&self) -> f32 {
        self.from.distance * (self.to.distance / self.from.distance).powf(self.progress)
    }

    /// How far the target has moved. A zoom keeps it in step with the distance, which holds the
    /// point under the pointer still.
    fn travel(&self) -> f32 {
        let zoom = (self.to.distance / self.from.distance).ln();
        if self.command == Command::Zoom && zoom != 0.0 {
            (zoom * self.progress).exp_m1() / zoom.exp_m1()
        } else {
            self.progress
        }
    }
}

impl Camera {
    /// Glide to the fitted view over [`FIT_DURATION`] seconds.
    pub fn animate_fit(&mut self, now: f64) {
        let from = self.pose();
        self.fit();
        self.animate_from(from, now, Command::Fit);
    }

    /// Glide by a multiplicative zoom over [`ZOOM_DURATION`] seconds.
    pub fn animate_zoom(&mut self, factor: f32, now: f64) {
        let from = self.begin_zoom();
        self.zoom(factor);
        self.animate_zoom_from(from, now);
    }

    /// Save the displayed pose and apply the destination before picking a zoom anchor.
    pub fn begin_zoom(&mut self) -> Pose {
        let from = self.pose();
        if let Some(motion) = self.motion
            && matches!(motion.command, Command::Zoom | Command::Preset)
        {
            self.apply_pose(motion.to);
        }
        from
    }

    /// Glide from the saved pose to the zoomed and grounded view.
    pub fn animate_zoom_from(&mut self, from: Pose, now: f64) {
        self.animate_from(from, now, Command::Zoom);
    }

    /// Advance a running command. Returns true on the frame it lands as well.
    pub fn advance(&mut self, now: f64) -> bool {
        let Some(motion) = &mut self.motion else {
            return false;
        };
        let duration = match motion.command {
            Command::Fit | Command::Preset => FIT_DURATION,
            Command::Zoom => ZOOM_DURATION,
        };
        let elapsed = ((now - motion.start) / duration).clamp(0.0, 1.0);
        if elapsed >= 1.0 {
            self.settle_motion();
            return true;
        }
        let t = GLIDE.eval(elapsed as f32);
        motion.progress = t;
        let travel = f64::from(motion.travel());
        let pose = Pose {
            yaw: lerp_angle(motion.from.yaw, motion.to.yaw, t),
            pitch: lerp(motion.from.pitch, motion.to.pitch, t),
            target: std::array::from_fn(|axis| {
                let start = motion.from.target[axis];
                start + (motion.to.target[axis] - start) * travel
            }),
            distance: motion.distance(),
        };
        self.apply_pose(pose);
        true
    }

    pub fn is_animating(&self) -> bool {
        self.motion.is_some()
    }

    /// Land a running command at its destination, for a tab that loses focus.
    pub fn settle_motion(&mut self) {
        if let Some(motion) = self.motion.take() {
            self.apply_pose(motion.to);
        }
    }

    pub(super) fn pose(&self) -> Pose {
        Pose {
            yaw: self.yaw,
            pitch: self.pitch,
            target: self.target,
            distance: self.distance,
        }
    }

    fn apply_pose(&mut self, pose: Pose) {
        self.yaw = pose.yaw;
        self.pitch = pose.pitch;
        self.target = pose.target;
        self.distance = pose.distance;
    }

    pub(super) fn animate_from(&mut self, from: Pose, now: f64, command: Command) {
        let to = self.pose();
        if from == to {
            self.motion = None;
            return;
        }
        self.apply_pose(from);
        self.motion = Some(Motion {
            from,
            to,
            start: now,
            command,
            progress: 0.0,
        });
    }
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

fn lerp_angle(from: f32, to: f32, t: f32) -> f32 {
    let turn = std::f32::consts::TAU;
    let mut delta = (to - from).rem_euclid(turn);
    if delta > std::f32::consts::PI {
        delta -= turn;
    }
    from + delta * t
}

#[cfg(test)]
mod tests {
    use super::super::{
        Preset, offset,
        tests::{assert_vec_near, model_camera},
    };
    use super::*;

    fn assert_pose_eq(left: Pose, right: Pose) {
        assert_eq!(left.yaw, right.yaw);
        assert_eq!(left.pitch, right.pitch);
        assert_eq!(left.target, right.target);
        assert_eq!(left.distance, right.distance);
    }

    #[test]
    fn repeated_zoom_commands_accumulate_and_reverse_before_landing() {
        let mut camera = model_camera();
        let initial = camera.distance;
        camera.animate_zoom(0.5, 0.0);
        camera.advance(ZOOM_DURATION * 0.5);
        camera.animate_zoom(0.5, ZOOM_DURATION * 0.5);
        camera.settle_motion();
        assert!((camera.distance / initial - 0.25).abs() < 1e-6);
        camera.animate_zoom(2.0, 1.0);
        camera.animate_zoom(2.0, 1.0);
        camera.settle_motion();
        assert!((camera.distance - initial).abs() < 1e-5);
    }

    #[test]
    fn zoom_holds_the_point_under_the_pointer_throughout_the_glide() {
        for orthographic in [false, true] {
            let mut camera = model_camera();
            camera.resize(800.0, 600.0);
            camera.set_orthographic(orthographic);
            let pointer = [700.0, 450.0];
            let (start, direction) = camera.ray(pointer);
            let hit = offset(start, direction, camera.distance);
            let point = hit.map(|x| x as f32);
            let expected = camera.project(point);
            // The second notch arrives while the first still glides.
            for (factor, now) in [(0.7, 0.0), (0.5, 0.1)] {
                let from = camera.begin_zoom();
                camera.zoom_at(factor, pointer, Some(hit));
                camera.animate_zoom_from(from, now);
                for step in [0.02, 0.05, 0.1] {
                    assert!(camera.advance(now + step));
                    assert!(camera.is_animating());
                    let shown = camera.project(point);
                    for axis in 0..2 {
                        assert!(
                            (shown[axis] - expected[axis]).abs() < 1e-3,
                            "{orthographic} {step}: {shown:?} instead of {expected:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn what_a_load_finds_out_does_not_cancel_a_zoom() {
        let mut camera = model_camera();
        let mut expected = camera.clone();
        expected.zoom(0.5);
        camera.animate_zoom(0.5, 0.0);
        camera.update_model_bounds([-4.0; 3], [4.0; 3]);
        camera.advance(ZOOM_DURATION);
        assert_pose_eq(camera.pose(), expected.pose());

        camera.set_world([0.0, 64.0, 0.0], 384.0, true);
        let distance = camera.distance;
        camera.animate_zoom(0.5, 0.0);
        camera.set_home_height(80.0, true);
        camera.advance(ZOOM_DURATION);
        assert_eq!(camera.target[1], 80.0);
        assert!((camera.distance / distance - 0.5).abs() < 1e-5);
    }

    #[test]
    fn fit_command_glides_to_the_fitted_view() {
        let mut camera = model_camera();
        camera.orbit(180.0, -40.0);
        let start = camera.pose();
        camera.animate_fit(0.0);
        assert!(camera.is_animating());
        assert_pose_eq(camera.pose(), start);

        assert!(camera.advance(FIT_DURATION * 0.5));
        let mid = camera.pose();
        assert!(mid.yaw != start.yaw || mid.distance != start.distance);

        let mut fitted = camera.clone();
        fitted.fit();

        assert!(camera.advance(FIT_DURATION + 0.01));
        assert!(!camera.is_animating());
        assert_pose_eq(camera.pose(), fitted.pose());
        assert!(!camera.advance(FIT_DURATION + 1.0));
    }

    #[test]
    fn presets_take_the_short_arc_and_land_at_the_instant_view() {
        for preset in [Preset::Top, Preset::Front, Preset::Isometric] {
            let mut camera = model_camera();
            camera.resize(800.0, 600.0);
            camera.set_orientation(std::f32::consts::TAU - 0.3, 0.4);
            camera.zoom(0.6);
            camera.pan(20.0, 10.0);
            let start = camera.pose();
            let mut instant = camera.clone();
            instant.preset(preset);

            camera.animate_preset(preset, 0.0);
            assert!(!camera.is_orthographic());
            assert_pose_eq(camera.pose(), start);
            assert!(camera.advance(FIT_DURATION * 0.25));
            assert!(camera.yaw > start.yaw && camera.yaw < start.yaw + 1.1);
            assert_eq!(camera.distance, start.distance);
            assert_eq!(camera.target, start.target);
            assert!(camera.advance(FIT_DURATION));
            assert_eq!(camera.frame_camera(false), instant.frame_camera(false));
        }
    }

    #[test]
    fn switching_projection_during_a_turn_still_reaches_the_chosen_angle() {
        let mut camera = model_camera();
        camera.set_orthographic(true);
        camera.animate_preset(Preset::Front, 0.0);
        assert!(camera.is_orthographic());
        camera.advance(FIT_DURATION * 0.5);
        camera.set_orthographic(false);
        camera.advance(FIT_DURATION);
        assert_vec_near(camera.forward(), [0.0, 0.0, -1.0]);
        assert!(!camera.is_orthographic());
    }

    #[test]
    fn zoom_during_a_preset_keeps_the_destination_until_dragged() {
        let mut camera = model_camera();
        let mut expected = camera.clone();
        expected.preset(Preset::Top);
        expected.zoom(0.88);
        let midway = FIT_DURATION * 0.5;
        camera.animate_preset(Preset::Top, 0.0);
        camera.advance(midway);
        let shown = camera.pose();
        camera.animate_zoom(0.88, midway);
        assert_pose_eq(camera.pose(), shown);

        let mut dragged = camera.clone();
        dragged.advance(midway + ZOOM_DURATION * 0.5);
        dragged.orbit(20.0, -10.0);
        let released = dragged.pose();
        assert!(!dragged.advance(1.0));
        assert_pose_eq(dragged.pose(), released);

        camera.advance(1.0);
        assert_pose_eq(camera.pose(), expected.pose());
    }

    #[test]
    fn a_new_preset_and_then_a_drag_interrupt_the_presented_rotation() {
        let mut camera = model_camera();
        camera.animate_preset(Preset::Top, 0.0);
        camera.advance(0.1);
        let mid = camera.pose();
        camera.animate_preset(Preset::Front, 0.1);
        assert_pose_eq(camera.pose(), mid);
        camera.advance(0.15);
        assert!(camera.pitch < mid.pitch);
        camera.orbit(20.0, 0.0);
        let dragged = camera.pose();
        assert!(!camera.advance(1.0));
        assert_pose_eq(camera.pose(), dragged);
    }

    #[test]
    fn repeated_resizes_retarget_commands_without_restarting_them() {
        for command in [Command::Fit, Command::Zoom, Command::Preset] {
            let mut camera = Camera::new();
            camera.resize(900.0, 600.0);
            camera.set_model_bounds([0.0; 3], [64.0, 100.0, 8.0]);
            camera.preset(if command == Command::Preset {
                Preset::Front
            } else {
                Preset::Top
            });
            camera.zoom(0.7);
            camera.pan(30.0, -12.0);
            let mut instant = camera.clone();
            let duration = match command {
                Command::Fit => {
                    instant.fit();
                    camera.animate_fit(0.0);
                    FIT_DURATION
                }
                Command::Zoom => {
                    instant.zoom(0.8);
                    camera.animate_zoom(0.8, 0.0);
                    ZOOM_DURATION
                }
                Command::Preset => {
                    instant.preset(Preset::Top);
                    camera.animate_preset(Preset::Top, 0.0);
                    FIT_DURATION
                }
            };
            for (now, width) in [(0.04, 750.0), (0.08, 600.0), (0.12, 420.0)] {
                assert!(camera.advance(now));
                camera.resize(width, 600.0);
                instant.resize(width, 600.0);
                assert!(camera.is_animating());
            }
            assert!(camera.advance(duration));
            assert!(!camera.is_animating());
            assert_pose_eq(camera.pose(), instant.pose());
        }
    }

    #[test]
    fn zoom_command_lands_at_the_instant_zoom_distance() {
        let mut animated = model_camera();
        let mut instant = model_camera();
        animated.animate_zoom(0.88, 1.0);
        instant.zoom(0.88);
        assert!(animated.advance(1.0 + ZOOM_DURATION + 0.01));
        assert!(!animated.is_animating());
        assert_eq!(animated.pose().distance, instant.pose().distance);
        assert!(!animated.advance(2.0));
    }

    #[test]
    fn direct_input_cancels_and_settles_a_running_command() {
        let mut camera = model_camera();
        camera.animate_zoom(0.5, 0.0);
        camera.orbit(10.0, 0.0);
        let pose = camera.pose();
        assert!(!camera.is_animating());
        assert!(!camera.advance(1.0));
        assert_pose_eq(camera.pose(), pose);

        let mut settled = camera.clone();
        settled.animate_zoom(0.5, 0.0);
        settled.settle_motion();
        let mut instant = camera.clone();
        instant.zoom(0.5);
        assert!(!settled.is_animating());
        assert_pose_eq(settled.pose(), instant.pose());
    }
}
