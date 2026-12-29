use super::{
    Camera, Command, DEFAULT_PITCH, DEFAULT_YAW, FLY_LOOK_SPEED, FLY_SPEED, PITCH_LIMIT, Point,
    Vec3, dot3, mul3, normalize3, offset, relative, sub3,
};

const MIN_SCHEMATIC_DISTANCE: f32 = 0.25;
const MIN_SCHEMATIC_SPAN: f32 = 0.125;

#[derive(Clone, Copy)]
pub(super) struct World {
    pub home: Point,
    /// Whether loaded terrain has set the height of `home`.
    #[cfg(not(target_arch = "wasm32"))]
    pub grounded: bool,
    pub radius: f32,
    pub minimum_pitch: f32,
}

impl World {
    pub fn home_span(self, aspect: f32) -> f32 {
        (128.0 / aspect).min(self.radius / aspect.max(1.0))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Flight {
    eye: Point,
    velocity: Vec3,
    orbit_fov: f32,
}

#[derive(Clone, Copy)]
pub(crate) enum Preset {
    Isometric,
    Top,
    Front,
}

impl Camera {
    pub(crate) fn is_world(&self) -> bool {
        self.world.is_some()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_world(&mut self, focus: Vec3, radius: f32, orthographic: bool) {
        self.world = Some(World {
            home: focus.map(f64::from),
            grounded: false,
            radius,
            minimum_pitch: 20.0_f32.to_radians(),
        });
        self.has_model = true;
        self.section = None;
        self.orthographic = orthographic;
        self.fit();
    }

    /// A small world seen whole, in perspective and from as low as `minimum_pitch`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_island(&mut self, focus: Vec3, radius: f32, span: f32, minimum_pitch: f32) {
        self.set_world(focus, radius, false);
        if let Some(world) = &mut self.world {
            world.minimum_pitch = minimum_pitch;
        }
        self.distance = span / (2.0 * self.half_fov_tan());
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_world_radius(&mut self, radius: f32) {
        if let Some(world) = &mut self.world {
            world.radius = radius;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn home(&self) -> Option<Point> {
        self.world.map(|world| world.home)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_home_grounded(&self) -> bool {
        self.world.is_some_and(|world| world.grounded)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_home_height(&mut self, y: f64, initial: bool) {
        if let Some(world) = &mut self.world {
            world.home[1] = y;
            world.grounded = true;
            if initial {
                self.target[1] = y;
            }
        }
    }

    pub(crate) fn is_orthographic(&self) -> bool {
        self.orthographic && self.flight.is_none()
    }

    /// Span at the pivot is identical under either lens.
    pub(crate) fn set_orthographic(&mut self, enabled: bool) {
        self.orthographic = enabled;
    }

    pub(crate) fn preset(&mut self, preset: Preset) {
        let (yaw, pitch) = match preset {
            Preset::Isometric => (DEFAULT_YAW, DEFAULT_PITCH),
            Preset::Top => (0.0, PITCH_LIMIT),
            Preset::Front => (0.0, 0.0),
        };
        self.set_orientation(yaw, pitch);
    }

    pub(crate) fn animate_preset(&mut self, preset: Preset, now: f64) {
        let from = self.pose();
        self.preset(preset);
        self.animate_from(from, now, Command::Preset);
    }

    pub(super) fn minimum_pitch(&self) -> f32 {
        match self.world {
            Some(world) if self.flight.is_none() => world.minimum_pitch,
            _ => -PITCH_LIMIT,
        }
    }

    pub(crate) fn eye64(&self) -> Point {
        self.flight.map_or_else(
            || offset(self.target, self.basis(), self.distance),
            |f| f.eye,
        )
    }

    pub(crate) fn focus(&self) -> Point {
        let Some(flight) = self.flight else {
            return self.target;
        };
        let forward = self.forward();
        let altitude = (flight.eye[1] - self.target[1]) as f32;
        let depth = (altitude / (-forward[1]).max(0.2)).clamp(0.0, self.distance.max(32.0));
        // Terrain loads around the focus; further ahead, it would miss the ground below the eye.
        let depth = self.world.map_or(depth, |world| depth.min(world.radius));
        offset(flight.eye, forward, depth)
    }

    pub(crate) fn span(&self) -> f32 {
        2.0 * self.distance * self.half_fov_tan()
    }

    /// Radius around [`Self::focus`] that holds the terrain in view. `None` outside worlds.
    pub(crate) fn ground_reach(&self) -> Option<f32> {
        /// Hills above and below the focus shift where the view meets the ground.
        const RELIEF: f32 = 64.0;
        let radius = self.world?.radius;
        if !self.is_orthographic() {
            return Some(radius);
        }
        let half = self.span() * 0.5;
        let depth = half / self.minimum_pitch().max(self.pitch).sin();
        Some(((half * self.aspect).hypot(depth) + RELIEF).min(radius))
    }

    /// Distance from `point` to the farthest model corner, or in worlds to the edge of the
    /// terrain in view. At least 1, even before any bounds are set.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn reach_from(&self, point: Point) -> f32 {
        let reach = if let Some(radius) = self.ground_reach() {
            let focus = self.focus();
            let away: Vec3 = std::array::from_fn(|i| (focus[i] - point[i]) as f32);
            dot3(away, away).sqrt() + radius
        } else {
            let point = relative(point, self.centre);
            let corner: Vec3 = std::array::from_fn(|i| {
                let low = (point[i] - self.minimum[i]).abs();
                low.max((point[i] - self.maximum[i]).abs())
            });
            dot3(corner, corner).sqrt()
        };
        reach.max(1.0)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn aspect(&self) -> f32 {
        self.aspect
    }

    pub(crate) fn viewport_center(&self) -> [f32; 2] {
        [
            self.viewport_height * self.aspect * 0.5,
            self.viewport_height * 0.5,
        ]
    }

    fn plane_point(&self, [x, y]: [f32; 2]) -> Point {
        let [cx, cy] = self.viewport_center();
        let scale = self.span() / self.viewport_height;
        let (right, up) = self.plane();
        offset(
            offset(self.target, right, (x - cx) * scale),
            up,
            (cy - y) * scale,
        )
    }

    pub(crate) fn ray(&self, pixel: [f32; 2]) -> (Point, Vec3) {
        let eye = self.eye64();
        if self.flight.is_some() {
            return (eye, self.forward());
        }
        let point = self.plane_point(pixel);
        if self.is_orthographic() {
            let start = self.world.map_or(self.distance, |w| w.radius * 2.0 + 512.0);
            (offset(point, self.basis(), start), self.forward())
        } else {
            let direction = std::array::from_fn(|i| (point[i] - eye[i]) as f32);
            (eye, normalize3(direction))
        }
    }

    pub(crate) fn pan_ground(&mut self, from: [f32; 2], to: [f32; 2], height: f64) {
        self.motion = None;
        let ground = |pixel| {
            let (origin, ray) = self.ray(pixel);
            let depth = (height - origin[1]) / f64::from(ray[1]);
            (ray[1] < -0.05 && depth > 0.0).then(|| offset(origin, ray, depth as f32))
        };
        if let (Some(a), Some(b)) = (ground(from), ground(to)) {
            for i in [0, 2] {
                self.target[i] += a[i] - b[i];
            }
        } else {
            let scale = self.span() / self.viewport_height;
            let forward = [-self.yaw.sin(), 0.0, -self.yaw.cos()];
            self.target = offset(
                offset(self.target, self.plane().0, (from[0] - to[0]) * scale),
                forward,
                (to[1] - from[1]) * scale,
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn anchor_orbit(&mut self, hit: Point) {
        self.motion = None;
        if !self.is_orthographic() {
            let eye = self.eye64();
            let delta = std::array::from_fn(|i| (hit[i] - eye[i]) as f32);
            self.distance = dot3(delta, self.forward()).max(0.1);
        }
        self.target = hit;
    }

    /// Slides the pivot along the view axis to `hit`, or to `height` without one. The picture
    /// stays the same, but the pivot no longer keeps a height left over from other terrain.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn ground_pivot(&mut self, hit: Option<Point>, height: f64) {
        let forward = self.forward();
        let along = ((height - self.target[1]) / f64::from(forward[1])) as f32;
        if let Some(hit) = hit {
            self.anchor_orbit(hit);
        } else if self.is_orthographic() || self.distance + along > 1.0 {
            self.anchor_orbit(offset(self.target, forward, along));
        }
    }

    pub(crate) fn zoom_at(&mut self, factor: f32, pixel: [f32; 2], hit: Option<Point>) {
        let Some(hit) = hit else {
            return self.zoom_about(factor, self.plane_point(pixel));
        };
        let mut factor = factor;
        if !self.is_world() && !self.is_orthographic() && factor > 0.0 && factor < 1.0 {
            // The picked face can be much closer than the orbit pivot.
            let eye = self.eye64();
            let delta = std::array::from_fn(|i| (hit[i] - eye[i]) as f32);
            let depth = dot3(delta, self.forward());
            if depth > 0.0 {
                factor = factor.max((MIN_SCHEMATIC_DISTANCE / depth).min(1.0));
            }
        }
        self.zoom_about(factor, hit);
    }

    pub(super) fn zoom_about(&mut self, factor: f32, anchor: Point) {
        if !self.has_model || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        self.motion = None;
        let (min, max) = if let Some(world) = self.world {
            // The far ground corners constrain coverage, not the width at the pivot.
            let (sin, cos) = self.pitch.sin_cos();
            let perspective = if self.is_orthographic() {
                1.0
            } else {
                1.0 - self.half_fov_tan() * cos / sin
            };
            let span_limit = 2.0 * world.radius * perspective / self.aspect.hypot(sin.recip());
            (0.5, span_limit / (2.0 * self.half_fov_tan()))
        } else {
            let min = if self.is_orthographic() {
                MIN_SCHEMATIC_SPAN / (2.0 * self.half_fov_tan())
            } else {
                MIN_SCHEMATIC_DISTANCE
            };
            (min, self.fitting_distance() * 8.0)
        };
        // Preserve an out-of-range view when final geometry or render distance shrinks.
        let distance =
            (self.distance * factor).clamp(min.min(self.distance), max.max(self.distance));
        let ratio = f64::from(distance) / f64::from(self.distance);
        self.target = std::array::from_fn(|i| anchor[i] + (self.target[i] - anchor[i]) * ratio);
        self.distance = distance;
    }

    pub(crate) fn enter_flight(&mut self, fov: f32) {
        self.motion = None;
        self.flight = Some(Flight {
            eye: self.eye64(),
            velocity: [0.0; 3],
            orbit_fov: self.fov_degrees,
        });
        self.set_fov(fov);
    }

    pub(crate) fn leave_flight(&mut self, pick: impl FnOnce(Point, Vec3) -> Option<Point>) {
        let Some(flight) = self.flight.take() else {
            return;
        };
        self.fov_degrees = flight.orbit_fov;
        self.pitch = self.pitch.max(self.minimum_pitch());
        let forward = self.forward();
        let depth = if let Some(hit) = pick(flight.eye, forward) {
            dot3(
                std::array::from_fn(|i| (hit[i] - flight.eye[i]) as f32),
                forward,
            )
        } else if let Some(world) = self.world {
            ((flight.eye[1] - self.target[1]) as f32 / -forward[1]).clamp(4.0, world.radius * 2.0)
        } else {
            let eye = relative(flight.eye, self.centre);
            let mut enter = 0.0_f32;
            let mut exit = f32::INFINITY;
            for i in 0..3 {
                if forward[i].abs() < 1e-6 {
                    if eye[i].abs() > self.maximum[i] {
                        exit = -1.0;
                        break;
                    }
                    continue;
                }
                let a = (self.minimum[i] - eye[i]) / forward[i];
                let b = (self.maximum[i] - eye[i]) / forward[i];
                enter = enter.max(a.min(b));
                exit = exit.min(a.max(b));
            }
            if exit >= enter {
                (enter + exit) * 0.5
            } else {
                self.distance.min(16.0)
            }
        };
        self.distance = depth.max(0.1);
        self.target = offset(flight.eye, forward, self.distance);
    }

    pub(crate) fn flight_speed(&self) -> f32 {
        FLY_SPEED * (self.speed_steps / 3.0).exp2()
    }

    pub(crate) fn adjust_speed(&mut self, steps: f32) {
        self.speed_steps = (self.speed_steps + steps).clamp(-12.0, 15.0);
    }

    pub(crate) fn coasting(&self) -> bool {
        self.flight.is_some_and(|f| f.velocity != [0.0; 3])
    }

    pub fn fly_look(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let look = FLY_LOOK_SPEED * self.look_sensitivity;
        self.set_orientation(self.yaw - dx * look, self.pitch + dy * look);
    }

    pub fn fly_move(&mut self, forward: f32, right: f32, up: f32, seconds: f32) {
        if ![forward, right, up, seconds]
            .into_iter()
            .all(f32::is_finite)
            || seconds <= 0.0
        {
            return;
        }
        let speed = self.flight_speed();
        let Some(flight) = &mut self.flight else {
            return;
        };
        let (s, c) = self.yaw.sin_cos();
        let direction = [-s * forward + c * right, up, -c * forward - s * right];
        let goal = mul3(normalize3(direction), speed);
        let stopping = goal == [0.0; 3];
        let lambda = std::f32::consts::LN_2 / if stopping { 0.030 } else { 0.060 };
        let change = -(-lambda * seconds).exp_m1();
        // Integrate the decaying velocity over the step instead of sampling its endpoint.
        let error = sub3(flight.velocity, goal);
        flight.eye = offset(offset(flight.eye, goal, seconds), error, change / lambda);
        flight.velocity = sub3(flight.velocity, mul3(error, change));
        if stopping && dot3(flight.velocity, flight.velocity) < 1e-6 {
            flight.velocity = [0.0; 3];
        }
    }
}
