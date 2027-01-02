//! View-dependent column requests. Residency outside this set is a cache,
//! not a request to unload a column when it leaves the screen.

mod projection;

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::{Column, View, WIDTH, WORLD_LAYERS, focus_column};

const SIZE: f64 = WIDTH as f64;
const MARGIN: f32 = 2.0 * WIDTH as f32;
const LOWEST: f32 = WORLD_LAYERS.0 as f32 - 0.5;
const HIGHEST: f32 = WORLD_LAYERS.1 as f32 + 0.5;
/// Cost of a resident column relative to a missing one. Small camera movements then don't swap
/// equally useful columns, and a trail of resident ones can't pull the plan far outwards.
const RESIDENT_COST: f32 = 0.9;
/// The same for ground while an orbit turns about a fixed focus. What leaves the screen then
/// returns within a revolution, but still ranks by distance, so it can't hold off terrain that
/// comes into view near the focus.
const TURNING_COST: f32 = 0.8;
/// Planned columns among the eight around a gap. A straight front touches at most four, so
/// filling gaps never moves the front itself.
const GAP_CONTACTS: u8 = 5;

/// Most useful first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    /// Around the focus and, in flight, below the eye and on the way there.
    Local,
    /// Terrain on screen, and resident columns beside it that are likely to return.
    Ground,
    /// Just off screen where the focus is heading.
    Lead,
    /// In the frustum, but only terrain far above or below the expected surface would show.
    Relief,
    /// Just outside the frustum.
    Edge,
    /// The remaining radius.
    Rest,
}

impl Tier {
    /// Tiers of a phase share one region. A later phase waits for every component of it.
    fn phase(self) -> Self {
        self.max(Self::Relief)
    }
}

struct Candidate {
    tier: Tier,
    cost: f32,
    column: Column,
    slot: usize,
}

/// The radial cutoff applies to the nearest edge, not the centre of a
/// column. Keep distant source coordinates in f64 until after subtraction.
fn in_radius(x: f64, z: f64, radius_squared: f64) -> bool {
    let dx = (x.abs() - SIZE * 0.5).max(0.0);
    let dz = (z.abs() - SIZE * 0.5).max(0.0);
    dx * dx + dz * dz < radius_squared
}

fn centre((x, z): Column) -> [f64; 2] {
    [x, z].map(|p| (f64::from(p) + 0.5) * SIZE)
}

/// Horizontal direction of travel, at most one long. Resting flight heads where it looks.
fn heading(view: &View, previous_focus: [f64; 3]) -> [f64; 2] {
    let mut heading = [
        view.focus[0] - previous_focus[0],
        view.focus[2] - previous_focus[2],
    ];
    if heading == [0.0; 2] && view.flight {
        heading = [f64::from(view.forward[0]), f64::from(view.forward[2])];
    }
    let length = heading[0].hypot(heading[1]).max(0.001);
    heading.map(|p| p / length)
}

/// Distance of `[u, v]` from the segment between the origin and `end`.
fn distance_to_path([u, v]: [f64; 2], [x, z]: [f64; 2]) -> f64 {
    let length_squared = (x * x + z * z).max(f64::MIN_POSITIVE);
    let along = ((u * x + v * z) / length_squared).clamp(0.0, 1.0);
    (u - along * x).hypot(v - along * z)
}

/// Columns to request, most useful first: those in or near the view, then the rest of the
/// radius when `whole` is set.
///
/// The plan grows outwards from the focus, each column beside an earlier one, so that cutting
/// its end off peels the rim. It only jumps to columns that nothing connects to the focus.
///
/// `height` is the surface at the centre of a column, where known. Others are expected at the
/// height of the focus.
pub(super) fn plan(
    view: &View,
    previous_focus: [f64; 3],
    radius: f32,
    whole: bool,
    resident: impl Fn(Column) -> bool,
    height: impl Fn(Column) -> Option<f64>,
) -> Vec<Column> {
    let focus = focus_column(view.focus);
    let [fx, fy, fz] = view.focus;
    let [ex, ey, ez] = view.eye;
    let radius_squared = f64::from(radius).powi(2);
    let range = (f64::from(radius) / SIZE).ceil() as i32;
    let near_eye = (ex - fx).powi(2) + (ez - fz).powi(2) <= radius_squared
        && (f64::from(WORLD_LAYERS.0) - 2.0 * SIZE..=f64::from(WORLD_LAYERS.1) + 2.0 * SIZE)
            .contains(&ey);
    // An orbiting eye swings far around the terrain it looks at, so only flight loads below it.
    let eye = (view.flight && near_eye).then_some([ex - fx, ez - fz]);
    let turning = !view.flight && view.focus == previous_focus;
    let frustum = view.frame.frustum();
    let [hx, hz] = heading(view, previous_focus);
    let surface = |column| height(column).unwrap_or(fy);
    let footprint = |column, y| {
        let [x, z] = centre(column);
        projection::footprint(view, x, y, z)
    };
    let typical = footprint(focus, surface(focus)).map(|(_, area)| area);

    // A border around the radius gives every candidate eight neighbours.
    let side = (2 * range + 3) as usize;
    let mut candidates = Vec::with_capacity((2 * range + 1).pow(2) as usize);
    for dz in -range..=range {
        for dx in -range..=range {
            let column = (focus.0 + dx, focus.1 + dz);
            let [x, z] = centre(column);
            let (u, v) = (x - fx, z - fz);
            if !in_radius(u, v, radius_squared) {
                continue;
            }
            let slot = (dz + range + 1) as usize * side + (dx + range + 1) as usize;
            let distance = eye.map_or_else(|| u.hypot(v), |eye| distance_to_path([u, v], eye));
            let local = dx.abs().max(dz.abs()) <= 1
                || eye.is_some_and(|[x, z]| {
                    (u - x).abs().max((v - z).abs()) <= 1.5 * SIZE || distance <= 0.75 * SIZE
                });
            if local {
                candidates.push(Candidate {
                    tier: Tier::Local,
                    cost: distance as f32,
                    column,
                    slot,
                });
                continue;
            }

            // Core's block centres are integers. Round the full column
            // outwards when converting to the renderer's source AABB.
            let intersects = |low: f32, high: f32, margin: f32| {
                let lo = |p: f64| ((p - SIZE * 0.5 - 0.5) as f32).next_down() - margin;
                let hi = |p: f64| ((p + SIZE * 0.5 - 0.5) as f32).next_up() + margin;
                frustum.intersects_aabb([lo(x), low - margin, lo(z)], [hi(x), high + margin, hi(z)])
            };
            let close = intersects(LOWEST, HIGHEST, MARGIN);
            if !close && !whole {
                continue;
            }
            let held = resident(column);
            let mut cost = distance as f32;
            let tier = if close {
                let y = surface(column);
                let near = |margin| intersects(y as f32, y as f32, margin);
                let shown = footprint(column, y);
                let in_frustum = shown.is_some() || intersects(LOWEST, HIGHEST, 0.0);
                let ahead = u * hx + v * hz;
                // Level flight sees surfaces edge-on, and a resident column at the screen's
                // border is likely to return. Neither needs a footprint to count as ground.
                // A turn sweeps the border sideways, out of the frustum, so it keeps more.
                let unseen_ground = || {
                    if view.flight {
                        in_frustum
                    } else if turning {
                        held && near(MARGIN)
                    } else {
                        held && in_frustum && near(WIDTH as f32)
                    }
                };
                if shown.is_some() || unseen_ground() {
                    let (offset, coverage) = match shown {
                        Some((offset, area)) => (
                            offset,
                            typical.map_or(0.5, |typical| area / (area + typical)),
                        ),
                        None if view.flight => (1.0, 0.5),
                        None => (2.0, 0.0),
                    };
                    // Bounded, so that the plan stays compact however oblique the view is.
                    cost *= 1.0 + 0.5 * (offset - coverage);
                    Tier::Ground
                } else if ahead > 0.0 && near(MARGIN) {
                    cost -= 0.5 * ahead as f32;
                    Tier::Lead
                } else if in_frustum {
                    Tier::Relief
                } else {
                    Tier::Edge
                }
            } else {
                Tier::Rest
            };
            if held {
                cost *= if turning && tier == Tier::Ground {
                    TURNING_COST
                } else {
                    RESIDENT_COST
                };
            }
            candidates.push(Candidate {
                tier,
                cost,
                column,
                slot,
            });
        }
    }
    candidates.sort_unstable_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| a.cost.total_cmp(&b.cost))
            .then_with(|| a.column.cmp(&b.column))
    });
    let middle = (range + 1) as usize;
    grow(&candidates, side, middle * side + middle)
}

/// Orders `ranked` as a region growing from the slot `start`, always by the best column beside
/// it. Slots index a square grid, `side` wide, whose border stays empty.
fn grow(ranked: &[Candidate], side: usize, start: usize) -> Vec<Column> {
    /// Also marks slots without a candidate.
    const PLANNED: u32 = u32::MAX;
    let mut ranks = vec![PLANNED; side * side];
    for (rank, candidate) in ranked.iter().enumerate() {
        ranks[candidate.slot] = rank as u32;
    }
    let mut contacts = vec![0_u8; ranks.len()];
    let mut queued = vec![false; ranks.len()];
    // Gaps come first, as `false` sorts before `true`.
    let mut frontier = BinaryHeap::new();
    let mut plan = Vec::with_capacity(ranked.len());
    let mut best = 0;
    let mut next = ranks[start] as usize;
    loop {
        let Candidate { slot, column, .. } = ranked[next];
        ranks[slot] = PLANNED;
        plan.push(column);
        let (above, below) = (slot - side, slot + side);
        for (at, beside) in [
            (above - 1, false),
            (above, true),
            (above + 1, false),
            (slot - 1, true),
            (slot + 1, true),
            (below - 1, false),
            (below, true),
            (below + 1, false),
        ] {
            let rank = ranks[at];
            if rank == PLANNED {
                continue;
            }
            contacts[at] += 1;
            if contacts[at] == GAP_CONTACTS && ranked[rank as usize].tier.phase() == Tier::Relief {
                frontier.push(Reverse((false, rank)));
            } else if beside && !queued[at] {
                queued[at] = true;
                frontier.push(Reverse((true, rank)));
            }
        }

        let planned = |rank: usize| ranks[ranked[rank].slot] == PLANNED;
        while best < ranked.len() && planned(best) {
            best += 1;
        }
        if best == ranked.len() {
            return plan;
        }
        while frontier
            .peek()
            .is_some_and(|&Reverse((_, rank))| planned(rank as usize))
        {
            frontier.pop();
        }
        let phase = ranked[best].tier.phase();
        next = match frontier.peek() {
            Some(&Reverse((_, rank))) if ranked[rank as usize].tier.phase() <= phase => {
                frontier.pop();
                rank as usize
            }
            _ => best,
        };
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

    use super::*;
    use litematica_render::camera::Camera;

    fn view(camera: &Camera, flight: bool) -> View {
        View::from_camera(camera, flight)
    }

    fn spectator(yaw: f32) -> View {
        let mut camera = Camera::new();
        camera.set_model_bounds([-120.0, -64.0, -120.0], [136.0, 192.0, 136.0]);
        camera.set_fov(28.0);
        camera.set_orientation(yaw, 0.0);
        camera.zoom(0.05);
        View {
            focus: camera.eye64(),
            ..view(&camera, true)
        }
    }

    /// Orbits column (0, 0) from 600 blocks away, about 34 columns beside it.
    fn far_orbit(yaw: f32) -> View {
        let mut camera = Camera::new();
        camera.set_world([8.0, 64.0, 8.0], 1024.0, false);
        camera.set_orientation(yaw, 25.0_f32.to_radians());
        camera.zoom(300.0 / camera.span());
        view(&camera, false)
    }

    /// Looks straight down on column (0, 0), about 20 columns across.
    fn overhead(orthographic: bool) -> View {
        let mut camera = Camera::new();
        camera.set_world([8.0, 64.0, 8.0], 2048.0, orthographic);
        camera.set_orientation(0.0, FRAC_PI_2);
        camera.zoom(2.5);
        view(&camera, false)
    }

    fn rank(plan: &[Column], column: Column) -> usize {
        plan.iter()
            .position(|&c| c == column)
            .expect("planned column")
    }

    /// Whether flat ground at the height of the focus shows in `column`.
    fn on_screen(view: &View, column: Column) -> bool {
        let [x, z] = centre(column);
        projection::footprint(view, x, view.focus[1], z).is_some()
    }

    fn beside((x, z): Column) -> [Column; 4] {
        [(x + 1, z), (x - 1, z), (x, z + 1), (x, z - 1)]
    }

    /// Every prefix up to `len` must be one region without a hole.
    fn assert_prefixes_are_solid(plan: &[Column], len: usize) {
        let mut planned = HashSet::from([plan[0]]);
        for &column in &plan[1..len] {
            assert!(
                beside(column).iter().any(|c| planned.contains(c)),
                "{column:?} is detached"
            );
            planned.insert(column);
            for gap in beside(column) {
                assert!(
                    planned.contains(&gap) || beside(gap).iter().any(|c| !planned.contains(c)),
                    "{gap:?} is a hole"
                );
            }
        }
    }

    #[test]
    fn widening_the_projection_requests_more_columns_without_moving_the_eye() {
        let mut camera = Camera::new();
        camera.set_orientation(0.0, 0.0);
        camera.set_fov(28.0);
        let eye = camera.eye64();
        let snapshot = |camera: &Camera| View {
            focus: eye,
            ..view(camera, true)
        };
        let narrow = plan(&snapshot(&camera), eye, 128.0, false, |_| false, |_| None);
        camera.resize(4.0, 1.0);
        let wide = plan(&snapshot(&camera), eye, 128.0, false, |_| false, |_| None);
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
            let wanted = plan(&view, view.focus, 64.0, false, |_| false, |_| None);
            assert!(wanted.contains(&(x, z - 4)));
            assert!(!wanted.contains(&(x, z - 5)));
        }
    }

    #[test]
    fn turn_replaces_distant_requests_but_keeps_the_local_ring() {
        let north = spectator(0.0);
        let (x, z) = focus_column(north.focus);
        let wanted = plan(&north, north.focus, 96.0, false, |_| false, |_| None);
        assert_eq!(wanted[0], (x, z));
        assert!(rank(&wanted, (x, z + 1)) < rank(&wanted, (x, z - 4)));
        assert!(rank(&wanted, (x, z - 4)) < rank(&wanted, (x, z + 2)));
        assert!(!wanted.contains(&(x, z + 4)));
        let south = spectator(PI);
        let (x, z) = focus_column(south.focus);
        let wanted = plan(&south, south.focus, 96.0, false, |_| false, |_| None);
        assert!(wanted.contains(&(x, z + 4)));
        assert!(!wanted.contains(&(x, z - 4)));
    }

    #[test]
    fn sideways_motion_prefetches_the_leading_edge_after_visible_terrain() {
        let view = spectator(0.0);
        let [x, y, z] = view.focus;
        let (cx, cz) = focus_column(view.focus);
        for sign in [-1, 1] {
            let previous = [x - f64::from(sign), y, z];
            let wanted = plan(&view, previous, 96.0, false, |_| false, |_| None);
            let leading = rank(&wanted, (cx + 2 * sign, cz + 1));
            assert!(rank(&wanted, (cx, cz - 4)) < leading);
            assert!(leading < rank(&wanted, (cx - 2 * sign, cz + 1)));
        }
    }

    #[test]
    fn panning_an_orbit_prefetches_ahead_without_reordering_visible_terrain() {
        let view = overhead(true);
        let [x, y, z] = view.focus;
        let still = plan(&view, view.focus, 320.0, false, |_| false, |_| None);
        let shown = still.iter().filter(|&&c| on_screen(&view, c)).count();
        for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
            let previous = [x - f64::from(dx), y, z - f64::from(dz)];
            let mut panned = plan(&view, previous, 320.0, false, |_| false, |_| None);
            assert_eq!(panned[..shown], still[..shown]);
            let leading = rank(&panned, (11 * dx, 11 * dz));
            assert!(shown <= leading);
            assert!(leading < rank(&panned, (-11 * dx, -11 * dz)));
            // Motion changes the order, not how much is requested.
            let mut still = still.clone();
            still.sort_unstable();
            panned.sort_unstable();
            assert_eq!(panned, still);
        }
    }

    #[test]
    fn flight_loads_the_focus_then_the_way_to_the_eye_before_distant_terrain() {
        let mut view = spectator(0.0);
        let (x, z) = focus_column(view.eye);
        view.focus[2] -= 4.0 * SIZE;
        let wanted = plan(&view, view.focus, 96.0, false, |_| false, |_| None);
        assert_eq!(wanted[0], (x, z - 4));
        let distant = rank(&wanted, (x, z - 6));
        for near in [(x, z - 2), (x, z), (x - 1, z), (x + 1, z), (x, z + 1)] {
            assert!(rank(&wanted, near) < distant, "{near:?}");
        }
        assert!(!wanted.contains(&(x, z - 11)));
        assert_prefixes_are_solid(&wanted, distant);
    }

    #[test]
    fn only_flight_loads_terrain_below_a_distant_eye() {
        for turn in 0..8 {
            let mut view = far_orbit(turn as f32 * FRAC_PI_4);
            let eye = focus_column(view.eye);
            let orbit = plan(&view, view.focus, 640.0, false, |_| false, |_| None);
            assert_eq!(orbit[0], (0, 0));
            assert!(
                orbit[..150].iter().all(|(x, z)| x * x + z * z <= 81),
                "turn {turn} leaves the target"
            );
            let last_shown = orbit.iter().rposition(|&c| on_screen(&view, c)).unwrap();
            assert!(last_shown < rank(&orbit, eye), "turn {turn}");

            view.flight = true;
            let flight = plan(&view, view.focus, 640.0, false, |_| false, |_| None);
            assert!(rank(&flight, eye) < 80, "turn {turn}");
        }
    }

    #[test]
    fn a_small_orbit_keeps_the_resident_columns_at_a_fixed_budget() {
        const BUDGET: usize = 200;
        let before = far_orbit(0.0);
        let wanted = plan(&before, before.focus, 640.0, false, |_| false, |_| None);
        let held: HashSet<Column> = wanted[..BUDGET].iter().copied().collect();
        let after = far_orbit(10.0_f32.to_radians());
        let resident = |column: Column| held.contains(&column);
        let wanted = plan(&after, after.focus, 640.0, false, resident, |_| None);
        let kept = wanted[..BUDGET]
            .iter()
            .filter(|&c| held.contains(c))
            .count();
        assert!(kept >= BUDGET - 2, "kept {kept}");
    }

    #[test]
    fn resident_columns_win_near_ties_but_do_not_lead_outwards() {
        let view = overhead(true);
        for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
            let at = |distance: i32| (dx * distance, dz * distance);
            for (held, missing, wins) in [(5, -5, true), (7, -5, false)] {
                let resident = |column: Column| column == at(held);
                let wanted = plan(&view, view.focus, 320.0, false, resident, |_| None);
                let first = rank(&wanted, at(held)) < rank(&wanted, at(missing));
                assert_eq!(first, wins, "{held} against {missing}");
            }
        }
    }

    #[test]
    fn central_and_large_columns_come_first_at_equal_distance() {
        for (width, height) in [(2.0, 1.0), (1.0, 2.0)] {
            let mut camera = Camera::new();
            camera.set_world([8.0, 64.0, 8.0], 2048.0, true);
            // The first real size refits the view, which also turns it.
            camera.resize(width, height);
            camera.set_orientation(0.0, FRAC_PI_2);
            camera.zoom(3.0);
            let view = view(&camera, false);
            let wanted = plan(&view, view.focus, 256.0, false, |_| false, |_| None);
            for sign in [-1, 1] {
                let across = rank(&wanted, (4 * sign, 0));
                let along = rank(&wanted, (0, 4 * sign));
                assert_eq!(across < along, width > height);
            }
        }
        // The eye is towards positive Z, where perspective enlarges the ground.
        let view = far_orbit(0.0);
        let wanted = plan(&view, view.focus, 640.0, false, |_| false, |_| None);
        assert!(rank(&wanted, (0, 8)) < rank(&wanted, (0, -8)));
    }

    #[test]
    fn gaps_without_a_footprint_fill_before_the_rim_extends() {
        let view = overhead(false);
        let gap = |(x, z): Column| (2..=4).contains(&x) && (-1..=1).contains(&z);
        // A surface above the eye never projects.
        let height = |column| gap(column).then_some(view.eye[1] + 100.0);
        let wanted = plan(&view, view.focus, 256.0, false, |_| false, height);
        let filled = wanted.iter().rposition(|&c| gap(c)).unwrap();
        for rim in [(-7, 0), (7, 0), (0, -7), (0, 7)] {
            assert!(on_screen(&view, rim));
            assert!(filled < rank(&wanted, rim), "{rim:?}");
        }
    }

    #[test]
    fn terrain_seen_edge_on_is_not_starved_by_resident_columns_behind_it() {
        let view = spectator(0.0);
        let (x, z) = focus_column(view.focus);
        let resident = |column: Column| column.1 <= z - 9;
        let height = |column| resident(column).then_some(view.eye[1] - 10.0);
        assert!(!on_screen(&view, (x, z - 6)));
        let wanted = plan(&view, view.focus, 384.0, false, resident, height);
        assert!(rank(&wanted, (x, z - 6)) < rank(&wanted, (x, z - 12)));
    }

    #[test]
    fn every_budget_holds_one_solid_region_whatever_is_resident() {
        let mut camera = Camera::new();
        camera.set_world([8.0, 64.0, 8.0], 1024.0, false);
        camera.zoom(2.5);
        let orbit = view(&camera, false);
        for (view, len) in [(orbit, 250), (spectator(0.0), 180)] {
            let (x, z) = focus_column(view.focus);
            let trail = |column: Column| column.0 > x && (column.1 - z).abs() <= 2;
            let scattered = |column: Column| (column.0 + column.1) % 2 == 0;
            let residents: [&dyn Fn(Column) -> bool; 3] = [&|_| false, &trail, &scattered];
            for resident in residents {
                let wanted = plan(&view, view.focus, 384.0, false, resident, |_| None);
                assert_prefixes_are_solid(&wanted, len);
            }
        }
    }

    #[test]
    fn disconnected_visible_terrain_precedes_the_rest_of_the_radius() {
        const RADIUS: f32 = 320.0;
        let mut view = spectator(0.0);
        view.flight = false;
        let (x, z) = focus_column(view.eye);
        // The focus is behind the eye, out of view.
        view.focus[2] += 8.0 * SIZE;
        let visible = plan(&view, view.focus, RADIUS, false, |_| false, |_| None);
        assert_eq!(visible[0], (x, z + 8));
        assert!(visible.contains(&(x, z - 11)));
        assert!(!visible.contains(&(x, z + 6)));

        let whole = plan(&view, view.focus, RADIUS, true, |_| false, |_| None);
        assert!(rank(&whole, (x, z - 11)) < rank(&whole, (x, z + 6)));
        let unique: HashSet<Column> = whole.iter().copied().collect();
        assert_eq!(unique.len(), whole.len());
        let expected = (-21..=21)
            .flat_map(|dx| (-21..=21).map(move |dz| (x + dx, z + 8 + dz)))
            .filter(|&column| {
                let [cx, cz] = centre(column);
                in_radius(
                    cx - view.focus[0],
                    cz - view.focus[2],
                    f64::from(RADIUS).powi(2),
                )
            })
            .count();
        assert_eq!(whole.len(), expected);
    }

    #[test]
    fn maximum_radius_clips_both_sides_of_distant_signed_coordinates() {
        let mut view = spectator(0.0);
        view.focus = [29_999_992.0, 64.0, -29_999_992.0];
        view.eye = view.focus;
        let (x, z) = (1_874_999, -1_875_000);
        let wanted = plan(&view, view.focus, 2048.0, true, |_| false, |_| None);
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
            plan(&view, view.focus, 32.0, false, |_| false, |_| None)[0],
            focus_column(view.focus)
        );
    }
}
