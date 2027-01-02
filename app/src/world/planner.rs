//! View-dependent column requests. Residency outside this set is a cache,
//! not a request to unload a column when it leaves the screen.

use super::{Column, View, WIDTH, WORLD_LAYERS, focus_column};

const SIZE: f64 = WIDTH as f64;
const MARGIN: f32 = 2.0 * WIDTH as f32;

/// The radial cutoff applies to the nearest edge, not the centre of a
/// column. Keep distant source coordinates in f64 until after subtraction.
fn in_radius(x: f64, z: f64, radius_squared: f64) -> bool {
    let dx = (x.abs() - SIZE * 0.5).max(0.0);
    let dz = (z.abs() - SIZE * 0.5).max(0.0);
    dx * dx + dz * dz < radius_squared
}

/// Columns to request, most useful first: those in or near the view, then the rest of the
/// radius when `whole` is set.
pub(super) fn plan(
    view: &View,
    previous_focus: [f64; 3],
    radius: f32,
    whole: bool,
    resident: impl Fn(Column) -> bool,
) -> Vec<Column> {
    let (cx, cz) = focus_column(view.focus);
    let [fx, _, fz] = view.focus;
    let [ex, ey, ez] = view.eye;
    let radius_squared = f64::from(radius).powi(2);
    let range = (f64::from(radius) / SIZE).ceil() as i32;
    let near_eye = (ex - fx).powi(2) + (ez - fz).powi(2) <= radius_squared
        && (f64::from(WORLD_LAYERS.0) - 2.0 * SIZE..=f64::from(WORLD_LAYERS.1) + 2.0 * SIZE)
            .contains(&ey);
    let (mut vx, mut vz) = (fx - previous_focus[0], fz - previous_focus[2]);
    if vx == 0.0 && vz == 0.0 {
        vx = f64::from(view.forward[0]);
        vz = f64::from(view.forward[2]);
    }
    let speed = vx.hypot(vz).max(0.001);
    let (vx, vz) = (vx / speed, vz / speed);

    let mut candidates = Vec::with_capacity((2 * range + 1).pow(2) as usize);
    for dz in -range..=range {
        for dx in -range..=range {
            let column = (cx + dx, cz + dz);
            let x = (f64::from(column.0) + 0.5) * SIZE;
            let z = (f64::from(column.1) + 0.5) * SIZE;
            let (u, v) = (x - fx, z - fz);
            if !in_radius(u, v, radius_squared) {
                continue;
            }
            let mut distance = u * u + v * v;
            let tier = if dx == 0 && dz == 0 {
                0
            } else if near_eye && (x - ex).abs().max((z - ez).abs()) <= 1.5 * SIZE {
                distance = distance.min((x - ex).powi(2) + (z - ez).powi(2));
                1
            } else if dx.abs().max(dz.abs()) <= 1 {
                1
            } else {
                // Core's block centres are integers. Round the full column
                // outwards when converting to the renderer's source AABB.
                let intersects = |margin: f32| {
                    let lo = |p: f64| ((p - SIZE * 0.5 - 0.5) as f32).next_down() - margin;
                    let hi = |p: f64| ((p + SIZE * 0.5 - 0.5) as f32).next_up() + margin;
                    view.frustum.intersects_aabb(
                        [lo(x), WORLD_LAYERS.0 as f32 - 0.5, lo(z)],
                        [hi(x), WORLD_LAYERS.1 as f32 + 0.5, hi(z)],
                    )
                };
                if intersects(0.0) {
                    2
                } else if intersects(MARGIN) {
                    // Only bias speculative requests. Strafing or panning
                    // should prefetch the leading edge, not the look vector.
                    let ahead = (u * vx + v * vz).max(0.0);
                    distance -= 0.6 * ahead * ahead;
                    3
                } else if whole {
                    4
                } else {
                    continue;
                }
            };
            // Within a tier, retain a half-column lead for cached neighbours
            // so small camera movements don't swap equally useful chunks.
            let bias = if resident(column) { SIZE * 0.5 } else { 0.0 };
            candidates.push((tier, distance.sqrt() - bias, column));
        }
    }
    candidates.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    candidates
        .into_iter()
        .map(|(_, _, column)| column)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use litematica_render::camera::Camera;

    fn spectator(yaw: f32) -> View {
        let mut camera = Camera::new();
        camera.set_model_bounds([-120.0, -64.0, -120.0], [136.0, 192.0, 136.0]);
        camera.set_fov(28.0);
        camera.set_orientation(yaw, 0.0);
        camera.zoom(0.05);
        let eye = camera.eye_position().map(f64::from);
        View {
            focus: eye,
            eye,
            forward: camera.forward(),
            frustum: camera.frustum(),
        }
    }

    fn rank(plan: &[Column], column: Column) -> usize {
        plan.iter()
            .position(|&c| c == column)
            .expect("planned column")
    }

    #[test]
    fn widening_the_projection_requests_more_columns_without_moving_the_eye() {
        let mut camera = Camera::new();
        camera.set_orientation(0.0, 0.0);
        camera.set_fov(28.0);
        let eye = camera.eye_position().map(f64::from);
        let mut view = View {
            eye,
            focus: eye,
            forward: camera.forward(),
            frustum: camera.frustum(),
        };
        let narrow = plan(&view, eye, 128.0, false, |_| false);
        camera.resize(4.0, 1.0);
        view.frustum = camera.frustum();
        let wide = plan(&view, eye, 128.0, false, |_| false);
        let (x, z) = focus_column(eye);
        assert!(!narrow.contains(&(x + 4, z - 4)));
        assert!(wide.contains(&(x + 4, z - 4)));
        assert!(!wide.contains(&(x + 8, z - 8)));
    }

    #[test]
    fn altitude_does_not_reduce_the_horizontal_render_radius() {
        let mut view = spectator(0.0);
        let (x, z) = focus_column(view.focus);
        for y in [-1024.0, 64.0, 4096.0] {
            view.focus[1] = y;
            let wanted = plan(&view, view.focus, 64.0, false, |_| false);
            assert!(wanted.contains(&(x, z - 4)));
            assert!(!wanted.contains(&(x, z - 5)));
        }
    }

    #[test]
    fn turn_replaces_distant_requests_but_keeps_the_local_ring() {
        let north = spectator(0.0);
        let (x, z) = focus_column(north.focus);
        let wanted = plan(&north, north.focus, 96.0, false, |_| false);
        assert_eq!(wanted[0], (x, z));
        assert!(rank(&wanted, (x, z + 1)) < rank(&wanted, (x, z - 4)));
        assert!(rank(&wanted, (x, z - 4)) < rank(&wanted, (x, z + 2)));
        assert!(!wanted.contains(&(x, z + 4)));
        let south = spectator(std::f32::consts::PI);
        let (x, z) = focus_column(south.focus);
        let wanted = plan(&south, south.focus, 96.0, false, |_| false);
        assert!(wanted.contains(&(x, z + 4)));
        assert!(!wanted.contains(&(x, z - 4)));
    }

    #[test]
    fn sideways_motion_prefetches_the_leading_edge_after_visible_terrain() {
        let view = spectator(0.0);
        let [x, y, z] = view.focus;
        let (cx, cz) = focus_column(view.focus);
        for sign in [-1, 1] {
            let wanted = plan(&view, [x - f64::from(sign), y, z], 96.0, false, |_| false);
            let leading = rank(&wanted, (cx + 2 * sign, cz + 1));
            assert!(rank(&wanted, (cx, cz - 4)) < leading);
            assert!(leading < rank(&wanted, (cx - 2 * sign, cz + 1)));
        }
    }

    #[test]
    fn focus_stays_first_and_the_nearby_eye_has_priority_over_distant_terrain() {
        let mut view = spectator(0.0);
        let (x, z) = focus_column(view.eye);
        view.focus[2] -= 4.0 * SIZE;
        let wanted = plan(&view, view.focus, 96.0, false, |_| false);
        assert_eq!(wanted[0], (x, z - 4));
        assert!(rank(&wanted, (x, z)) < rank(&wanted, (x, z - 2)));
        assert!(!wanted.contains(&(x, z - 11)));
    }

    #[test]
    fn maximum_radius_clips_both_sides_of_distant_signed_coordinates() {
        let mut view = spectator(0.0);
        view.focus = [29_999_992.0, 64.0, -29_999_992.0];
        view.eye = view.focus;
        let (x, z) = (1_874_999, -1_875_000);
        let wanted = plan(&view, view.focus, 2048.0, true, |_| false);
        assert_eq!(wanted[0], (x, z));
        for sign in [-1, 1] {
            assert!(wanted.contains(&(x + sign * 128, z)));
            assert!(wanted.contains(&(x, z + sign * 128)));
            assert!(!wanted.contains(&(x + sign * 129, z)));
            assert!(!wanted.contains(&(x, z + sign * 129)));
            assert!(wanted.contains(&(x + sign * 128, z + 11)));
            assert!(!wanted.contains(&(x + sign * 128, z + 12)));
        }
    }

    #[test]
    fn render_circle_includes_partial_diagonal_columns_even_at_large_coordinates() {
        let mut view = spectator(0.0);
        view.focus = [29_999_999.99, 64.0, -30_000_000.01];
        assert_eq!(focus_column(view.focus), (1_874_999, -1_875_001));
        assert!(in_radius(24.0, 24.0, 32.0_f64.powi(2)));
        assert!(!in_radius(40.0, 0.0, 32.0_f64.powi(2)));
        assert_eq!(
            plan(&view, view.focus, 32.0, false, |_| false)[0],
            focus_column(view.focus)
        );
    }
}
