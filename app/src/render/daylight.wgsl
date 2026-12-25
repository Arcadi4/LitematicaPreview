// Positions are in blocks around the orbit's centre. The orbit starts in the
// east (+X) and passes `noon`, like `sun::direction`.

struct Daylight {
    view_projection: mat4x4<f32>,
    // Half the view's width and height at distance 1, then seconds and pixels per point.
    right: vec4<f32>,
    up: vec4<f32>,
    // View direction, pointer glow.
    forward: vec4<f32>,
    // Eye, orbit radius. A radius of zero marks the sky of a streamed world, which has no eye:
    // `x` is 1 with clouds underfoot and 0 with open haze there.
    eye: vec4<f32>,
    // Orbit centre relative to the render origin, sun angle.
    centre: vec4<f32>,
    // Direction at noon, corner radius in points.
    noon: vec4<f32>,
    // Size in pixels, first and last selectable angle.
    screen: vec4<f32>,
};

@group(0) @binding(0) var<uniform> day: Daylight;

const TAU: f32 = 6.2831853;
const PIECES: f32 = 192.0;
const HOUR: f32 = 0.2617994;

fn toward(angle: f32) -> vec3<f32> {
    return cos(angle) * vec3<f32>(1.0, 0.0, 0.0) + sin(angle) * day.noon.xyz;
}

fn clip(position: vec3<f32>) -> vec4<f32> {
    return day.view_projection * vec4<f32>(position + day.centre.xyz, 1.0);
}

// 0 with the sun low, 1 from mid-morning to mid-afternoon.
fn height_of_day() -> f32 {
    return smoothstep(0.2, 0.62, toward(day.centre.w).y);
}

fn sun_color() -> vec3<f32> {
    return mix(vec3<f32>(1.0, 0.52, 0.22), vec3<f32>(1.0, 0.94, 0.80), height_of_day());
}

fn hash(p: vec2<f32>) -> f32 {
    var v = fract(vec3<f32>(p.xyx) * vec3<f32>(0.1031, 0.1030, 0.0973));
    v += dot(v, v.yzx + 33.33);
    return fract((v.x + v.y) * v.z);
}

fn smooth_noise(p: vec2<f32>) -> f32 {
    let cell = floor(p);
    let f = smoothstep(vec2<f32>(0.0), vec2<f32>(1.0), p - cell);
    return mix(
        mix(hash(cell), hash(cell + vec2<f32>(1.0, 0.0)), f.x),
        mix(hash(cell + vec2<f32>(0.0, 1.0)), hash(cell + vec2<f32>(1.0, 1.0)), f.x),
        f.y,
    );
}

fn shafts(angle: f32) -> f32 {
    let t = day.right.w;
    let a = angle + 0.05 * sin(0.34 * t + 2.0 * angle);
    let fan = 0.5 + 0.5 * sin(11.0 * a + 2.4 * sin(5.0 * a));
    let streak = 0.5 + 0.5 * cos(23.0 * a + 1.7 * sin(7.0 * a) + 0.2 * t);
    return 0.6 * pow(fan, 2.6) + 0.3 * pow(streak, 6.0);
}

struct Screen {
    @builtin(position) position: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vertex_screen(@builtin(vertex_index) i: u32) -> Screen {
    let ndc = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    return Screen(vec4<f32>(ndc, 0.0, 1.0), ndc);
}

// Below the horizon the colour deepens until `d.y` reaches `-depth`.
fn sky(d: vec3<f32>, depth: f32) -> vec3<f32> {
    let bright = height_of_day();
    let sun = toward(day.centre.w);
    let zenith = mix(vec3<f32>(0.055, 0.07, 0.24), vec3<f32>(0.045, 0.17, 0.55), bright);
    let deep = mix(vec3<f32>(0.10, 0.055, 0.17), vec3<f32>(0.06, 0.20, 0.47), bright);
    // A low sun sets one side of the horizon on fire and leaves the other in dusk.
    let side = 0.5 + 0.5 * dot(normalize(d.xz + 1e-5), normalize(sun.xz + 1e-5));
    let dusk = mix(vec3<f32>(0.24, 0.17, 0.36), vec3<f32>(0.98, 0.36, 0.13), side * side);
    let horizon = mix(dusk, vec3<f32>(0.27, 0.53, 0.84), bright);
    let above = pow(clamp(d.y * 1.7, 0.0, 1.0), 0.62);
    let below = smoothstep(0.0, depth, -d.y);
    return mix(mix(horizon, zenith, above), deep, below);
}

// Flat block clouds in a slab below the island, marched cell by cell.
const CLOUD_TOP: f32 = -46.0;
const CLOUD_BASE: f32 = -53.0;
const CLOUD_CELL: f32 = 11.0;

fn cloudy(cell: vec2<f32>) -> bool {
    return smooth_noise(cell * 0.21) + 0.45 * smooth_noise(cell * 0.53 + 17.0) > 0.76;
}

struct Cloud {
    // Distance along the ray, negative when it passes between the clouds.
    t: f32,
    normal: vec3<f32>,
    cell: vec2<f32>,
};

// `start` is where the ray enters the slab, at distance `enter`.
fn find_cloud(d: vec3<f32>, start: vec2<f32>, enter: f32, leave: f32) -> Cloud {
    var cell = floor(start / CLOUD_CELL);
    let direction = select(vec2<f32>(-1.0), vec2<f32>(1.0), d.xz > vec2<f32>(0.0));
    let speed = max(abs(d.xz), vec2<f32>(1e-5));
    let gap = select(start - cell * CLOUD_CELL, (cell + 1.0) * CLOUD_CELL - start, d.xz > vec2<f32>(0.0));
    var next = enter + gap / speed;
    var normal = vec3<f32>(0.0, -sign(d.y), 0.0);
    var t = enter;
    for (var i = 0; i < 32; i++) {
        if cloudy(cell) {
            return Cloud(t, normal, cell);
        }
        t = min(next.x, next.y);
        if t > leave {
            break;
        }
        if next.x < next.y {
            next.x += CLOUD_CELL / speed.x;
            cell.x += direction.x;
            normal = vec3<f32>(-direction.x, 0.0, 0.0);
        } else {
            next.y += CLOUD_CELL / speed.y;
            cell.y += direction.y;
            normal = vec3<f32>(0.0, 0.0, -direction.y);
        }
    }
    return Cloud(-1.0, normal, cell);
}

// `sunlight` is the share of the sun that reaches the cloud.
fn cloud_color(cloud: Cloud, sunlight: f32) -> vec3<f32> {
    let lit = 0.45 + 0.55 * max(dot(cloud.normal, toward(day.centre.w)), 0.0);
    let shade = mix(vec3<f32>(0.30, 0.25, 0.44), vec3<f32>(0.60, 0.72, 0.90), height_of_day());
    return mix(shade, sun_color() * 1.04, lit * sunlight) * (0.97 + 0.05 * hash(cloud.cell));
}

fn clouds(d: vec3<f32>, behind: vec3<f32>) -> vec3<f32> {
    let enter = (CLOUD_TOP - day.eye.y) / d.y;
    if d.y > -0.012 || enter > 1700.0 {
        return behind;
    }
    let leave = (CLOUD_BASE - day.eye.y) / d.y;
    let wind = vec2<f32>(1.7, 0.6) * day.right.w;
    let cloud = find_cloud(d, day.eye.xz + wind + d.xz * enter, enter, leave);
    if cloud.t < 0.0 {
        return behind;
    }
    let sun = toward(day.centre.w);
    let hit = day.eye.xyz + d * cloud.t;
    // The island is a square of sunlight short on the clouds beneath it.
    let over = abs(hit - sun * (hit.y / max(sun.y, 0.05))).xz;
    let island = 1.0 - 0.5 * smoothstep(46.0, 36.0, max(over.x, over.y));
    return mix(behind, cloud_color(cloud, island), 0.94 * exp(-cloud.t / 430.0));
}

// A world has a cloud layer overhead and, as floating islands, another underfoot. Both are at
// a fixed distance from the eye and hold still as the camera travels.
const WORLD_CLOUD_NEAR: f32 = 100.0;
const WORLD_CLOUD_FAR: f32 = 104.0;

fn world_clouds(d: vec3<f32>, behind: vec3<f32>, glow: vec3<f32>) -> vec3<f32> {
    let slope = abs(d.y);
    // Clouds melt into the horizon before they shrink to noise. The cutoff also keeps every
    // ray that is left to a few cells.
    let presence = smoothstep(0.07, 0.24, slope);
    if presence <= 0.0 {
        return behind;
    }
    let enter = WORLD_CLOUD_NEAR / slope;
    // The layers differ, or the horizon would look like a mirror.
    let layer = select(vec2<f32>(0.0), vec2<f32>(4000.0, -2700.0), d.y > 0.0);
    let cloud = find_cloud(d, layer + d.xz * enter, enter, WORLD_CLOUD_FAR / slope);
    if cloud.t < 0.0 {
        return behind;
    }
    return mix(behind, cloud_color(cloud, 1.0) + 0.5 * glow, 0.84 * presence);
}

// Half the width of a world's sun at distance 1.
const WORLD_SUN: f32 = 0.055;

fn world_sky(d: vec3<f32>) -> vec3<f32> {
    let bright = height_of_day();
    let frame = orbit_frame(day.centre.w);
    // Along the sun's path, toward the sun, and across both.
    let local = d * frame;
    let uv = local.xz / (max(local.y, 1e-3) * WORLD_SUN);
    // Distance from the sun in squares: 1 at its edge.
    let square = max(abs(uv.x), abs(uv.y));
    // How far outside the sun's edge the ray is. Unlike `square`, it stays small and smooth
    // across the plane beside the eye, where a derivative of `square` would smear the disc.
    let outside = max(abs(local.x), abs(local.z)) - WORLD_SUN * local.y;
    let edge = max(fwidth(outside), 1e-6);
    let facing = step(0.0, local.y);

    // With no clouds underfoot, the horizon's haze thins out all the way down to the nadir.
    let open = d.y < 0.0 && day.eye.x == 0.0;
    let haze = exp(-select(14.0, 3.5, open) * abs(d.y)) * mix(0.35, 1.0, bright);
    let away = acos(clamp(local.y, -1.0, 1.0));
    let steps = facing * (0.05 * step(square, 2.6) + 0.07 * step(square, 1.7));
    let glow = sun_color() * (mix(0.42, 0.20, bright) * exp(-6.0 * away) + steps);
    let air = sky(d, select(0.55, 1.0, open)) + haze * vec3<f32>(0.22, 0.18, 0.08) + glow;

    let disc = clamp(0.5 - outside / edge, 0.0, 1.0);
    let color = mix(air, sun_face(uv * 0.5 + 0.5), disc);
    if open {
        return color;
    }
    return world_clouds(d, color, glow);
}

@fragment
fn fragment_sky(input: Screen) -> @location(0) vec4<f32> {
    let d = normalize(day.forward.xyz + input.ndc.x * day.right.xyz + input.ndc.y * day.up.xyz);
    let dither = (hash(input.position.xy) - 0.5) / 255.0;
    if day.eye.w == 0.0 {
        return vec4<f32>(world_sky(d) + dither, 1.0);
    }
    let sun = normalize(toward(day.centre.w) * day.eye.w - day.eye.xyz);
    let away = acos(clamp(dot(d, sun), -1.0, 1.0));
    let across = d - sun;
    let angle = atan2(dot(across, normalize(day.up.xyz)), dot(across, normalize(day.right.xyz)) + 1e-5);
    var color = clouds(d, sky(d, 0.55));
    let warmth = mix(0.62, 0.17, height_of_day());
    color += sun_color() * warmth * (exp(-5.5 * away) + 0.45 * shafts(angle) * exp(-4.2 * away));
    color += dither;
    return vec4<f32>(color, 1.0);
}

struct Path {
    @builtin(position) position: vec4<f32>,
    @location(0) angle: f32,
    @location(1) @interpolate(flat) piece: u32,
};

const QUAD = array<vec2<f32>, 6>(
    vec2<f32>(0, -1), vec2<f32>(1, -1), vec2<f32>(1, 1),
    vec2<f32>(0, -1), vec2<f32>(1, 1), vec2<f32>(0, 1),
);

// How recently the sun passed an angle, fading like a trail.
fn trail(angle: f32) -> f32 {
    let since = day.centre.w - angle;
    return select(0.0, exp(-2.4 * since), since >= 0.0 && angle >= day.screen.z);
}

@vertex
fn vertex_path(@builtin(vertex_index) i: u32, @builtin(instance_index) piece: u32) -> Path {
    let corner = QUAD[i];
    let from_angle = TAU * f32(piece) / PIECES;
    let to_angle = TAU * f32(piece + 1u) / PIECES;
    let a = clip(toward(from_angle) * day.eye.w);
    let b = clip(toward(to_angle) * day.eye.w);
    let half_size = day.screen.xy * 0.5;
    let along = normalize((b.xy / b.w - a.xy / a.w) * half_size + 1e-6);
    let angle = mix(from_angle, to_angle, corner.x);
    var position = mix(a, b, corner.x);
    let width = (0.75 + 1.9 * trail(angle)) * day.up.w;
    position += vec4<f32>(vec2<f32>(-along.y, along.x) * corner.y * width / half_size * position.w, 0.0, 0.0);
    return Path(position, angle, piece);
}

@fragment
fn fragment_path(input: Path) -> @location(0) vec4<f32> {
    let selectable = input.angle >= day.screen.z && input.angle <= day.screen.w;
    if !selectable {
        // The rest of the orbit completes the ring without inviting a drag.
        let dash = select(0.0, 0.2, input.piece % 4u < 2u);
        return vec4<f32>(vec3<f32>(dash), dash);
    }
    let heat = trail(input.angle);
    let color = mix(vec3<f32>(1.0), mix(sun_color(), vec3<f32>(1.0, 0.8, 0.35), 0.5), smoothstep(0.0, 0.3, heat));
    let alpha = 0.5 + 0.5 * heat;
    return vec4<f32>(color * alpha, alpha);
}

struct Block {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) normal: vec3<f32>,
    @location(2) @interpolate(flat) heat: f32,
};

struct Corner {
    position: vec3<f32>,
    normal: vec3<f32>,
    uv: vec2<f32>,
};

// A cube of half size 1, wound either way: nothing culls it.
fn cube(i: u32) -> Corner {
    let face = i / 6u;
    let quad = vec2<f32>(QUAD[i % 6u].x * 2.0 - 1.0, QUAD[i % 6u].y);
    let sign = select(-1.0, 1.0, face % 2u == 0u);
    var normal = vec3<f32>(sign, 0.0, 0.0);
    var position = vec3<f32>(sign, quad);
    if face / 2u == 1u {
        normal = vec3<f32>(0.0, sign, 0.0);
        position = vec3<f32>(quad.x, sign, quad.y);
    } else if face / 2u == 2u {
        normal = vec3<f32>(0.0, 0.0, sign);
        position = vec3<f32>(quad, sign);
    }
    return Corner(position, normal, quad * 0.5 + 0.5);
}

// Along the path, away from the centre, and across both.
fn orbit_frame(angle: f32) -> mat3x3<f32> {
    let outward = toward(angle);
    let along = -sin(angle) * vec3<f32>(1.0, 0.0, 0.0) + cos(angle) * day.noon.xyz;
    return mat3x3<f32>(along, outward, cross(along, outward));
}

@vertex
fn vertex_hour(@builtin(vertex_index) i: u32, @builtin(instance_index) hour: u32) -> Block {
    let angle = day.screen.z + HOUR * f32(hour);
    let frame = orbit_frame(angle);
    let corner = cube(i);
    let noon = abs(angle - TAU * 0.25) < 0.01;
    // Markers shrink out of the way as the sun passes through them.
    let size = select(0.7, 1.15, noon) * smoothstep(0.13, 0.2, abs(angle - day.centre.w));
    let position = frame * (corner.position * size) + toward(angle) * day.eye.w;
    return Block(clip(position), corner.uv, frame * corner.normal, trail(angle));
}

@fragment
fn fragment_hour(input: Block) -> @location(0) vec4<f32> {
    let light = 0.62 + 0.38 * abs(input.normal.y);
    let color = mix(vec3<f32>(0.92), vec3<f32>(1.0, 0.66, 0.2), smoothstep(0.0, 0.25, input.heat));
    return vec4<f32>(color * light, 1.0);
}

@vertex
fn vertex_sun(@builtin(vertex_index) i: u32) -> Block {
    let frame = orbit_frame(day.centre.w);
    let corner = cube(i);
    let size = 4.4 * (1.0 + 0.16 * day.forward.w);
    let position = frame * (corner.position * size) + toward(day.centre.w) * day.eye.w;
    return Block(clip(position), corner.uv, corner.normal, 1.0);
}

// The sun's pixels, reddened while it is low.
fn sun_face(uv: vec2<f32>) -> vec3<f32> {
    let texel = floor(clamp(uv, vec2<f32>(0.0), vec2<f32>(0.999)) * 8.0);
    let ring = max(abs(texel.x - 3.5), abs(texel.y - 3.5));
    var color = vec3<f32>(1.0, 0.97, 0.78);
    if ring > 3.0 {
        color = vec3<f32>(1.0, 0.66, 0.14);
    } else if ring > 2.0 {
        color = vec3<f32>(1.0, 0.82, 0.28);
    }
    let grain = 0.97 + 0.03 * hash(texel + 3.0);
    let low = mix(vec3<f32>(1.0, 0.76, 0.62), vec3<f32>(1.0), height_of_day());
    return color * low * grain;
}

@fragment
fn fragment_sun(input: Block) -> @location(0) vec4<f32> {
    // Faces differ slightly, so the block reads as solid while it shines.
    let face = 1.0 - 0.07 * abs(input.normal.z) - 0.14 * abs(input.normal.x);
    return vec4<f32>(sun_face(input.uv) * face * (1.0 + 0.12 * day.forward.w), 1.0);
}

struct Halo {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vertex_halo(@builtin(vertex_index) i: u32) -> Halo {
    let uv = vec2<f32>(QUAD[i].x * 2.0 - 1.0, QUAD[i].y);
    let reach = 27.0 * (1.0 + 0.22 * day.forward.w);
    let spread = normalize(day.right.xyz) * uv.x + normalize(day.up.xyz) * uv.y;
    return Halo(clip(toward(day.centre.w) * day.eye.w + spread * reach), uv);
}

@fragment
fn fragment_halo(input: Halo) -> @location(0) vec4<f32> {
    let r = length(input.uv);
    let edge = smoothstep(1.0, 0.45, r);
    // Stepped squares, like the glow around the sun in the game.
    let square = max(abs(input.uv.x), abs(input.uv.y));
    let steps = 0.05 * step(square, 0.44) + 0.09 * step(square, 0.31);
    let rays = shafts(atan2(input.uv.y, input.uv.x + 1e-5)) * exp(-2.6 * r);
    let glow = steps + 0.42 * exp(-4.4 * r) + 0.34 * rays;
    return vec4<f32>(sun_color() * mix(1.0, 0.75, height_of_day()) * glow * edge * (0.8 + 0.45 * day.forward.w), 0.0);
}

// Keeps the target inside a rounded rectangle.
@fragment
fn fragment_corners(input: Screen) -> @location(0) vec4<f32> {
    let radius = day.noon.w * day.up.w;
    let half_size = day.screen.xy * 0.5;
    let q = abs(input.position.xy - half_size) - half_size + radius;
    let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    return vec4<f32>(0.0, 0.0, 0.0, 1.0 - smoothstep(-0.75, 0.25, distance));
}
