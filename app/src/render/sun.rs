//! Sunlight over streamed worlds: its direction, and the shadow map area that covers the view.

use std::f32::consts::PI;

use crate::render::camera::{Camera, FrameCamera};
use crate::render::math::{Vec3, cross3, normalize3};

/// Texels along each edge of the shadow map.
pub(super) const SHADOW_SIDE: u32 = 3072;
/// Leans the sun's path south, so blocks still cast shadows at noon.
const TILT: f32 = PI / 6.0;
/// Depth beyond the covered radius that keeps tall terrain casting into view.
const RELIEF: f64 = 512.0;
/// Centre steps per radius. Each step spans whole texels, so shadow edges hold still.
const STEPS: f64 = 16.0;
/// Minute of the day at which the sun stands highest.
pub(crate) const NOON: f32 = 12.0 * 60.0;

/// Radians the sun has travelled since it rose in the east at 6:00. It sets at 18:00.
pub(crate) fn angle(minute: f32) -> f32 {
    (minute / 60.0 - 6.0) / 12.0 * PI
}

/// Unit vector toward the sun.
pub(crate) fn direction(minute: f32) -> Vec3 {
    let (sin, cos) = angle(minute).sin_cos();
    [cos, sin * TILT.cos(), sin * TILT.sin()]
}

fn dot(a: [f64; 3], b: Vec3) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * f64::from(b)).sum()
}

/// The area one shadow map covers. Equal views hold equal shadows, and small camera moves
/// keep the view equal so that the map can be reused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ShadowView {
    right: Vec3,
    up: Vec3,
    pub toward: Vec3,
    /// Along `right`, `up` and `toward`, in source space.
    centre: [f64; 3],
    radius: f32,
}

impl ShadowView {
    /// `None` outside streamed worlds.
    pub fn new(minute: f32, camera: &Camera) -> Option<Self> {
        let reach = camera.ground_reach()?;
        let toward = direction(minute);
        let right = normalize3(cross3([0.0, 1.0, 0.0], toward));
        let up = cross3(toward, right);
        let radius = ((reach * 1.1).log2() * 2.0).ceil() * 0.5;
        let radius = radius.exp2();
        let step = f64::from(radius) / STEPS;
        let focus = camera.focus();
        let centre = [right, up, toward].map(|axis| (dot(focus, axis) / step).round() * step);
        Some(Self {
            right,
            up,
            toward,
            centre,
            radius,
        })
    }

    /// Blocks covered by one shadow map texel.
    pub fn texel(&self) -> f32 {
        self.radius * 2.0 / SHADOW_SIDE as f32
    }

    /// Reversed-depth parallel projection of positions relative to `offset`.
    pub fn frame(&self, offset: Vec3) -> FrameCamera {
        let radius = f64::from(self.radius);
        let depth = radius + RELIEF;
        let origin = offset.map(f64::from);
        let mut matrix = [0.0; 16];
        for (row, (axis, scale, bias)) in [
            (self.right, 1.0 / radius, 0.0),
            (self.up, 1.0 / radius, 0.0),
            (self.toward, 0.5 / depth, 0.5),
        ]
        .into_iter()
        .enumerate()
        {
            for column in 0..3 {
                matrix[column * 4 + row] = (f64::from(axis[column]) * scale) as f32;
            }
            matrix[12 + row] = (bias - (dot(origin, axis) + self.centre[row]) * scale) as f32;
        }
        matrix[15] = 1.0;
        FrameCamera {
            view_projection: matrix,
            offset,
            section: [0.0; 4],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(focus: Vec3) -> Camera {
        let mut camera = Camera::new();
        camera.resize(1280.0, 720.0);
        camera.set_world(focus, 384.0, true);
        camera
    }

    fn project(view: &ShadowView, camera: &Camera, point: Vec3) -> Vec3 {
        let frame = view.frame(camera.frame_camera(false).offset);
        let relative: Vec3 = std::array::from_fn(|i| point[i] + frame.offset[i]);
        std::array::from_fn(|row| {
            (0..3)
                .map(|column| frame.view_projection[column * 4 + row] * relative[column])
                .sum::<f32>()
                + frame.view_projection[12 + row]
        })
    }

    #[test]
    fn small_pans_reuse_the_shadow_map() {
        let views: Vec<_> = (0..32)
            .map(|x| ShadowView::new(600.0, &world([x as f32 * 0.25, 64.0, 0.0])).unwrap())
            .collect();
        let changes = views.windows(2).filter(|pair| pair[0] != pair[1]).count();
        assert!(changes <= 2, "{changes} redraws over eight blocks");
    }

    #[test]
    fn the_map_covers_the_ground_in_view_at_every_hour() {
        // Far from the origin, single precision alone would misplace texels.
        for focus in [[0.0, 64.0, 0.0], [4_000_000.0, 64.0, -4_000_000.0]] {
            let camera = world(focus);
            let reach = camera.ground_reach().unwrap() - 1.0;
            for minute in (420..=1020).step_by(60) {
                let view = ShadowView::new(minute as f32, &camera).unwrap();
                for [x, z] in [[1.0, 0.0], [-1.0, 0.0], [0.0, 1.0], [0.0, -1.0]] {
                    let point = [focus[0] + x * reach, focus[1], focus[2] + z * reach];
                    let [x, y, depth] = project(&view, &camera, point);
                    assert!(x.abs() <= 1.0 && y.abs() <= 1.0, "{minute}: {x} {y}");
                    assert!((0.0..=1.0).contains(&depth), "{minute}: {depth}");
                }
            }
        }
    }

    #[test]
    fn blocks_nearer_the_sun_have_greater_depth() {
        let camera = world([0.0, 64.0, 0.0]);
        for minute in [420.0, 720.0, 1020.0] {
            let view = ShadowView::new(minute, &camera).unwrap();
            let low = project(&view, &camera, [0.0, 64.0, 0.0]);
            let high = project(&view, &camera, [0.0, 80.0, 0.0]);
            assert!(high[2] > low[2]);
        }
    }
}
