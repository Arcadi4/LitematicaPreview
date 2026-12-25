//! The sky geometry vanilla draws, for `gbuffers_skybasic` and `gbuffers_skytextured`.
//!
//! Positions are in player space: the camera at the origin, +x east, +y up, +z south. Every
//! shape is made of quads that wind counter-clockwise as seen from the camera.

use std::f32::consts::{PI, TAU};
use std::ops::Range;
use std::sync::LazyLock;

use crate::render::math::{Vec3, add3, cross3, mul3, normalize3, sub3};

/// Bytes per shader vertex.
const STRIDE: usize = 44;
const DISC_HEIGHT: f32 = 16.0;
const DISC_RADIUS: f32 = 512.0;
const DISC_SEGMENTS: u16 = 8;
const SUNSET_RADIUS: f32 = 120.0;
const SUNSET_SEGMENTS: u16 = 16;
/// Largest cosine of the sun's angle from the zenith at which the sky glows.
const SUNSET_REACH: f32 = 0.4;
/// Distance to the centres of the sun, the moon and the stars.
const CELESTIAL_RADIUS: f32 = 100.0;
const SUN_HALF: f32 = 30.0;
const MOON_HALF: f32 = 20.0;
/// Bounds the corners of the sun and the moon at any rotation.
const SPRITE_REACH: f32 = 109.0;
const STAR_REACH: f32 = 101.0;
const STAR_COUNT: usize = 1500;
/// Quads of everything but the stars.
const SHAPE_QUADS: usize = DISC_SEGMENTS as usize + SUNSET_SEGMENTS as usize / 2 + 2;

const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];

type Corners = [Vec3; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkyPart {
    Disc,
    Sunset,
    Stars,
    Void,
    Sun,
    Moon,
}

impl SkyPart {
    /// The part's `MC_RENDER_STAGE_*` value.
    fn stage(self) -> i32 {
        match self {
            Self::Disc => 1,
            Self::Sunset => 2,
            Self::Sun => 4,
            Self::Moon => 5,
            Self::Stars => 6,
            Self::Void => 7,
        }
    }
}

/// One draw of a [`SkyMesh`]. A vertex decodes to `origin + unorm * extent`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SkyDraw {
    pub part: SkyPart,
    /// The `renderStage` uniform.
    pub stage: i32,
    /// Whether `gbuffers_skytextured` draws it instead of `gbuffers_skybasic`.
    pub textured: bool,
    pub vertices: Range<u32>,
    pub origin: [f32; 3],
    pub extent: [f32; 3],
}

impl SkyDraw {
    /// The draw's range in [`SkyMesh::indices`].
    pub(crate) fn indices(&self) -> Range<u32> {
        self.vertices.start / 4 * 6..self.vertices.end / 4 * 6
    }
}

/// Draws are in drawing order. Indices count from the start of `bytes`, so the base vertex is 0.
#[derive(Debug)]
pub(crate) struct SkyMesh {
    pub bytes: Vec<u8>,
    pub indices: Vec<u16>,
    pub draws: Vec<SkyDraw>,
}

/// Everything the mesh depends on; equal frames have equal meshes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SkyFrame {
    /// Turns since noon, 0..1. This is `sunAngle - 0.25`, wrapped.
    pub sun_angle: f32,
    /// Degrees. Negative values lean the sun's path south.
    pub sun_path_rotation: f32,
    pub sky_color: [f32; 3],
    pub fog_color: [f32; 3],
    pub show: SkyFlags,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SkyFlags {
    /// The disc, the sunset and the void.
    pub sky: bool,
    pub stars: bool,
    pub sun: bool,
    pub moon: bool,
}

pub(crate) fn mesh(frame: &SkyFrame) -> SkyMesh {
    let show = frame.show;
    let turn = Turn::new(frame.sun_angle, frame.sun_path_rotation);
    let starlight = if show.stars {
        unorm8(star_brightness(frame.sun_angle))
    } else {
        0
    };
    let quads = SHAPE_QUADS + if starlight > 0 { STAR_COUNT } else { 0 };
    let mut mesh = SkyMesh {
        bytes: Vec::with_capacity(quads * 4 * STRIDE),
        indices: Vec::with_capacity(quads * 6),
        draws: Vec::with_capacity(6),
    };

    if show.sky {
        let [r, g, b] = frame.sky_color.map(unorm8);
        mesh.draw(
            SkyPart::Disc,
            DISC_RADIUS,
            disc(DISC_HEIGHT).map(|corners| Quad::plain(corners, [r, g, b, 255])),
        );
        if let Some(color) = sunset_color(frame.sun_angle) {
            mesh.draw(
                SkyPart::Sunset,
                SUNSET_RADIUS,
                sunset(frame.sun_angle, color),
            );
        }
    }
    if show.sun {
        let up = [0.0, CELESTIAL_RADIUS, 0.0];
        let corners = facing(up, [SUN_HALF, 0.0, 0.0], [0.0, 0.0, SUN_HALF]);
        let sun = Quad {
            corners: turn.corners(&corners),
            uv: [0.0, 0.0, 1.0, 1.0],
            colors: [WHITE; 4],
        };
        mesh.draw(SkyPart::Sun, SPRITE_REACH, [sun]);
    }
    if show.moon {
        let down = [0.0, -CELESTIAL_RADIUS, 0.0];
        let corners = facing(down, [-MOON_HALF, 0.0, 0.0], [0.0, 0.0, MOON_HALF]);
        let moon = Quad {
            corners: turn.corners(&corners),
            uv: [0.0, 0.0, 0.25, 0.5],
            colors: [WHITE; 4],
        };
        mesh.draw(SkyPart::Moon, SPRITE_REACH, [moon]);
    }
    if starlight > 0 {
        mesh.draw(
            SkyPart::Stars,
            STAR_REACH,
            STARS
                .iter()
                .map(|corners| Quad::plain(turn.corners(corners), [starlight; 4])),
        );
    }
    if show.sky {
        mesh.draw(
            SkyPart::Void,
            DISC_RADIUS,
            disc(-DISC_HEIGHT).map(|corners| Quad::plain(corners, BLACK)),
        );
    }
    mesh
}

impl SkyMesh {
    /// `reach` bounds the absolute value of every coordinate in `quads`.
    fn draw(&mut self, part: SkyPart, reach: f32, quads: impl IntoIterator<Item = Quad>) {
        let start = self.vertex_count();
        for quad in quads {
            self.quad(&quad, reach);
        }
        self.draws.push(SkyDraw {
            part,
            stage: part.stage(),
            textured: matches!(part, SkyPart::Sun | SkyPart::Moon),
            vertices: start..self.vertex_count(),
            origin: [-reach; 3],
            extent: [2.0 * reach; 3],
        });
    }

    fn vertex_count(&self) -> u32 {
        (self.bytes.len() / STRIDE) as u32
    }

    fn quad(&mut self, quad: &Quad, reach: f32) {
        let first = self.vertex_count() as u16;
        self.indices
            .extend([0, 1, 2, 0, 2, 3].map(|corner| first + corner));

        let [a, b, _, d] = quad.corners;
        let along_u = sub3(b, a);
        let normal = normalize3(cross3(along_u, sub3(d, a)));
        let [u0, v0, u1, v1] = quad.uv;

        let mut vertex = [0; STRIDE];
        vertex[16..20].copy_from_slice(&snorm8x4(normal, 0.0));
        vertex[24..28].copy_from_slice(&[0, 255, 255, 0]);
        vertex[28..32].copy_from_slice(&snorm8x4(normalize3(along_u), -1.0));
        vertex[32..34].copy_from_slice(&unorm16((u0 + u1) * 0.5));
        vertex[34..36].copy_from_slice(&unorm16((v0 + v1) * 0.5));
        vertex[40..44].copy_from_slice(&(-1i32).to_le_bytes());

        let uvs = [[u0, v0], [u1, v0], [u1, v1], [u0, v1]];
        for ((corner, uv), color) in quad.corners.iter().zip(uvs).zip(quad.colors) {
            for (axis, value) in corner.iter().enumerate() {
                let unorm = (value + reach) / (2.0 * reach);
                vertex[axis * 2..axis * 2 + 2].copy_from_slice(&unorm16(unorm));
            }
            vertex[8..12].copy_from_slice(&uv[0].to_le_bytes());
            vertex[12..16].copy_from_slice(&uv[1].to_le_bytes());
            vertex[20..24].copy_from_slice(&color);
            self.bytes.extend_from_slice(&vertex);
        }
    }
}

/// The first edge follows +U and the last one, reversed, follows +V.
struct Quad {
    corners: Corners,
    /// `[u0, v0, u1, v1]`
    uv: [f32; 4],
    colors: [[u8; 4]; 4],
}

impl Quad {
    fn plain(corners: Corners, color: [u8; 4]) -> Self {
        Self {
            corners,
            uv: [0.0; 4],
            colors: [color; 4],
        }
    }
}

/// The rotation of the celestial sphere: where it takes the x, y and z axes. The sun sits on
/// the y axis before it.
struct Turn([Vec3; 3]);

impl Turn {
    fn new(sun_angle: f32, sun_path_rotation: f32) -> Self {
        let (sin, cos) = (sun_angle * TAU).sin_cos();
        let (tilt_sin, tilt_cos) = sun_path_rotation.to_radians().sin_cos();
        Self([
            [0.0, tilt_sin, tilt_cos],
            [-sin, cos * tilt_cos, -cos * tilt_sin],
            [-cos, -sin * tilt_cos, sin * tilt_sin],
        ])
    }

    fn corners(&self, corners: &Corners) -> Corners {
        let [x, y, z] = self.0;
        corners.map(|v| add3(add3(mul3(x, v[0]), mul3(y, v[1])), mul3(z, v[2])))
    }
}

/// The quad `centre ± right ± down`. It faces the camera when `right × down` points from
/// `centre` to the origin.
fn facing(centre: Vec3, right: Vec3, down: Vec3) -> Corners {
    let top = sub3(centre, down);
    let bottom = add3(centre, down);
    [
        sub3(top, right),
        add3(top, right),
        add3(bottom, right),
        sub3(bottom, right),
    ]
}

/// A triangle fan as quads of two triangles each. `rim` takes an angle in radians, and
/// `segments` is even.
fn fan(centre: Vec3, segments: u16, rim: impl Fn(f32) -> Vec3) -> impl Iterator<Item = Corners> {
    (0..segments).step_by(2).map(move |first| {
        let at = |step: u16| rim(f32::from(step % segments) / f32::from(segments) * TAU);
        [centre, at(first), at(first + 1), at(first + 2)]
    })
}

fn disc(height: f32) -> impl Iterator<Item = Corners> {
    let across = DISC_RADIUS * height.signum();
    fan([0.0, height, 0.0], DISC_SEGMENTS, move |angle| {
        [across * angle.cos(), height, DISC_RADIUS * angle.sin()]
    })
}

/// Vanilla's glow while the sun is near the horizon.
fn sunset_color(sun_angle: f32) -> Option<[f32; 4]> {
    let height = (sun_angle * TAU).cos();
    (height.abs() <= SUNSET_REACH).then(|| {
        let day = height / SUNSET_REACH * 0.5 + 0.5;
        let alpha = 1.0 - (1.0 - (day * PI).sin()) * 0.99;
        [day * 0.3 + 0.7, day * day * 0.7 + 0.2, 0.2, alpha * alpha]
    })
}

/// A bowl around the camera, centred on the horizon below or above the sun. Like vanilla's,
/// it ignores `sunPathRotation`, which leaves sunrise due east and sunset due west.
fn sunset(sun_angle: f32, color: [f32; 4]) -> impl Iterator<Item = Quad> {
    let west = if (sun_angle * TAU).sin() < 0.0 {
        -1.0
    } else {
        1.0
    };
    let rise = 40.0 * color[3];
    let glow = color.map(unorm8);
    let rim = [glow[0], glow[1], glow[2], 0];
    fan(
        [-west * CELESTIAL_RADIUS, 0.0, 0.0],
        SUNSET_SEGMENTS,
        move |angle| {
            let (sin, cos) = angle.sin_cos();
            [
                -west * SUNSET_RADIUS * cos,
                rise * cos,
                west * SUNSET_RADIUS * sin,
            ]
        },
    )
    .map(move |corners| Quad {
        corners,
        uv: [0.0; 4],
        colors: [glow, rim, rim, rim],
    })
}

/// Vanilla's star brightness: 0 by day, 0.5 at night.
fn star_brightness(sun_angle: f32) -> f32 {
    let night = (0.75 - (sun_angle * TAU).cos() * 2.0).clamp(0.0, 1.0);
    night * night * 0.5
}

/// The stars before [`Turn`].
static STARS: LazyLock<Vec<Corners>> = LazyLock::new(|| {
    // SplitMix64, 24 bits per value.
    let mut state = 10_842u64;
    let mut random = move || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut bits = state;
        bits = (bits ^ (bits >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        bits = (bits ^ (bits >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((bits ^ (bits >> 31)) >> 40) as f32 / (1u32 << 24) as f32
    };
    (0..STAR_COUNT)
        .map(|_| {
            let height = random() * 2.0 - 1.0;
            let ring = (1.0 - height * height).sqrt();
            let (sin, cos) = (random() * TAU).sin_cos();
            let toward = [ring * cos, height, ring * sin];
            let east = [-sin, 0.0, cos];
            let down = cross3(east, toward);
            let half = 0.15 + random() * 0.1;
            let (roll_sin, roll_cos) = (random() * TAU).sin_cos();
            let (along, across) = (half * roll_cos, half * roll_sin);
            facing(
                mul3(toward, CELESTIAL_RADIUS),
                add3(mul3(east, along), mul3(down, across)),
                sub3(mul3(down, along), mul3(east, across)),
            )
        })
        .collect()
});

fn unorm8(value: f32) -> u8 {
    (value * 255.0).round() as u8
}

fn unorm16(value: f32) -> [u8; 2] {
    ((value * 65535.0).round() as u16).to_le_bytes()
}

fn snorm8x4([x, y, z]: Vec3, w: f32) -> [u8; 4] {
    [x, y, z, w].map(|value| ((value * 127.0).round() as i8).to_le_bytes()[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::math::dot3;

    const NOON: f32 = 0.0;
    const SUNSET: f32 = 0.25;
    const MIDNIGHT: f32 = 0.5;
    const SUNRISE: f32 = 0.75;
    const TOLERANCE: f32 = 0.02;

    fn frame(sun_angle: f32, sun_path_rotation: f32) -> SkyFrame {
        SkyFrame {
            sun_angle,
            sun_path_rotation,
            sky_color: [0.4, 0.6, 1.0],
            fog_color: [0.7, 0.8, 1.0],
            show: SkyFlags {
                sky: true,
                stars: true,
                sun: true,
                moon: true,
            },
        }
    }

    fn parts(mesh: &SkyMesh) -> Vec<SkyPart> {
        mesh.draws.iter().map(|draw| draw.part).collect()
    }

    fn find(mesh: &SkyMesh, part: SkyPart) -> &SkyDraw {
        mesh.draws.iter().find(|draw| draw.part == part).unwrap()
    }

    fn vertex(mesh: &SkyMesh, index: u32) -> &[u8] {
        &mesh.bytes[index as usize * STRIDE..][..STRIDE]
    }

    fn position(mesh: &SkyMesh, draw: &SkyDraw, index: u32) -> Vec3 {
        let bytes = vertex(mesh, index);
        std::array::from_fn(|axis| {
            let unorm = u16::from_le_bytes([bytes[axis * 2], bytes[axis * 2 + 1]]);
            draw.origin[axis] + f32::from(unorm) / 65535.0 * draw.extent[axis]
        })
    }

    fn uv(mesh: &SkyMesh, index: u32) -> [f32; 2] {
        let bytes = vertex(mesh, index);
        [8, 12].map(|at| f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()))
    }

    fn snorm(mesh: &SkyMesh, index: u32, offset: usize) -> Vec3 {
        let bytes = vertex(mesh, index);
        std::array::from_fn(|axis| f32::from(bytes[offset + axis] as i8) / 127.0)
    }

    fn positions(mesh: &SkyMesh, part: SkyPart) -> Vec<Vec3> {
        let draw = find(mesh, part);
        draw.vertices
            .clone()
            .map(|index| position(mesh, draw, index))
            .collect()
    }

    fn centre(corners: &[Vec3]) -> Vec3 {
        let sum = corners
            .iter()
            .fold([0.0; 3], |sum, corner| add3(sum, *corner));
        mul3(sum, 1.0 / corners.len() as f32)
    }

    fn length(v: Vec3) -> f32 {
        dot3(v, v).sqrt()
    }

    fn assert_near(actual: Vec3, expected: Vec3) {
        assert!(
            length(sub3(actual, expected)) < TOLERANCE,
            "{actual:?} is not {expected:?}"
        );
    }

    #[test]
    fn the_sun_follows_the_tilted_path_with_the_moon_opposite() {
        let (sin, cos) = 40f32.to_radians().sin_cos();
        for (angle, tilt, expected) in [
            (NOON, 0.0, [0.0, 100.0, 0.0]),
            (NOON, -40.0, [0.0, 100.0 * cos, 100.0 * sin]),
            (NOON, 40.0, [0.0, 100.0 * cos, -100.0 * sin]),
            (SUNRISE, 0.0, [100.0, 0.0, 0.0]),
            (SUNRISE, -40.0, [100.0, 0.0, 0.0]),
            (SUNSET, -40.0, [-100.0, 0.0, 0.0]),
        ] {
            let mesh = mesh(&frame(angle, tilt));
            assert_near(centre(&positions(&mesh, SkyPart::Sun)), expected);
            assert_near(
                centre(&positions(&mesh, SkyPart::Moon)),
                mul3(expected, -1.0),
            );
        }
    }

    #[test]
    fn decoded_positions_keep_their_radius() {
        let mesh = mesh(&frame(0.6, -25.0));
        for (part, half) in [(SkyPart::Sun, 30.0f32), (SkyPart::Moon, 20.0)] {
            let radius = (100.0f32 * 100.0 + 2.0 * half * half).sqrt();
            for corner in positions(&mesh, part) {
                assert!((length(corner) - radius).abs() < TOLERANCE, "{corner:?}");
            }
        }
        for corner in positions(&mesh, SkyPart::Stars) {
            assert!((length(corner) - 100.0).abs() < TOLERANCE, "{corner:?}");
        }
        for (part, height) in [(SkyPart::Disc, 16.0), (SkyPart::Void, -16.0)] {
            for quad in positions(&mesh, part).chunks(4) {
                assert_near(quad[0], [0.0, height, 0.0]);
                for [x, y, z] in &quad[1..] {
                    assert!((x.hypot(*z) - 512.0).abs() < TOLERANCE);
                    assert!((y - height).abs() < TOLERANCE);
                }
            }
        }
    }

    #[test]
    fn stars_shine_only_at_night() {
        assert!(!parts(&mesh(&frame(NOON, 0.0))).contains(&SkyPart::Stars));

        let brightness = |angle| {
            let mesh = mesh(&frame(angle, 0.0));
            vertex(&mesh, find(&mesh, SkyPart::Stars).vertices.start)[20]
        };
        assert!(brightness(SUNSET) > 0);
        assert!(brightness(SUNSET) < brightness(MIDNIGHT));
    }

    #[test]
    fn the_sunset_glows_beside_a_low_sun_and_fades_at_its_rim() {
        for angle in [NOON, MIDNIGHT] {
            assert!(!parts(&mesh(&frame(angle, 0.0))).contains(&SkyPart::Sunset));
        }
        for (angle, east) in [(SUNRISE, 1.0), (SUNSET, -1.0)] {
            let mesh = mesh(&frame(angle, 0.0));
            let draw = find(&mesh, SkyPart::Sunset);
            for index in draw.vertices.clone() {
                let alpha = vertex(&mesh, index)[23];
                if (index - draw.vertices.start).is_multiple_of(4) {
                    assert_near(position(&mesh, draw, index), [100.0 * east, 0.0, 0.0]);
                    assert!(alpha > 0);
                } else {
                    assert_eq!(alpha, 0);
                }
            }
        }
    }

    #[test]
    fn flags_drop_their_draws_and_keep_the_order() {
        use SkyPart::{Disc, Moon, Stars, Sun, Sunset, Void};
        let all = frame(SUNSET, 0.0);
        let shown = |change: fn(&mut SkyFlags)| {
            let mut frame = all;
            change(&mut frame.show);
            parts(&mesh(&frame))
        };
        assert_eq!(shown(|_| ()), [Disc, Sunset, Sun, Moon, Stars, Void]);
        assert_eq!(shown(|show| show.sky = false), [Sun, Moon, Stars]);
        assert_eq!(
            shown(|show| show.sun = false),
            [Disc, Sunset, Moon, Stars, Void]
        );
        assert_eq!(
            shown(|show| show.moon = false),
            [Disc, Sunset, Sun, Stars, Void]
        );
        assert_eq!(
            shown(|show| show.stars = false),
            [Disc, Sunset, Sun, Moon, Void]
        );
    }

    #[test]
    fn every_triangle_and_normal_faces_the_camera() {
        for angle in [NOON, 0.2, SUNSET, 0.3, MIDNIGHT, 0.7, SUNRISE, 0.9] {
            let mesh = mesh(&frame(angle, -25.0));
            for draw in &mesh.draws {
                let range = draw.indices();
                let indices = &mesh.indices[range.start as usize..range.end as usize];
                assert_eq!(indices.len(), draw.vertices.len() / 4 * 6);
                for triangle in indices.chunks(3) {
                    let [a, b, c] = [0, 1, 2].map(|corner| {
                        let index = u32::from(triangle[corner]);
                        assert!(draw.vertices.contains(&index));
                        position(&mesh, draw, index)
                    });
                    let front = cross3(sub3(b, a), sub3(c, a));
                    let normal = snorm(&mesh, u32::from(triangle[0]), 16);
                    assert!(dot3(front, a) < 0.0, "{:?} at {angle}", draw.part);
                    assert!(dot3(normal, a) < 0.0, "{:?} at {angle}", draw.part);
                }
            }
        }
    }

    #[test]
    fn sprite_tangent_frames_follow_the_texture() {
        let mesh = mesh(&frame(0.1, -25.0));
        for part in [SkyPart::Sun, SkyPart::Moon] {
            let draw = find(&mesh, part);
            let first = draw.vertices.start;
            let normal = snorm(&mesh, first, 16);
            let tangent = snorm(&mesh, first, 28);
            let handedness = f32::from(vertex(&mesh, first)[31] as i8) / 127.0;
            let bitangent = mul3(cross3(tangent, normal), handedness);
            for index in draw.vertices.clone().skip(1) {
                let edge = sub3(position(&mesh, draw, index), position(&mesh, draw, first));
                let [u, v] = uv(&mesh, index);
                let [first_u, first_v] = uv(&mesh, first);
                assert_eq!(dot3(edge, tangent) > 1.0, u > first_u);
                assert_eq!(dot3(edge, bitangent) > 1.0, v > first_v);
            }
        }
    }
}
