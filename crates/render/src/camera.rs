//! Orbit, pan, zoom, and free-flight camera. Input handling lives outside this
//! module; the camera owns no GPU state and the host compares encoded frames.

use crate::math::{self, Mat4, Vec3, add3, cross3, dot3, mul3, normalize3, sub3};
use litematica_viewer::{HiddenLiquids, LayerRange};

mod navigation;
pub use navigation::Preset;
use navigation::{Flight, World};
type Point = [f64; 3];

fn offset(point: Point, direction: Vec3, distance: f32) -> Point {
    std::array::from_fn(|i| point[i] + f64::from(direction[i]) * f64::from(distance))
}

fn relative(point: Point, origin: Vec3) -> Vec3 {
    std::array::from_fn(|i| (point[i] - f64::from(origin[i])) as f32)
}

/// Default vertical field of view in degrees.
const DEFAULT_FOV_DEGREES: f32 = 28.0;
/// Narrowest and widest accepted vertical field of view.
const MIN_FOV_DEGREES: f32 = 5.0;
const MAX_FOV_DEGREES: f32 = 120.0;
/// Orbit sensitivity in radians per CSS pixel.
const ORBIT_SPEED: f32 = 0.008;
/// Maximum absolute pitch in radians.
const PITCH_LIMIT: f32 = std::f32::consts::FRAC_PI_2;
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
/// Duration of Fit and preset rotations in seconds.
const FIT_DURATION: f64 = 0.3;
/// Duration of an animated zoom button or key in seconds.
const ZOOM_DURATION: f64 = 0.18;

#[derive(Clone, Copy, PartialEq)]
struct Pose {
    yaw: f32,
    pitch: f32,
    target: Point,
    distance: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Command {
    Fit,
    Zoom,
    Preset,
}

#[derive(Clone, Copy)]
struct Motion {
    from: Pose,
    to: Pose,
    start: f64,
    command: Command,
    progress: f32,
}

impl Motion {
    fn distance(&self) -> f32 {
        self.from.distance * (self.to.distance / self.from.distance).powf(self.progress)
    }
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

    /// Source-space planes for culling against what this frame shows.
    pub fn frustum(&self) -> Frustum {
        Frustum::from_view_projection(&self.view_projection, self.offset)
    }
}

/// Visibility slack in world units for the extracted planes.
const FRUSTUM_EPSILON: f32 = 1e-3;

/// Six normalized clip planes, in source space, extracted from a
/// view-projection matrix.
#[derive(Clone, Copy)]
pub struct Frustum {
    planes: [[f32; 4]; 6],
    /// Source-to-centred shift the shader applies before projecting.
    offset: Vec3,
}

impl Frustum {
    /// Gribb/Hartmann extraction for wgpu clip space (`z` in `[0, 1]`).
    pub(super) fn from_view_projection(matrix: &Mat4, offset: Vec3) -> Self {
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
    pub fn intersects_aabb(&self, min: Vec3, max: Vec3) -> bool {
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

/// Orbit points and flight positions stay in source space. Only the renderer
/// converts them to single precision, relative to the local render origin.
#[derive(Clone)]
pub struct Camera {
    yaw: f32,
    pitch: f32,
    distance: f32,
    target: Point,
    world: Option<World>,
    flight: Option<Flight>,
    speed_steps: f32,
    orthographic: bool,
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
    hidden_liquids: HiddenLiquids,
    motion: Option<Motion>,
    has_model: bool,
}

impl Camera {
    pub fn new() -> Self {
        Self {
            yaw: DEFAULT_YAW,
            pitch: DEFAULT_PITCH,
            distance: 10.0,
            target: [0.0; 3],
            world: None,
            flight: None,
            speed_steps: 0.0,
            orthographic: false,
            centre: [0.0; 3],
            minimum: [0.0; 3],
            maximum: [0.0; 3],
            aspect: 1.0,
            viewport_height: 1.0,
            fov_degrees: DEFAULT_FOV_DEGREES,
            look_sensitivity: 1.0,
            grid_visible: false,
            section: None,
            hidden_liquids: HiddenLiquids::default(),
            motion: None,
            has_model: false,
        }
    }

    /// Initial model bounds or a streamed world's home are enough to navigate.
    pub fn has_bounds(&self) -> bool {
        self.has_model
    }

    /// Adopt the default orientation and fit the camera to the model bounds.
    pub fn set_model_bounds(&mut self, min: [f32; 3], max: [f32; 3]) {
        self.motion = None;
        self.world = None;
        self.flight = None;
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
    pub fn update_model_bounds(&mut self, min: Vec3, max: Vec3) {
        self.motion = None;
        let centre = std::array::from_fn(|axis| (min[axis] + max[axis]) * 0.5);
        self.centre = centre;
        self.minimum = sub3(min, centre);
        self.maximum = sub3(max, centre);
        self.has_model = true;
    }

    pub fn resize(&mut self, width: f32, height: f32) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let initial = self.viewport_height == 1.0;
        let old_aspect = self.aspect;
        self.aspect = width / height;
        self.viewport_height = height;
        if self.aspect == old_aspect || self.flight.is_some() || !self.has_model {
            return;
        }

        if let Some(mut motion) = self.motion {
            // Resize the endpoints independently and sample the same instant of the glide.
            if !self.is_world() {
                motion.from.distance = self.resized_distance(motion.from, old_aspect);
                motion.to.distance = self.resized_distance(motion.to, old_aspect);
            } else if motion.command == Command::Fit {
                motion.to.distance = self.fitting_distance();
            }
            self.distance = motion.distance();
            self.motion = Some(motion);
        } else if !self.is_world() {
            self.distance = self.resized_distance(self.pose(), old_aspect);
        } else if initial {
            self.fit();
        }
    }

    fn resized_distance(&self, pose: Pose, old_aspect: f32) -> f32 {
        // Orbiting changes the projected bounds without changing the zoom.
        let old = self.fit_at(pose.yaw, pose.pitch, old_aspect);
        let new = self.fit_at(pose.yaw, pose.pitch, self.aspect);
        if old == new {
            pose.distance
        } else {
            new * (pose.distance / old)
        }
    }

    /// Apply an orbit delta in pixels.
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.set_orientation(self.yaw - dx * ORBIT_SPEED, self.pitch + dy * ORBIT_SPEED);
    }

    /// Turn to an absolute orbit; `pitch` is clamped like [`Self::orbit`].
    pub fn set_orientation(&mut self, yaw: f32, pitch: f32) {
        self.motion = None;
        self.yaw = yaw % (std::f32::consts::PI * 2.0);
        self.pitch = pitch.clamp(self.minimum_pitch(), PITCH_LIMIT);
    }

    /// Apply a pan delta in pixels.
    pub fn pan(&mut self, dx: f32, dy: f32) {
        if !self.has_model {
            return;
        }
        if self.is_world() {
            let [x, y] = self.viewport_center();
            self.pan_ground([x, y], [x + dx, y + dy], self.target[1]);
        } else {
            self.motion = None;
            let (right, up) = self.plane();
            let scale = self.span() / self.viewport_height;
            self.target = offset(offset(self.target, right, -dx * scale), up, dy * scale);
        }
    }

    pub fn zoom_wheel(&mut self, delta_y: f32, delta_mode: u8) {
        let unit = match delta_mode {
            1 => 16.0,
            2 => self.viewport_height,
            _ => 1.0,
        };
        self.zoom(Self::wheel_factor(delta_y * unit));
    }

    pub fn wheel_factor(delta: f32) -> f32 {
        (delta.clamp(-1200.0, 1200.0) * 0.001).exp()
    }
    /// Multiplicative dolly, or an equivalent change in orthographic span.
    pub fn zoom(&mut self, factor: f32) {
        self.zoom_about(factor, self.target);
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

    /// Reset the orientation and refit.
    pub fn fit(&mut self) {
        self.motion = None;
        self.yaw = DEFAULT_YAW;
        self.pitch = DEFAULT_PITCH;
        self.target = self
            .world
            .map_or_else(|| self.centre.map(f64::from), |w| w.home);
        self.distance = self.fitting_distance();
    }

    /// Glide to the fitted view over [`FIT_DURATION`] seconds.
    pub fn animate_fit(&mut self, now: f64) {
        let from = self.pose();
        self.fit();
        self.animate_from(from, now, Command::Fit);
    }

    /// Glide by a multiplicative zoom over [`ZOOM_DURATION`] seconds.
    pub fn animate_zoom(&mut self, factor: f32, now: f64) {
        let from = self.pose();
        if let Some(motion) = self.motion
            && matches!(motion.command, Command::Zoom | Command::Preset)
        {
            self.apply_pose(motion.to);
        }
        self.zoom(factor);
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
        let t = (1.0 - (1.0 - elapsed).powi(3)) as f32;
        motion.progress = t;
        let pose = Pose {
            yaw: lerp_angle(motion.from.yaw, motion.to.yaw, t),
            pitch: lerp(motion.from.pitch, motion.to.pitch, t),
            target: std::array::from_fn(|axis| {
                let start = motion.from.target[axis];
                start + (motion.to.target[axis] - start) * f64::from(t)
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

    fn pose(&self) -> Pose {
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

    fn animate_from(&mut self, from: Pose, now: f64, command: Command) {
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

    /// Flight changes the lens only. A model overview retains its fitted zoom ratio.
    pub fn set_fov(&mut self, degrees: f32) {
        if !degrees.is_finite() {
            return;
        }
        let degrees = degrees.clamp(MIN_FOV_DEGREES, MAX_FOV_DEGREES);
        if degrees == self.fov_degrees {
            return;
        }
        self.motion = None;
        if self.has_model && self.flight.is_none() && !self.is_world() {
            let ratio = self.distance / self.fitting_distance();
            self.fov_degrees = degrees;
            self.distance = self.fitting_distance() * ratio;
        } else {
            self.fov_degrees = degrees;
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
    pub fn section(&self) -> Option<LayerRange> {
        self.section
    }

    /// Limits drawing to `section`, or shows every layer for `None`.
    pub fn set_section(&mut self, section: Option<LayerRange>) {
        self.section = section;
    }

    /// The layers to draw. A cut through a world only has a top, because the rail can start
    /// above blocks that a data pack put lower.
    pub(crate) fn drawn_layers(&self) -> Option<LayerRange> {
        let mut layers = self.section?;
        if self.is_world() {
            layers.low = i32::MIN;
        }
        Some(layers)
    }

    pub fn hidden_liquids(&self) -> HiddenLiquids {
        self.hidden_liquids
    }

    pub fn set_hidden_liquids(&mut self, hidden: HiddenLiquids) {
        self.hidden_liquids = hidden;
    }

    fn section_uniform(&self) -> [f32; 4] {
        self.drawn_layers().map_or([0.0; 4], |range| {
            [range.low as f32, range.high as f32, 1.0, 0.0]
        })
    }

    /// Orthographic projection includes relief on both sides of the pivot,
    /// even when the equivalent perspective eye is inside a hill.
    pub fn frame_camera(&self, grid: bool) -> FrameCamera {
        let eye = self.render_eye();
        let (_, up) = self.plane();
        let mut view = math::look_at([0.0; 3], self.forward(), up);
        for i in 0..3 {
            view[12 + i] = -dot3([view[i], view[4 + i], view[8 + i]], eye);
        }
        let projection = if self.is_orthographic() {
            let (near, far) = if let Some(world) = self.world {
                let extent = world.radius * 2.0 + 512.0;
                (self.distance - extent, self.distance + extent)
            } else {
                let extent = dot3(self.maximum, self.maximum).sqrt() + 1.0;
                let depth = dot3(eye, self.basis());
                (depth - extent, depth + extent)
            };
            math::orthographic(self.span(), self.aspect, near, far)
        } else {
            math::perspective(self.fov_degrees.to_radians(), self.aspect, 0.05)
        };
        FrameCamera {
            view_projection: math::multiply4(&projection, &view),
            offset: if grid {
                [0.0; 3]
            } else {
                mul3(self.origin(), -1.0)
            },
            section: self.section_uniform(),
        }
    }

    /// Source-space eye position, including the model centre offset.
    pub fn eye_position(&self) -> Vec3 {
        self.eye64().map(|x| x as f32)
    }

    /// Source-space orbit or free-flight target.
    pub fn look_target(&self) -> Vec3 {
        self.focus().map(|x| x as f32)
    }

    /// Normalised source-space view direction.
    pub fn forward(&self) -> Vec3 {
        mul3(self.basis(), -1.0)
    }

    /// Source-space planes for culling batch bounds, which are reported in
    /// source coordinates.
    pub fn frustum(&self) -> Frustum {
        self.frame_camera(false).frustum()
    }

    /// Tangent of half the current vertical field of view.
    fn half_fov_tan(&self) -> f32 {
        (self.fov_degrees.to_radians() * 0.5).tan()
    }

    /// The orbit direction from target to eye.
    fn basis(&self) -> Vec3 {
        orbit_basis(self.yaw, self.pitch)
    }

    fn origin(&self) -> Vec3 {
        if self.is_world() {
            let eye = self.eye64();
            let chunk = |x: f64| ((x / 16.0).floor() * 16.0) as f32;
            [chunk(eye[0]), 0.0, chunk(eye[2])]
        } else {
            self.centre
        }
    }

    pub(crate) fn render_eye(&self) -> Vec3 {
        relative(self.eye64(), self.origin())
    }

    /// The camera's right and up basis vectors.
    fn plane(&self) -> (Vec3, Vec3) {
        view_plane(self.yaw, self.forward())
    }

    /// Right and up vectors across half the perspective view at distance 1.
    pub fn lens(&self) -> [Vec3; 2] {
        let (right, up) = self.plane();
        let tan = self.half_fov_tan();
        [mul3(right, tan * self.aspect), mul3(up, tan)]
    }

    /// Where a point in front of the eye appears, from -1 to 1 rightward and upward.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn project(&self, point: Vec3) -> [f32; 2] {
        let FrameCamera {
            view_projection: m,
            offset,
            ..
        } = self.frame_camera(false);
        let [x, y, z] = add3(point, offset);
        let row = |i: usize| m[i] * x + m[4 + i] * y + m[8 + i] * z + m[12 + i];
        [row(0) / row(3), row(1) / row(3)]
    }

    /// Distance that fits the bounds with `FIT_PADDING`.
    fn fitting_distance(&self) -> f32 {
        self.fit_at(self.yaw, self.pitch, self.aspect)
    }

    fn fit_at(&self, yaw: f32, pitch: f32, aspect: f32) -> f32 {
        if let Some(world) = self.world {
            return world.home_span(aspect) / (2.0 * self.half_fov_tan());
        }
        let forward = mul3(orbit_basis(yaw, pitch), -1.0);
        let (right, up) = view_plane(yaw, forward);
        let vertical = self.half_fov_tan() / FIT_PADDING;
        let horizontal = vertical * aspect;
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
            let depth = if self.is_orthographic() {
                0.0
            } else {
                dot3(corner, forward)
            };
            let across = dot3(corner, right);
            let above = dot3(corner, up);
            fit = fit.max(above.abs() / vertical - depth);
            fit = fit.max(across.abs() / horizontal - depth);
        }
        fit
    }
}

fn orbit_basis(yaw: f32, pitch: f32) -> Vec3 {
    let cp = pitch.cos().max(0.0);
    [cp * yaw.sin(), pitch.sin(), cp * yaw.cos()]
}

fn view_plane(yaw: f32, forward: Vec3) -> (Vec3, Vec3) {
    let right = [yaw.cos(), 0.0, -yaw.sin()];
    (right, cross3(right, forward))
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
        let eye = camera.eye_position();
        let front = project(&camera, sub3(eye, mul3(direction, 10.0)));
        let back = project(&camera, sub3(eye, mul3(direction, 10.01)));
        assert!((0.0..1.0).contains(&front[2]));
        assert!((0.0..1.0).contains(&back[2]));
        assert!(front[2] > back[2]);
    }

    #[test]
    fn schematic_zoom_reaches_block_scale_independent_of_fit() {
        for size in [2.0, 4096.0] {
            for ortho in [false, true] {
                let mut camera = Camera::new();
                camera.set_model_bounds([-size; 3], [size; 3]);
                camera.set_orthographic(ortho);
                camera.set_fov(60.0);
                let fit = camera.fitting_distance();
                camera.zoom(1e6);
                assert!((camera.distance / fit - 8.0).abs() < 1e-4);
                camera.zoom(1e-9);
                if ortho {
                    assert!((camera.span() - 0.125).abs() < 1e-5);
                } else {
                    assert!((camera.distance - 0.25).abs() < 1e-5);
                }
                let close = camera.pose();
                camera.zoom(f32::NAN);
                assert!(camera.pose() == close);
            }
        }
    }

    #[test]
    fn close_zoom_keeps_a_picked_face_visible_under_the_cursor() {
        let mut camera = model_camera();
        camera.resize(800.0, 600.0);
        let pixel = [510.0, 220.0];
        let (eye, ray) = camera.ray(pixel);
        let hit = offset(eye, ray, 1.0);
        let point = hit.map(|v| v as f32);
        let before = project(&camera, point);
        camera.zoom_at(1e-6, pixel, Some(hit));
        let after = project(&camera, point);
        assert!((0.0..1.0).contains(&after[2]));
        assert!(after[2] > before[2]);
        for i in 0..2 {
            assert!((before[i] - after[i]).abs() < 1e-4);
        }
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
        let ratio = camera.distance / camera.fitting_distance();
        camera.resize(1600.0, 1200.0);
        assert!((camera.aspect - 1600.0 / 1200.0).abs() < 1e-6);
        assert!((camera.distance / camera.fitting_distance() - ratio).abs() < 1e-5);
    }

    #[test]
    fn a_tiny_resize_uses_the_current_orthographic_extent_of_a_tall_model() {
        let mut camera = Camera::new();
        camera.resize(800.0, 600.0);
        camera.set_model_bounds([0.0; 3], [12.0, 320.0, 2.0]);
        camera.set_orthographic(true);
        camera.zoom(0.5);
        camera.preset(Preset::Top);
        let width = camera.span() * camera.aspect();
        camera.resize(799.0, 600.0);
        assert!((camera.span() * camera.aspect() / width - 1.0).abs() < 1e-5);

        camera.orbit(0.0, -150.0);
        let height = camera.span();
        camera.resize(800.0, 600.0);
        assert_eq!(camera.span(), height);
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
        let eye = camera.eye_position();
        let centre = camera.look_target();
        let forward = camera.forward();
        let right = camera.plane().0;
        camera.enter_flight(28.0);
        let before = project(&camera, centre);
        camera.fly_look(120.0, -80.0);
        assert_vec_near(camera.eye_position(), eye);
        let turned = mul3(camera.basis(), -1.0);
        assert!(dot3(turned, forward) < 0.999, "look must change direction");
        assert!(dot3(turned, right) > 0.0, "positive dx must look right");
        assert!(turned[1] > forward[1], "negative dy must look up");
        let after = project(&camera, centre);
        assert!(
            after[0] < -0.05 && after[1] < -0.05,
            "the old centre must move left and down on screen: {before:?} -> {after:?}"
        );
    }

    #[test]
    fn fly_move_stays_horizontal_and_is_independent_of_frame_rate() {
        let mut camera = model_camera();
        camera.resize(800.0, 600.0);
        camera.yaw = 0.0;
        camera.pitch = 0.4;
        camera.enter_flight(70.0);
        let mut stepped = camera.clone();
        let eye = camera.eye_position();
        camera.fly_move(1.0, 0.0, 0.0, 0.5);
        for _ in 0..60 {
            stepped.fly_move(1.0, 0.0, 0.0, 1.0 / 120.0);
        }
        assert_vec_near(camera.eye_position(), stepped.eye_position());
        let moved = sub3(camera.eye_position(), eye);
        assert!(moved[0].abs() < 1e-5 && moved[1].abs() < 1e-5);
        assert!(moved[2] < -4.0 && moved[2] > -FLY_SPEED * 0.5);
        for _ in 0..60 {
            stepped.fly_move(0.0, 0.0, 0.0, 1.0 / 60.0);
        }
        assert!(!stepped.coasting());
        assert!(stepped.eye_position()[2] < camera.eye_position()[2]);
    }

    #[test]
    fn orthographic_scale_matches_at_pivot_and_does_not_shrink_with_depth() {
        let mut camera = model_camera();
        camera.resize(900.0, 600.0);
        let point = add3(camera.look_target(), camera.plane().0);
        let perspective = project(&camera, point);
        camera.set_orthographic(true);
        let near = project(&camera, point);
        let far = project(&camera, add3(point, camera.forward()));
        assert!((near[0] - perspective[0]).abs() < 1e-5);
        assert!((near[0] - far[0]).abs() < 1e-5);
        assert!(near[2] > far[2]);
        camera.set_orthographic(false);
        assert_projection_eq(project(&camera, point), perspective);
    }

    #[test]
    fn vertical_and_front_views_have_stable_axes() {
        let mut camera = model_camera();
        camera.preset(Preset::Top);
        let center = camera.look_target();
        assert_vec_near(camera.forward(), [0.0, -1.0, 0.0]);
        assert!(project(&camera, add3(center, [1.0, 0.0, 0.0]))[0] > 0.0);
        assert!(project(&camera, add3(center, [0.0, 0.0, -1.0]))[1] > 0.0);
        camera.preset(Preset::Front);
        assert_vec_near(camera.forward(), [0.0, 0.0, -1.0]);
        camera.orbit(0.0, -500.0);
        assert_vec_near(camera.forward(), [0.0, 1.0, 0.0]);
        assert!(project(&camera, add3(center, [1.0, 0.0, 0.0]))[0] > 0.0);
    }

    #[test]
    fn world_drag_keeps_the_picked_roof_under_the_cursor_in_both_projections() {
        for ortho in [false, true] {
            let mut camera = Camera::new();
            camera.resize(960.0, 540.0);
            camera.set_world([256.0, 64.0, 256.0], 384.0, ortho);
            let start = [343.0, 221.0];
            let end = [454.0, 300.0];
            let (origin, ray) = camera.ray(start);
            let hit = offset(origin, ray, ((78.0 - origin[1]) / f64::from(ray[1])) as f32);
            camera.pan_ground(start, end, 78.0);
            assert_eq!(camera.focus()[1], 64.0);
            let pixel = |cam: &Camera| {
                let [x, y, _] = project(cam, hit.map(|v| v as f32));
                [(1.0 + x) * 480.0, (1.0 - y) * 270.0]
            };
            for factor in [1.0, 0.25, 2.0] {
                camera.zoom_at(factor, end, Some(hit));
                let actual = pixel(&camera);
                for i in 0..2 {
                    assert!((actual[i] - end[i]).abs() < 0.01, "{actual:?}");
                }
            }
            camera.orbit(0.0, -1000.0);
            assert!(camera.forward()[1] < -0.3);
            camera.fit();
            assert_eq!(camera.focus(), [256.0, 64.0, 256.0]);
            assert!((camera.span() * camera.aspect() - 128.0).abs() < 1e-4);
        }
    }

    #[test]
    fn grounding_the_pivot_after_a_zoom_keeps_the_picture() {
        for ortho in [false, true] {
            let mut camera = Camera::new();
            camera.resize(960.0, 540.0);
            camera.set_world([256.0, 64.0, 256.0], 384.0, ortho);
            let at_height = |camera: &Camera, pixel, height: f64| {
                let (origin, ray) = camera.ray(pixel);
                offset(
                    origin,
                    ray,
                    ((height - origin[1]) / f64::from(ray[1])) as f32,
                )
            };
            let pointer = [600.0, 200.0];
            for factor in [[0.8; 12], [1.25; 12], [1.25; 12]].concat() {
                let peak = at_height(&camera, pointer, 122.0);
                camera.zoom_at(factor, pointer, Some(peak));
                let ground = at_height(&camera, camera.viewport_center(), 64.0);
                for (hit, height) in [(None, 122.0), (Some(ground), 64.0)] {
                    let before = project(&camera, peak.map(|v| v as f32));
                    camera.ground_pivot(hit, height);
                    let after = project(&camera, peak.map(|v| v as f32));
                    assert!((camera.focus()[1] - height).abs() < 1e-3);
                    for i in 0..2 {
                        assert!((before[i] - after[i]).abs() < 1e-3, "{before:?} {after:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn flight_preserves_the_eye_across_lens_and_viewport_changes_far_from_spawn() {
        let mut camera = Camera::new();
        camera.set_world([25_000_000.0, 82.0, -25_000_000.0], 384.0, true);
        let start = camera.eye64();
        camera.enter_flight(70.0);
        camera.set_fov(55.0);
        camera.resize(1500.0, 900.0);
        assert!(!camera.is_orthographic());
        assert_eq!(camera.eye64(), start);
        let before = camera.render_eye();
        camera.fly_move(1.0, 0.0, 0.0, 1.0 / 60.0);
        let after = camera.render_eye();
        let motion = length3(sub3(before, after));
        assert!(motion > 0.001 && motion < 0.1);
        let eye = camera.eye64();
        let hit = offset(eye, camera.forward(), 7.0);
        camera.leave_flight(|_, _| Some(hit));
        assert!(camera.is_orthographic());
        for i in 0..3 {
            assert!((camera.eye64()[i] - eye[i]).abs() < 1e-5);
            assert!((camera.focus()[i] - hit[i]).abs() < 1e-5);
        }
    }

    #[test]
    fn level_flight_from_far_out_keeps_the_near_ground_in_the_loaded_radius() {
        let radius = 384.0;
        let mut camera = Camera::new();
        camera.resize(700.0, 1000.0);
        camera.set_world([0.0, 64.0, 0.0], radius, true);
        camera.set_orientation(0.0, 1.5);
        for _ in 0..40 {
            camera.zoom_at(1.25, [350.0, 500.0], None);
        }
        camera.enter_flight(70.0);
        camera.set_orientation(0.0, 0.0);
        let mut checked = 0;
        while camera.eye64()[1] > 80.0 {
            // Where the bottom edge of the picture meets the ground.
            let eye = camera.eye64();
            let near = (eye[1] - 64.0) / f64::from(camera.half_fov_tan());
            if near < f64::from(radius) {
                let ahead = eye[2] - camera.focus()[2];
                assert!(
                    (ahead - near).abs() <= f64::from(radius),
                    "{near} blocks ahead shows ground, loading is centred on {ahead}"
                );
                checked += 1;
            }
            camera.fly_move(0.0, 0.0, -1.0, 0.1);
        }
        assert!(checked > 10);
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
    fn fly_move_strafes_right_and_rises_on_world_up() {
        let mut camera = model_camera();
        camera.yaw = 0.0;
        camera.enter_flight(70.0);
        let eye = camera.eye_position();
        camera.fly_move(0.0, 1.0, 1.0, 1.0);
        let [x, y, z] = sub3(camera.eye_position(), eye);
        assert!(x > 0.0 && (x - y).abs() < 1e-5 && z.abs() < 1e-5);
    }

    #[test]
    fn fly_move_normalizes_combined_axes() {
        let mut camera = model_camera();
        camera.yaw = 0.0;
        camera.enter_flight(70.0);
        let displacement = |x, y, z| {
            let mut moved = camera.clone();
            moved.fly_move(x, y, z, 1.0);
            length3(sub3(moved.eye_position(), camera.eye_position()))
        };
        let single = displacement(1.0, 0.0, 0.0);
        assert!((displacement(1.0, 1.0, 0.0) - single).abs() < 1e-4);
        assert!((displacement(1.0, 1.0, 1.0) - single).abs() < 1e-4);
    }

    #[test]
    fn fly_move_scales_with_time_and_ignores_invalid_input() {
        let mut camera = model_camera();
        camera.yaw = 0.0;
        camera.enter_flight(70.0);
        camera.fly_move(1.0, 0.0, 0.0, 0.25);
        for seconds in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let eye = camera.eye64();
            camera.fly_move(1.0, 1.0, 1.0, seconds);
            assert_eq!(camera.eye64(), eye, "seconds {seconds} must be ignored");
        }
        for (forward, right, up) in [
            (f32::NAN, 0.0, 0.0),
            (0.0, f32::INFINITY, 0.0),
            (0.0, 0.0, f32::NEG_INFINITY),
        ] {
            let eye = camera.eye64();
            camera.fly_move(forward, right, up, 1.0);
            assert_eq!(camera.eye64(), eye, "non-finite axes must be ignored");
        }
        let mut empty = Camera::new();
        empty.fly_move(1.0, 1.0, 1.0, 1.0);
        assert_eq!(empty.target, [0.0; 3]);
    }

    #[test]
    fn world_flight_can_look_straight_up_and_down_without_moving_the_eye() {
        let mut camera = Camera::new();
        camera.set_world([8.0, 64.0, 8.0], 384.0, true);
        camera.enter_flight(70.0);
        let eye = camera.eye64();
        for (dy, vertical) in [(-2000.0, 1.0), (2000.0, -1.0), (-2000.0, 1.0)] {
            camera.fly_look(0.0, dy);
            assert_vec_near(camera.forward(), [0.0, vertical, 0.0]);
            assert_eq!(camera.eye64(), eye);
        }
        camera.leave_flight(|_, _| None);
        assert!(camera.forward()[1] < 0.0);
    }

    #[test]
    fn fly_look_clamps_pitch_without_moving_the_eye() {
        let mut camera = model_camera();
        camera.enter_flight(70.0);
        let eye = camera.eye_position();
        camera.fly_look(0.0, 100_000.0);
        assert!((camera.pitch - PITCH_LIMIT).abs() < 1e-6);
        assert_vec_near(camera.eye_position(), eye);
        camera.fly_look(0.0, 1.0);
        assert!((camera.pitch - PITCH_LIMIT).abs() < 1e-6);
        assert_vec_near(camera.eye_position(), eye);
        let forward = camera.forward();
        camera.fly_look(f32::NAN, 0.0);
        assert_eq!(camera.forward(), forward, "non-finite look must be ignored");
    }

    fn assert_pose_eq(left: Pose, right: Pose) {
        assert_eq!(left.yaw, right.yaw);
        assert_eq!(left.pitch, right.pitch);
        assert_eq!(left.target, right.target);
        assert_eq!(left.distance, right.distance);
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
