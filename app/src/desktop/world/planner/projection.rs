//! Where a column lands on screen, and how much of the viewport it covers.

use super::{View, WIDTH};

type Clip = [f64; 4];

/// Inward half-spaces of wgpu clip space with reversed depth: near, the four sides, then far.
const PLANES: [Clip; 6] = [
    [0.0, 0.0, -1.0, 1.0],
    [1.0, 0.0, 0.0, 1.0],
    [-1.0, 0.0, 0.0, 1.0],
    [0.0, 1.0, 0.0, 1.0],
    [0.0, -1.0, 0.0, 1.0],
    [0.0, 0.0, 1.0, 0.0],
];
/// Each plane adds at most one corner to a convex polygon.
const CORNERS: usize = 4 + PLANES.len();
/// Blocks between the eye and the surface, or the sine of a parallel view's pitch, below which
/// single-precision rounding in the matrix decides what the surface covers.
const EDGE_ON: f64 = 1e-3;
/// Slivers that only touch the viewport's border, as a fraction of the viewport.
const MIN_COVERAGE: f64 = 1e-12;

/// Projects the top of the column centred on `x`, `z`, taken as flat at height `y`.
///
/// Returns the distance of its visible part from the viewport's centre, where 1 is the middle
/// of an edge, and the fraction of the viewport it covers. `None` when it is off screen or
/// seen edge-on.
pub(super) fn footprint(view: &View, x: f64, y: f64, z: f64) -> Option<(f32, f32)> {
    let m = view.frame.view_projection.map(f64::from);
    let parallel = [m[3], m[7], m[11]] == [0.0; 3];
    let incidence = if parallel {
        f64::from(view.forward[1])
    } else {
        view.eye[1] - y
    };
    if incidence.abs() < EDGE_ON {
        return None;
    }

    // Block centres are integers, so a column's faces lie half a block below its bounds.
    // Subtract the distant render origin before the matrix is applied.
    let [ox, oy, oz] = view.frame.offset.map(f64::from);
    let (x, y, z) = (x - 0.5 + ox, y + oy, z - 0.5 + oz);
    let half = f64::from(WIDTH) * 0.5;
    let corner = |dx: f64, dz: f64| -> Clip {
        std::array::from_fn(|row| {
            m[row] * (x + dx) + m[4 + row] * y + m[8 + row] * (z + dz) + m[12 + row]
        })
    };
    let mut polygon = [[0.0; 4]; CORNERS];
    polygon[0] = corner(-half, -half);
    polygon[1] = corner(half, -half);
    polygon[2] = corner(half, half);
    polygon[3] = corner(-half, half);
    let mut len = 4;
    for plane in &PLANES {
        len = clip(&mut polygon, len, plane);
        if len == 0 {
            return None;
        }
    }

    // Clipping leaves only points in front of the near plane, where `w` is positive.
    let screen = |p: &Clip| [p[0] / p[3], p[1] / p[3]];
    let [ax, ay] = screen(&polygon[0]);
    let (mut doubled, mut mx, mut my) = (0.0_f64, 0.0_f64, 0.0_f64);
    for edge in polygon[1..len].windows(2) {
        let [bx, by] = screen(&edge[0]);
        let [cx, cy] = screen(&edge[1]);
        let (bx, by, cx, cy) = (bx - ax, by - ay, cx - ax, cy - ay);
        let cross = bx * cy - by * cx;
        doubled += cross;
        mx += cross * (bx + cx);
        my += cross * (by + cy);
    }
    // The viewport spans two units each way, so its doubled area is 8.
    let coverage = doubled.abs() / 8.0;
    (coverage > MIN_COVERAGE).then(|| {
        let x = ax + mx / (3.0 * doubled);
        let y = ay + my / (3.0 * doubled);
        (x.hypot(y) as f32, coverage.min(1.0) as f32)
    })
}

/// Cuts the first `len` corners of a convex polygon to one side of `plane`, in place, before
/// the perspective divide. Returns how many corners remain.
fn clip(polygon: &mut [Clip; CORNERS], len: usize, plane: &Clip) -> usize {
    let side = |p: &Clip| plane[0] * p[0] + plane[1] * p[1] + plane[2] * p[2] + plane[3] * p[3];
    let inside = polygon[..len].iter().filter(|p| side(p) >= 0.0).count();
    if inside == 0 || inside == len {
        return inside;
    }
    let source = *polygon;
    let mut count = 0;
    let mut push = |point: Clip| {
        // Rounding can split a corner that lies on the plane into more coincident points than
        // fit. They enclose no area.
        if let Some(slot) = polygon.get_mut(count) {
            *slot = point;
            count += 1;
        }
    };
    let mut from = &source[len - 1];
    let mut before = side(from);
    for to in &source[..len] {
        let after = side(to);
        if (before >= 0.0) != (after >= 0.0) {
            let t = before / (before - after);
            push(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t));
        }
        if after >= 0.0 {
            push(*to);
        }
        (from, before) = (to, after);
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use litematica_render::camera::Camera;
    use std::f32::consts::FRAC_PI_2;

    fn view(camera: &Camera) -> View {
        View::from_camera(camera, false)
    }

    /// Looks straight down on the middle of column (0, 0), 128 blocks across at height 64.
    fn overhead(orthographic: bool) -> Camera {
        let mut camera = Camera::new();
        camera.set_world([7.5, 64.0, 7.5], 2048.0, orthographic);
        camera.set_orientation(0.0, FRAC_PI_2);
        camera
    }

    /// Flies above the middle of column (0, 0) with a right-angled lens, towards negative Z.
    fn flying(pitch: f32) -> View {
        let mut camera = overhead(false);
        camera.enter_flight(90.0);
        camera.set_orientation(0.0, pitch);
        view(&camera)
    }

    fn assert_close(actual: Option<(f32, f32)>, expected: (f32, f32), tolerance: f32) {
        let (distance, coverage) = actual.expect("the column is on screen");
        assert!(
            (distance - expected.0).abs() < tolerance && (coverage - expected.1).abs() < tolerance,
            "{:?} is not {expected:?}",
            (distance, coverage)
        );
    }

    #[test]
    fn height_changes_coverage_only_in_perspective() {
        let covered = (16.0_f32 / 128.0).powi(2);
        let perspective = view(&overhead(false));
        assert_close(
            footprint(&perspective, 8.0, 64.0, 8.0),
            (0.0, covered),
            1e-4,
        );
        let halfway = (64.0 + perspective.eye[1]) * 0.5;
        assert_close(
            footprint(&perspective, 8.0, halfway, 8.0),
            (0.0, 4.0 * covered),
            1e-4,
        );

        let parallel = view(&overhead(true));
        // A parallel view also shows terrain above the equivalent eye.
        for y in [64.0, halfway, parallel.eye[1] + 100.0] {
            assert_close(footprint(&parallel, 8.0, y, 8.0), (0.0, covered), 1e-4);
        }
    }

    #[test]
    fn distance_is_one_at_the_middle_of_every_edge() {
        for orthographic in [false, true] {
            let mut camera = overhead(orthographic);
            // The first real size refits the view, which also turns it.
            camera.resize(2.0, 1.0);
            camera.set_orientation(0.0, FRAC_PI_2);
            let view = view(&camera);
            let tall = f64::from(camera.span()) * 0.5;
            for (x, z) in [(tall * 2.0, 0.0), (0.0, tall)] {
                for sign in [-1.0, 1.0] {
                    // Half of the column is cut off, which leaves a strip 8 blocks deep.
                    let (distance, coverage) =
                        footprint(&view, 8.0 + sign * x, 64.0, 8.0 + sign * z).unwrap();
                    let inset = 4.0 / x.max(z);
                    assert!((f64::from(distance) - (1.0 - inset)).abs() < 1e-4);
                    let whole = footprint(&view, 8.0, 64.0, 8.0).unwrap().1;
                    assert!((coverage - whole * 0.5).abs() < 1e-4);
                }
            }
        }
    }

    #[test]
    fn distant_signed_coordinates_project_like_those_near_the_origin() {
        for orthographic in [false, true] {
            let at = |x: f32, z: f32| {
                let mut camera = Camera::new();
                camera.set_world([x, 64.0, z], 2048.0, orthographic);
                view(&camera)
            };
            let (x, z) = (-29_999_992.0_f64, 29_999_992.0_f64);
            let (near, far) = (at(8.0, 8.0), at(x as f32, z as f32));
            for dx in [-32.0, 0.0, 32.0] {
                for dz in [-32.0, 0.0, 32.0] {
                    let expected = footprint(&near, 8.0 + dx, 70.0, 8.0 + dz).unwrap();
                    assert_close(footprint(&far, x + dx, 70.0, z + dz), expected, 1e-5);
                }
            }
        }
    }

    #[test]
    fn a_column_around_the_eye_counts_only_what_is_in_front() {
        // Level, the ground two blocks down shows from depth 2 to the column's edge at 8.
        let level = flying(0.0);
        let ground = level.eye[1] - 2.0;
        assert_close(footprint(&level, 8.0, ground, 8.0), (0.625, 0.375), 1e-3);
        let down = flying(FRAC_PI_2);
        assert_close(footprint(&down, 8.0, ground, 8.0), (0.0, 1.0), 1e-3);
    }

    #[test]
    fn columns_out_of_sight_have_no_footprint() {
        let level = flying(0.0);
        let eye = level.eye[1];
        assert!(footprint(&level, 8.0, eye - 2.0, -24.0).is_some());
        // Behind the eye, beside the view, and below it.
        assert_eq!(footprint(&level, 8.0, eye - 2.0, 40.0), None);
        assert_eq!(footprint(&level, 168.0, eye - 2.0, -24.0), None);
        assert_eq!(footprint(&level, 8.0, eye - 100.0, -24.0), None);
        let down = view(&overhead(false));
        assert_eq!(footprint(&down, 8.0, down.eye[1] + 100.0, 8.0), None);
    }

    #[test]
    fn surfaces_seen_edge_on_have_no_footprint() {
        let level = flying(0.0);
        for z in [8.0, -24.0] {
            assert_eq!(footprint(&level, 8.0, level.eye[1], z), None);
        }
        let mut front = Camera::new();
        front.set_model_bounds([0.0; 3], [16.0; 3]);
        front.set_orthographic(true);
        front.set_orientation(0.0, 0.0);
        assert_eq!(footprint(&view(&front), 8.0, 10.0, 8.0), None);
    }
}
