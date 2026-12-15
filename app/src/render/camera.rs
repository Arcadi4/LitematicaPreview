//! Orbit, pan, zoom, and free-flight camera. Input handling lives outside this
//! module; the camera owns no GPU state and the host compares encoded frames.

use crate::render::math::{
    self, Mat4, UP, Vec3, add3, cross3, dot3, mul3, normalize3, scale_and_add3, sub3,
};
use crate::section::LayerRange;

/// Default vertical field of view in degrees.
const DEFAULT_FOV_DEGREES: f32 = 28.0;
/// Narrowest and widest accepted vertical field of view.
const MIN_FOV_DEGREES: f32 = 5.0;
const MAX_FOV_DEGREES: f32 = 120.0;
/// Orbit sensitivity in radians per CSS pixel.
const ORBIT_SPEED: f32 = 0.008;
/// Maximum absolute pitch in radians.
const PITCH_LIMIT: f32 = 1.5;
/// Divisor for the fit margin.
const FIT_PADDING: f32 = 1.18;
/// Minimum fitted distance.
const FIT_FLOOR: f32 = 0.1;
/// Initial yaw in radians.
const DEFAULT_YAW: f32 = std::f32::consts::PI / 4.0;
/// Initial pitch in radians.
const DEFAULT_PITCH: f32 = 0.615_479_7;
/// Free-flight speed in model units (Minecraft blocks) per second, matching
/// creative flight.
const FLY_SPEED: f32 = 10.89;
/// Free-flight look sensitivity in radians per CSS pixel at a sensitivity
/// multiplier of 1, matching Minecraft's default mouse sensitivity at roughly
/// 0.15 degrees per pixel.
const FLY_LOOK_SPEED: f32 = 0.0026;
/// Narrowest and widest accepted spectator sensitivity multiplier.
const MIN_SENSITIVITY: f32 = 0.05;
const MAX_SENSITIVITY: f32 = 10.0;
/// Duration of the animated Fit command in seconds.
const FIT_DURATION: f64 = 0.3;
/// Duration of an animated zoom button or key in seconds.
const ZOOM_DURATION: f64 = 0.18;

#[derive(Clone, Copy)]
struct Pose {
    yaw: f32,
    pitch: f32,
    target: Vec3,
    distance: f32,
    fitted_distance: f32,
}

#[derive(Clone, Copy)]
struct Motion {
    from: Pose,
    to: Pose,
    start: f64,
    duration: f64,
}

/// Per-frame camera uniforms. `offset` centres the model; the grid uses zero.
/// `section` holds `[low, high, enabled, 0]` in source block layers.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameCamera {
    pub view_projection: Mat4,
    pub offset: Vec3,
    pub section: [f32; 4],
}

impl FrameCamera {
    /// Packed uniform bytes: 64 bytes of matrix, 12 bytes of offset and 4 bytes
    /// of padding before the 16-aligned section vector, 96 in total.
    pub fn encode(&self) -> [u8; 96] {
        let mut bytes = [0u8; 96];
        for (index, value) in self.view_projection.iter().enumerate() {
            bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (axis, value) in self.offset.iter().enumerate() {
            let at = 64 + axis * 4;
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (index, value) in self.section.iter().enumerate() {
            let at = 80 + index * 4;
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

/// Visibility slack in world units for the extracted planes.
const FRUSTUM_EPSILON: f32 = 1e-3;

/// Six normalized clip planes, in source space, extracted from a
/// view-projection matrix.
#[derive(Clone, Copy)]
pub(crate) struct Frustum {
    planes: [[f32; 4]; 6],
    /// Source-to-centred shift the shader applies before projecting.
    offset: Vec3,
}

impl Frustum {
    /// Gribb/Hartmann extraction for wgpu clip space (`z` in `[0, 1]`).
    fn from_view_projection(matrix: &Mat4, offset: Vec3) -> Self {
        let row = |index: usize| {
            [
                matrix[index],
                matrix[4 + index],
                matrix[8 + index],
                matrix[12 + index],
            ]
        };
        let [x, y, z, w] = [row(0), row(1), row(2), row(3)];
        let mut planes = [
            [w[0] + x[0], w[1] + x[1], w[2] + x[2], w[3] + x[3]],
            [w[0] - x[0], w[1] - x[1], w[2] - x[2], w[3] - x[3]],
            [w[0] + y[0], w[1] + y[1], w[2] + y[2], w[3] + y[3]],
            [w[0] - y[0], w[1] - y[1], w[2] - y[2], w[3] - y[3]],
            z,
            [w[0] - z[0], w[1] - z[1], w[2] - z[2], w[3] - z[3]],
        ];
        for plane in &mut planes {
            let normal = [plane[0], plane[1], plane[2]];
            let length = dot3(normal, normal).sqrt();
            if length > 0.0 {
                for value in plane.iter_mut() {
                    *value /= length;
                }
            }
        }
        Self { planes, offset }
    }

    /// `true` unless the box lies entirely outside one plane.
    pub(crate) fn intersects_aabb(&self, min: Vec3, max: Vec3) -> bool {
        let offset = self.offset;
        let min = add3(min, offset);
        let max = add3(max, offset);
        self.planes.iter().all(|plane| {
            let farthest: Vec3 = std::array::from_fn(|axis| {
                if plane[axis] >= 0.0 {
                    max[axis]
                } else {
                    min[axis]
                }
            });
            dot3([plane[0], plane[1], plane[2]], farthest) + plane[3] >= -FRUSTUM_EPSILON
        })
    }
}

/// Orbit, pan, zoom, and free-flight camera state.
///
/// The orbit view is stored as a target, a yaw/pitch direction from that target
/// to the eye, and a distance. Free flight reuses the same state: looking moves
/// the target around a fixed eye, and moving translates the target (and thus
/// the eye) through the world.
#[derive(Clone)]
pub struct Camera {
    yaw: f32,
    pitch: f32,
    distance: f32,
    fitted_distance: f32,
    target: Vec3,
    centre: Vec3,
    minimum: Vec3,
    maximum: Vec3,
    aspect: f32,
    /// Viewport height in pixels; pan scale divides by this value.
    viewport_height: f32,
    /// Vertical field of view in degrees.
    fov_degrees: f32,
    /// Spectator look multiplier applied to free-flight mouse deltas.
    look_sensitivity: f32,
    grid_visible: bool,
    /// Inclusive source block layers visible in the scene; `None` shows all.
    section: Option<LayerRange>,
    motion: Option<Motion>,
    has_model: bool,
}

impl Camera {
    pub fn new() -> Self {
        Self {
            yaw: DEFAULT_YAW,
            pitch: DEFAULT_PITCH,
            distance: 10.0,
            fitted_distance: 10.0,
            target: [0.0; 3],
            centre: [0.0; 3],
            minimum: [0.0; 3],
            maximum: [0.0; 3],
            aspect: 1.0,
            viewport_height: 1.0,
            fov_degrees: DEFAULT_FOV_DEGREES,
            look_sensitivity: 1.0,
            grid_visible: false,
            section: None,
            motion: None,
            has_model: false,
        }
    }

    /// Adopt the default orientation and fit the camera to the model bounds.
    pub fn set_model_bounds(&mut self, min: [f32; 3], max: [f32; 3]) {
        self.motion = None;
        self.centre = [
            (min[0] + max[0]) * 0.5,
            (min[1] + max[1]) * 0.5,
            (min[2] + max[2]) * 0.5,
        ];
        self.minimum = sub3(min, self.centre);
        self.maximum = sub3(max, self.centre);
        self.fit();
        self.has_model = true;
    }

    /// Updates final geometry bounds without moving the world-space eye or target.
    pub(crate) fn update_model_bounds(&mut self, min: Vec3, max: Vec3) {
        self.motion = None;
        let centre = std::array::from_fn(|axis| (min[axis] + max[axis]) * 0.5);
        self.target = add3(self.target, sub3(self.centre, centre));
        self.centre = centre;
        self.minimum = sub3(min, centre);
        self.maximum = sub3(max, centre);
        self.fitted_distance = self.fitting_distance();
        self.has_model = true;
    }

    /// The viewport size changed. Matches `syncSize`'s aspect handling: the fit
    /// is recomputed when the aspect changes, and the current zoom ratio is
    /// preserved.
    pub fn resize(&mut self, width: f32, height: f32) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        self.motion = None;
        let aspect = width / height;
        self.viewport_height = height;
        if aspect != self.aspect {
            self.aspect = aspect;
            if self.has_model {
                let ratio = self.distance / self.fitted_distance;
                self.fitted_distance = self.fitting_distance();
                self.distance = self.fitted_distance * ratio;
            }
        }
    }

    /// Apply an orbit delta in pixels.
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.motion = None;
        self.yaw = (self.yaw - dx * ORBIT_SPEED) % (std::f32::consts::PI * 2.0);
        self.pitch = (self.pitch + dy * ORBIT_SPEED).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Turn to an absolute orbit; `pitch` is clamped like [`Self::orbit`].
    pub(crate) fn set_orientation(&mut self, yaw: f32, pitch: f32) {
        self.motion = None;
        self.yaw = yaw % (std::f32::consts::PI * 2.0);
        self.pitch = pitch.clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Apply a pan delta in pixels.
    pub fn pan(&mut self, dx: f32, dy: f32) {
        if !self.has_model {
            return;
        }
        self.motion = None;
        let (right, up) = self.plane();
        let scale = 2.0 * self.distance * self.half_fov_tan() / self.viewport_height;
        self.target = scale_and_add3(self.target, right, -dx * scale);
        self.target = scale_and_add3(self.target, up, dy * scale);
    }

    /// Wheel delta, matching `onWheel`: `deltaMode` 1 (lines) scales by 16,
    /// 2 (pages) by the viewport height, 0 (pixels) uses the raw value.
    pub fn zoom_wheel(&mut self, delta_y: f32, delta_mode: u8) {
        if !self.has_model {
            return;
        }
        let unit = match delta_mode {
            1 => 16.0,
            2 => self.viewport_height,
            _ => 1.0,
        };
        let clamped = (delta_y * unit).clamp(-1200.0, 1200.0);
        self.zoom((clamped * 0.001).exp());
    }

    /// Multiplicative zoom clamped to `[fitted * 0.05, fitted * 8]`;
    /// non-finite and non-positive factors are ignored.
    pub fn zoom(&mut self, factor: f32) {
        if !self.has_model || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        self.motion = None;
        let scale = self.fitted_distance;
        // Final geometry may shrink around a deliberately preserved distant
        // view. Let zoom approach the normal range without snapping into it.
        let minimum = (scale * 0.05).min(self.distance);
        let maximum = (scale * 8.0).max(self.distance);
        self.distance = (self.distance * factor).clamp(minimum, maximum);
    }

    /// Apply an arrow-key orbit or pan delta in pixels.
    pub fn arrow(&mut self, dx: f32, dy: f32, panning: bool) {
        if !self.has_model {
            return;
        }
        if panning {
            self.pan(dx, dy);
        } else {
            self.orbit(dx, dy);
        }
    }

    /// Apply a free-flight mouse-look delta in pixels. The view turns around
    /// the current eye: the eye and distance stay fixed while the target moves.
    pub fn fly_look(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.motion = None;
        let eye = self.eye();
        let look = FLY_LOOK_SPEED * self.look_sensitivity;
        self.yaw = (self.yaw - dx * look) % (std::f32::consts::PI * 2.0);
        self.pitch = (self.pitch + dy * look).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        self.target = sub3(eye, mul3(self.basis(), self.distance));
    }

    /// Apply free-flight movement for `seconds`. `forward` and `right` are
    /// horizontal; `up` is world vertical. The combined direction is normalized
    /// so diagonal input is not faster, and the resulting world-space delta
    /// translates the eye and target together.
    pub fn fly_move(&mut self, forward: f32, right: f32, up: f32, seconds: f32) {
        if !self.has_model
            || !forward.is_finite()
            || !right.is_finite()
            || !up.is_finite()
            || !seconds.is_finite()
            || seconds <= 0.0
        {
            return;
        }
        self.motion = None;
        let forward = forward.clamp(-1.0, 1.0);
        let right = right.clamp(-1.0, 1.0);
        let up = up.clamp(-1.0, 1.0);
        let sin_yaw = self.yaw.sin();
        let cos_yaw = self.yaw.cos();
        let direction = [
            -sin_yaw * forward + cos_yaw * right,
            up,
            -cos_yaw * forward - sin_yaw * right,
        ];
        let length = dot3(direction, direction).sqrt();
        if length <= f32::EPSILON {
            return;
        }
        self.target = add3(self.target, mul3(direction, FLY_SPEED * seconds / length));
    }

    /// Reset the orientation and refit.
    pub fn fit(&mut self) {
        self.motion = None;
        self.yaw = DEFAULT_YAW;
        self.pitch = DEFAULT_PITCH;
        self.target = [0.0; 3];
        let fit = self.fitting_distance();
        self.fitted_distance = fit;
        self.distance = fit;
    }

    /// Glide to the fitted view over [`FIT_DURATION`] seconds.
    pub fn animate_fit(&mut self, now: f64) {
        let mut to = self.clone();
        to.fit();
        self.animate_to(to.pose(), now, FIT_DURATION);
    }

    /// Glide by a multiplicative zoom over [`ZOOM_DURATION`] seconds.
    pub fn animate_zoom(&mut self, factor: f32, now: f64) {
        let mut to = self.clone();
        to.zoom(factor);
        self.animate_to(to.pose(), now, ZOOM_DURATION);
    }

    /// Advance a running command. Returns true on the frame it lands as well.
    pub fn advance(&mut self, now: f64) -> bool {
        let Some(motion) = self.motion else {
            return false;
        };
        let elapsed = if motion.duration > 0.0 {
            ((now - motion.start) / motion.duration).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if elapsed >= 1.0 {
            self.motion = None;
            self.apply_pose(motion.to);
            return true;
        }
        let t = (1.0 - (1.0 - elapsed).powi(3)) as f32;
        self.apply_pose(Pose {
            yaw: lerp_angle(motion.from.yaw, motion.to.yaw, t),
            pitch: lerp(motion.from.pitch, motion.to.pitch, t),
            target: std::array::from_fn(|axis| {
                lerp(motion.from.target[axis], motion.to.target[axis], t)
            }),
            distance: lerp(motion.from.distance, motion.to.distance, t),
            fitted_distance: lerp(motion.from.fitted_distance, motion.to.fitted_distance, t),
        });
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

    fn pose(&self) -> Pose {
        Pose {
            yaw: self.yaw,
            pitch: self.pitch,
            target: self.target,
            distance: self.distance,
            fitted_distance: self.fitted_distance,
        }
    }

    fn apply_pose(&mut self, pose: Pose) {
        self.yaw = pose.yaw;
        self.pitch = pose.pitch;
        self.target = pose.target;
        self.distance = pose.distance;
        self.fitted_distance = pose.fitted_distance;
    }

    fn animate_to(&mut self, to: Pose, now: f64, duration: f64) {
        let from = self.pose();
        if from.yaw == to.yaw
            && from.pitch == to.pitch
            && from.target == to.target
            && from.distance == to.distance
            && from.fitted_distance == to.fitted_distance
        {
            self.motion = None;
            return;
        }
        self.motion = Some(Motion {
            from,
            to,
            start: now,
            duration,
        });
    }

    /// Set the vertical field of view in degrees, clamped to a usable range.
    /// The fitted distance is recomputed at the new FOV while the current zoom
    /// ratio is preserved, so framing and the manipulated view stay put.
    /// Non-finite values are ignored.
    pub fn set_fov(&mut self, degrees: f32) {
        if !degrees.is_finite() {
            return;
        }
        let degrees = degrees.clamp(MIN_FOV_DEGREES, MAX_FOV_DEGREES);
        if degrees == self.fov_degrees {
            return;
        }
        self.motion = None;
        let ratio = if self.fitted_distance > 0.0 {
            self.distance / self.fitted_distance
        } else {
            1.0
        };
        self.fov_degrees = degrees;
        if self.has_model {
            self.fitted_distance = self.fitting_distance();
            self.distance = self.fitted_distance * ratio;
        }
    }

    /// The current vertical field of view in degrees.
    pub fn fov_degrees(&self) -> f32 {
        self.fov_degrees
    }

    /// Set the spectator look multiplier applied to free-flight mouse deltas.
    /// Clamped to a usable range; non-finite values are ignored.
    pub fn set_sensitivity(&mut self, multiplier: f32) {
        if !multiplier.is_finite() {
            return;
        }
        self.look_sensitivity = multiplier.clamp(MIN_SENSITIVITY, MAX_SENSITIVITY);
    }

    /// The current spectator look multiplier.
    pub fn sensitivity(&self) -> f32 {
        self.look_sensitivity
    }

    pub fn set_grid(&mut self, visible: bool) {
        if self.grid_visible != visible {
            self.grid_visible = visible;
        }
    }

    pub fn grid_visible(&self) -> bool {
        self.grid_visible && self.section.is_none()
    }

    /// Inclusive source block layers visible in this view, if limited.
    pub(crate) fn section(&self) -> Option<LayerRange> {
        self.section
    }

    /// Limits drawing to `section`, or shows every layer for `None`.
    pub(crate) fn set_section(&mut self, section: Option<LayerRange>) {
        self.section = section;
    }

    fn section_uniform(&self) -> [f32; 4] {
        self.section.map_or([0.0; 4], |range| {
            [range.low as f32, range.high as f32, 1.0, 0.0]
        })
    }

    /// Camera uniforms; non-grid frames offset the model by `-centre`.
    /// Clipping follows the bounds at the current eye, including after final
    /// geometry bounds shrink without refitting the user-controlled view.
    pub fn frame_camera(&self, grid: bool) -> FrameCamera {
        let direction = self.basis();
        let eye = self.eye();
        let view = math::look_at(eye, self.target, UP);
        let mut nearest = self.distance;
        let mut farthest = self.distance;
        for axis in 0..3 {
            let first = (self.target[axis] - self.minimum[axis]) * direction[axis];
            let second = (self.target[axis] - self.maximum[axis]) * direction[axis];
            nearest += first.min(second);
            farthest += first.max(second);
        }
        // Outside the bounds, use their actual distance to preserve precision
        // even when the final model is tiny relative to the original source.
        // Inside, grow the near plane gradually with penetration depth; this
        // stays continuous when the eye crosses a bound.
        let near = (nearest * 0.5)
            .max((-nearest).min(self.fitted_distance) / 1000.0)
            .max(0.01);
        let projection = math::perspective(
            self.fov_degrees.to_radians(),
            self.aspect,
            near,
            (self.fitted_distance * 24.0).max(farthest * 1.1),
        );
        FrameCamera {
            view_projection: math::multiply4(&projection, &view),
            offset: if grid {
                [0.0; 3]
            } else {
                [-self.centre[0], -self.centre[1], -self.centre[2]]
            },
            section: self.section_uniform(),
        }
    }

    /// Source-space eye position, including the model centre offset.
    pub fn eye_position(&self) -> Vec3 {
        add3(self.eye(), self.centre)
    }

    /// Source-space orbit or free-flight target.
    pub fn look_target(&self) -> Vec3 {
        add3(self.target, self.centre)
    }

    /// Normalised source-space view direction.
    pub fn forward(&self) -> Vec3 {
        mul3(self.basis(), -1.0)
    }

    /// Source-space planes for culling batch bounds, which are reported in
    /// source coordinates.
    pub(crate) fn frustum(&self) -> Frustum {
        let frame = self.frame_camera(false);
        Frustum::from_view_projection(&frame.view_projection, frame.offset)
    }

    /// Tangent of half the current vertical field of view.
    fn half_fov_tan(&self) -> f32 {
        (self.fov_degrees.to_radians() * 0.5).tan()
    }

    /// The orbit direction from target to eye.
    fn basis(&self) -> Vec3 {
        let cp = self.pitch.cos();
        [cp * self.yaw.sin(), self.pitch.sin(), cp * self.yaw.cos()]
    }

    /// World-space eye position.
    fn eye(&self) -> Vec3 {
        add3(self.target, mul3(self.basis(), self.distance))
    }

    /// The camera's right and up basis vectors.
    fn plane(&self) -> (Vec3, Vec3) {
        let forward = mul3(self.basis(), -1.0);
        let right = normalize3(cross3(forward, UP));
        let up = cross3(right, forward);
        (right, up)
    }

    /// Distance that fits the bounds with `FIT_PADDING`.
    fn fitting_distance(&self) -> f32 {
        let forward = mul3(self.basis(), -1.0);
        let right = normalize3(cross3(forward, UP));
        let up = cross3(right, forward);
        let vertical = self.half_fov_tan() / FIT_PADDING;
        let horizontal = vertical * self.aspect;
        let mut fit = FIT_FLOOR;
        for corner in 0..8 {
            let x = if corner & 1 == 0 {
                self.minimum[0]
            } else {
                self.maximum[0]
            };
            let y = if corner & 2 == 0 {
                self.minimum[1]
            } else {
                self.maximum[1]
            };
            let z = if corner & 4 == 0 {
                self.minimum[2]
            } else {
                self.maximum[2]
            };
            let corner = [x, y, z];
            let depth = dot3(corner, forward);
            let across = dot3(corner, right);
            let above = dot3(corner, up);
            fit = fit.max(above.abs() / vertical - depth);
            fit = fit.max(across.abs() / horizontal - depth);
        }
        fit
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

impl Default for Camera {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_camera() -> Camera {
        let mut camera = Camera::new();
        camera.set_model_bounds([-1.0, -2.0, -3.0], [3.0, 2.0, 1.0]);
        camera
    }

    #[test]
    fn section_uniform_is_disabled_until_set_and_ordered() {
        let mut camera = Camera::new();
        assert_eq!(camera.section(), None);
        assert_eq!(camera.frame_camera(false).section, [0.0; 4]);

        camera.set_section(Some(LayerRange::new(12, 7)));
        assert_eq!(camera.section(), Some(LayerRange::new(7, 12)));
        let frame = camera.frame_camera(false);
        assert_eq!(frame.section, [7.0, 12.0, 1.0, 0.0]);
        let bytes = frame.encode();
        let mut section = [0.0f32; 4];
        for (index, value) in section.iter_mut().enumerate() {
            let at = 80 + index * 4;
            *value = f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        }
        assert_eq!(section, [7.0, 12.0, 1.0, 0.0]);

        camera.set_section(None);
        assert_eq!(camera.section(), None);
        assert_eq!(camera.frame_camera(false).section, [0.0; 4]);
    }

    fn project(camera: &Camera, point: Vec3) -> Vec3 {
        let frame = camera.frame_camera(false);
        let point = add3(point, frame.offset);
        let point = [point[0], point[1], point[2], 1.0];
        let clip: [f32; 4] = std::array::from_fn(|row| {
            (0..4)
                .map(|column| frame.view_projection[column * 4 + row] * point[column])
                .sum()
        });
        assert!(
            clip[3] > 0.0,
            "point must be in front of the camera: {clip:?}"
        );
        [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]]
    }

    fn assert_projection_eq(left: Vec3, right: Vec3) {
        for axis in 0..3 {
            assert!(
                (left[axis] - right[axis]).abs() < 1e-5,
                "{left:?} != {right:?}"
            );
        }
    }

    #[test]
    fn sectioning_hides_the_centre_grid() {
        let mut camera = Camera::new();
        assert!(!camera.grid_visible(), "the grid starts off");
        camera.set_grid(true);
        assert!(camera.grid_visible());
        camera.set_section(Some(LayerRange::new(4, 8)));
        assert!(!camera.grid_visible());
        camera.set_section(None);
        assert!(camera.grid_visible());
        camera.set_grid(false);
        assert!(!camera.grid_visible());
    }

    #[test]
    fn model_bounds_are_centred_and_fit_inside_the_view() {
        let mut camera = model_camera();
        camera.resize(800.0, 600.0);
        let centre = project(&camera, [1.0, 0.0, -1.0]);
        assert!(centre[0].abs() < 1e-5 && centre[1].abs() < 1e-5);
        for x in [-1.0, 3.0] {
            for y in [-2.0, 2.0] {
                for z in [-3.0, 1.0] {
                    let point = project(&camera, [x, y, z]);
                    assert!(point[0].abs() <= 1.0 / 1.18 + 1e-5);
                    assert!(point[1].abs() <= 1.0 / 1.18 + 1e-5);
                    assert!((0.0..1.0).contains(&point[2]));
                }
            }
        }
    }

    #[test]
    fn final_bounds_preserve_the_manipulated_world_space_view() {
        let mut camera = model_camera();
        camera.resize(800.0, 600.0);
        camera.orbit(31.0, -17.0);
        camera.pan(42.0, -23.0);
        camera.zoom(1.4);
        let points = [[1.0, 0.0, -1.0], [2.0, 1.0, 0.0], [-1.0, 2.0, 1.0]];
        let before = points.map(|point| project(&camera, point));
        camera.update_model_bounds([-0.5, -1.0, -2.0], [2.0, 1.5, 0.5]);
        for (point, before) in points.into_iter().zip(before) {
            let after = project(&camera, point);
            for axis in 0..2 {
                assert!((after[axis] - before[axis]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn shrunken_final_bounds_remain_visible_without_moving_the_view() {
        for source_width in [1_000.0, 1_000_000.0] {
            let mut camera = Camera::new();
            camera.resize(800.0, 600.0);
            camera.set_model_bounds([-0.5; 3], [source_width + 0.5, 0.5, 0.5]);
            camera.orbit(1.0, 0.0);
            camera.pan(42.0, -23.0);
            camera.zoom(1.4);
            let points: [Vec3; 8] = std::array::from_fn(|corner| {
                std::array::from_fn(|axis| if corner & (1 << axis) == 0 { -0.5 } else { 0.5 })
            });
            let before = points.map(|point| project(&camera, point));

            camera.update_model_bounds([-0.5; 3], [0.5; 3]);

            for (point, before) in points.into_iter().zip(before) {
                let after = project(&camera, point);
                for axis in 0..2 {
                    assert!((after[axis] - before[axis]).abs() < 1e-5);
                }
                assert!(
                    (0.0..1.0).contains(&after[2]),
                    "final geometry must remain inside the depth range: {after:?}"
                );
            }
            let distance = camera.distance;
            camera.zoom(0.88);
            assert!((camera.distance / distance - 0.88).abs() < 1e-5);
        }
    }

    #[test]
    fn close_up_zoom_preserves_depth_separation_inside_large_bounds() {
        let mut camera = Camera::new();
        camera.resize(800.0, 600.0);
        camera.set_model_bounds([-500.0; 3], [500.0; 3]);
        camera.zoom(0.05);
        let direction = camera.basis();
        let eye = add3(camera.target, mul3(direction, camera.distance));
        let front = project(&camera, scale_and_add3(eye, direction, -10.0));
        let back = project(&camera, scale_and_add3(eye, direction, -10.01));
        assert!((0.0..1.0).contains(&front[2]));
        assert!((0.0..1.0).contains(&back[2]));
        assert!(back[2] - front[2] > 1e-5);
    }

    #[test]
    fn zoom_clamps_to_fitted_ratio() {
        let mut camera = model_camera();
        camera.zoom(1e6);
        assert!((camera.distance - camera.fitted_distance * 8.0).abs() < 1e-4);
        camera.zoom(1e-9);
        assert!((camera.distance - camera.fitted_distance * 0.05).abs() < 1e-4);
        camera.zoom(f32::NAN);
        assert!((camera.distance - camera.fitted_distance * 0.05).abs() < 1e-4);
    }

    #[test]
    fn pitch_clamps_without_flipping_the_view() {
        let mut camera = model_camera();
        for dy in [10_000.0, -10_000.0] {
            camera.orbit(0.0, dy);
            let point = project(&camera, [2.0, 1.0, 0.0]);
            camera.orbit(0.0, dy);
            assert_projection_eq(project(&camera, [2.0, 1.0, 0.0]), point);
            let centre = project(&camera, [1.0, 0.0, -1.0]);
            assert!(centre[0].abs() < 1e-5 && centre[1].abs() < 1e-5);
        }
    }

    #[test]
    fn pan_moves_the_model_by_the_drag_pixels_on_screen() {
        let mut camera = model_camera();
        camera.resize(800.0, 600.0);
        camera.orbit(73.0, -31.0);
        let before = project(&camera, [1.0, 0.0, -1.0]);
        camera.pan(50.0, 30.0);
        let after = project(&camera, [1.0, 0.0, -1.0]);
        assert!(((after[0] - before[0]) * 400.0 - 50.0).abs() < 1e-3);
        assert!(((before[1] - after[1]) * 300.0 - 30.0).abs() < 1e-3);
        assert!((after[2] - before[2]).abs() < 1e-5);
    }

    #[test]
    fn rightward_orbit_drag_moves_the_front_of_the_model_rightward() {
        let mut camera = model_camera();
        let front = [2.0, 1.0, 0.0];
        let before = project(&camera, front);
        camera.orbit(18.0, 0.0);
        let after = project(&camera, front);
        assert!(
            after[0] > before[0],
            "rightward drag must move the front rightward"
        );
        let centre = project(&camera, [1.0, 0.0, -1.0]);
        assert!(centre[0].abs() < 1e-5 && centre[1].abs() < 1e-5);
    }

    #[test]
    fn arrow_pixels_match_the_equivalent_orbit_and_pan_drags() {
        for panning in [false, true] {
            let mut keyboard = model_camera();
            let mut pointer = model_camera();
            keyboard.resize(800.0, 600.0);
            pointer.resize(800.0, 600.0);
            keyboard.arrow(18.0, -18.0, panning);
            if panning {
                pointer.pan(18.0, -18.0);
            } else {
                pointer.orbit(18.0, -18.0);
            }
            for point in [[1.0, 0.0, -1.0], [-1.0, 2.0, 1.0], [3.0, -2.0, -3.0]] {
                assert_projection_eq(project(&keyboard, point), project(&pointer, point));
            }
        }
    }

    #[test]
    fn fit_restores_the_default_isometric_orientation() {
        let mut camera = model_camera();
        camera.resize(600.0, 600.0);
        camera.orbit(87.0, -42.0);
        camera.pan(20.0, -10.0);
        camera.zoom(2.0);
        camera.fit();
        let centre = [1.0, 0.0, -1.0];
        let projected_centre = project(&camera, centre);
        assert!(projected_centre[0].abs() < 1e-5 && projected_centre[1].abs() < 1e-5);
        let lengths: [f32; 3] = std::array::from_fn(|axis| {
            let mut point = centre;
            point[axis] += 1.0;
            let projected = project(&camera, point);
            (projected[0] - projected_centre[0]).hypot(projected[1] - projected_centre[1])
        });
        assert!(
            (lengths[0] - lengths[1]).abs() < 1e-5,
            "equal isometric axis scales: {lengths:?}"
        );
        assert!(
            (lengths[1] - lengths[2]).abs() < 1e-5,
            "equal isometric axis scales: {lengths:?}"
        );
    }

    #[test]
    fn without_a_model_the_camera_ignores_input() {
        let mut camera = Camera::new();
        camera.orbit(10.0, 10.0);
        camera.pan(10.0, 10.0);
        camera.zoom_wheel(100.0, 0);
        assert_eq!(camera.target, [0.0; 3]);
        assert_eq!(camera.distance, 10.0);
    }

    #[test]
    fn wheel_modes_share_one_scroll_unit() {
        // deltaMode 1 multiplies the raw delta by 16 before the clamp, so the
        // same physical scroll produces the same factor as mode 0 with a
        // sixteenth of the delta.
        let mut camera = model_camera();
        camera.zoom_wheel(-75.0, 0);
        let pixels = camera.distance;
        camera.set_model_bounds([-1.0, -2.0, -3.0], [3.0, 2.0, 1.0]);
        camera.zoom_wheel(-75.0 / 16.0, 1);
        assert!((camera.distance - pixels).abs() < 1e-4);
        // mode 2 scales by the viewport height.
        let mut camera = model_camera();
        camera.resize(1000.0, 1000.0);
        camera.zoom_wheel(-0.075, 2);
        camera.set_model_bounds([-1.0, -2.0, -3.0], [3.0, 2.0, 1.0]);
        camera.resize(1000.0, 1000.0);
        camera.zoom_wheel(-75.0, 0);
        assert!((camera.distance - pixels).abs() < 1e-4);
    }

    #[test]
    fn resize_recomputes_fit_and_keeps_the_ratio() {
        let mut camera = model_camera();
        camera.zoom(2.0);
        let ratio = camera.distance / camera.fitted_distance;
        camera.resize(1600.0, 1200.0);
        assert!((camera.aspect - 1600.0 / 1200.0).abs() < 1e-6);
        assert!((camera.distance / camera.fitted_distance - ratio).abs() < 1e-5);
    }

    #[test]
    fn resize_ignores_zero_sized_viewports() {
        let mut camera = model_camera();
        camera.resize(0.0, 0.0);
        assert_eq!(camera.aspect, 1.0);
    }

    fn length3(vector: Vec3) -> f32 {
        dot3(vector, vector).sqrt()
    }

    fn assert_vec_near(left: Vec3, right: Vec3) {
        for axis in 0..3 {
            assert!(
                (left[axis] - right[axis]).abs() < 1e-4,
                "{left:?} != {right:?}"
            );
        }
    }

    #[test]
    fn fly_look_turns_the_view_around_a_fixed_eye() {
        let mut camera = model_camera();
        camera.resize(800.0, 600.0);
        let eye = camera.eye();
        let centre = add3(camera.target, camera.centre);
        let forward = mul3(camera.basis(), -1.0);
        let right = normalize3(cross3(forward, UP));
        let before = project(&camera, centre);
        camera.fly_look(120.0, -80.0);
        assert_vec_near(camera.eye(), eye);
        let turned = mul3(camera.basis(), -1.0);
        assert!(dot3(turned, forward) < 0.999, "look must change direction");
        assert!(dot3(turned, right) > 0.0, "positive dx must look right");
        assert!(turned[1] > forward[1], "negative dy must look up");
        assert!((length3(sub3(camera.target, eye)) - camera.distance).abs() < 1e-4);
        let after = project(&camera, centre);
        assert!(
            after[0] < -0.05 && after[1] < -0.05,
            "the old centre must move left and down on screen: {before:?} -> {after:?}"
        );
    }

    #[test]
    fn fly_move_translates_the_eye_and_target_together() {
        let mut camera = model_camera();
        camera.resize(800.0, 600.0);
        camera.yaw = 0.0;
        camera.pitch = 0.4;
        let target = camera.target;
        let eye = camera.eye();
        camera.fly_move(1.0, 0.0, 0.0, 0.5);
        let moved = sub3(camera.target, target);
        assert_vec_near(sub3(camera.eye(), eye), moved);
        assert!(moved[0].abs() < 1e-5, "forward stays horizontal: {moved:?}");
        assert!(moved[1].abs() < 1e-5, "forward stays horizontal: {moved:?}");
        assert!(
            (moved[2] + FLY_SPEED * 0.5).abs() < 1e-4,
            "forward at yaw zero must face -Z: {moved:?}"
        );
    }

    #[test]
    fn fly_move_strafes_right_and_rises_on_world_up() {
        let mut camera = model_camera();
        camera.yaw = 0.0;
        let target = camera.target;
        camera.fly_move(0.0, 1.0, 0.0, 1.0);
        assert_vec_near(sub3(camera.target, target), [FLY_SPEED, 0.0, 0.0]);
        let target = camera.target;
        camera.fly_move(0.0, 0.0, 1.0, 1.0);
        assert_vec_near(sub3(camera.target, target), [0.0, FLY_SPEED, 0.0]);
    }

    #[test]
    fn fly_move_normalizes_combined_axes() {
        let mut camera = model_camera();
        camera.yaw = 0.0;
        let target = camera.target;
        camera.fly_move(1.0, 1.0, 0.0, 1.0);
        assert!((length3(sub3(camera.target, target)) - FLY_SPEED).abs() < 1e-4);
        let target = camera.target;
        camera.fly_move(1.0, 0.0, 1.0, 1.0);
        assert!((length3(sub3(camera.target, target)) - FLY_SPEED).abs() < 1e-4);
        let target = camera.target;
        camera.fly_move(1.0, 1.0, 1.0, 1.0);
        assert!((length3(sub3(camera.target, target)) - FLY_SPEED).abs() < 1e-4);
    }

    #[test]
    fn fly_move_scales_with_time_and_ignores_invalid_input() {
        let mut camera = model_camera();
        camera.yaw = 0.0;
        let target = camera.target;
        camera.fly_move(1.0, 0.0, 0.0, 0.25);
        assert!(
            (camera.target[2] - target[2] + FLY_SPEED * 0.25).abs() < 1e-4,
            "movement must scale with elapsed seconds"
        );
        for seconds in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let target = camera.target;
            camera.fly_move(1.0, 1.0, 1.0, seconds);
            assert_eq!(camera.target, target, "seconds {seconds} must be ignored");
        }
        for (forward, right, up) in [
            (f32::NAN, 0.0, 0.0),
            (0.0, f32::INFINITY, 0.0),
            (0.0, 0.0, f32::NEG_INFINITY),
        ] {
            let target = camera.target;
            camera.fly_move(forward, right, up, 1.0);
            assert_eq!(camera.target, target, "non-finite axes must be ignored");
        }
        let mut empty = Camera::new();
        empty.fly_move(1.0, 1.0, 1.0, 1.0);
        assert_eq!(empty.target, [0.0; 3]);
    }

    #[test]
    fn fly_look_clamps_pitch_without_moving_the_eye() {
        let mut camera = model_camera();
        let eye = camera.eye();
        camera.fly_look(0.0, 100_000.0);
        assert!((camera.pitch - PITCH_LIMIT).abs() < 1e-6);
        assert_vec_near(camera.eye(), eye);
        camera.fly_look(0.0, 1.0);
        assert!((camera.pitch - PITCH_LIMIT).abs() < 1e-6);
        assert_vec_near(camera.eye(), eye);
        let target = camera.target;
        camera.fly_look(f32::NAN, 0.0);
        assert_eq!(camera.target, target, "non-finite look must be ignored");
    }

    fn assert_pose_eq(left: Pose, right: Pose) {
        assert_eq!(left.yaw, right.yaw);
        assert_eq!(left.pitch, right.pitch);
        assert_eq!(left.target, right.target);
        assert_eq!(left.distance, right.distance);
        assert_eq!(left.fitted_distance, right.fitted_distance);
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
    fn frustum_contains_a_box_in_front_of_the_camera() {
        let camera = model_camera();
        let frustum = camera.frustum();
        assert!(
            frustum.intersects_aabb([-0.25; 3], [0.25; 3]),
            "a box at the orbit target must be visible"
        );
        let target = camera.look_target();
        let min = [target[0] - 0.5, target[1] - 0.5, target[2] - 0.5];
        let max = [target[0] + 0.5, target[1] + 0.5, target[2] + 0.5];
        assert!(frustum.intersects_aabb(min, max));
    }

    #[test]
    fn frustum_intersects_far_from_the_origin() {
        let mut camera = model_camera();
        let base = [15_000_000.0, 70.0, 15_000_000.0];
        camera.set_model_bounds(base, add3(base, [2.0; 3]));
        let target = camera.look_target();
        assert!(
            camera
                .frustum()
                .intersects_aabb(add3(target, [-0.5; 3]), add3(target, [0.5; 3]))
        );
    }

    #[test]
    fn frustum_rejects_a_box_behind_the_eye() {
        let camera = model_camera();
        let centre = add3(camera.eye_position(), mul3(camera.forward(), -5.0));
        let min = [centre[0] - 0.5, centre[1] - 0.5, centre[2] - 0.5];
        let max = [centre[0] + 0.5, centre[1] + 0.5, centre[2] + 0.5];
        assert!(!camera.frustum().intersects_aabb(min, max));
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
