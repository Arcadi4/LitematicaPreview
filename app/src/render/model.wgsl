// wgpu port of the renderer.ts scene pass: `VERTEX_SOURCE` + `FRAGMENT_SOURCE`.
//
// Pipeline mirror of the WebGL 2 shader:
//   * the vertex shader decodes block-space positions the same way
//     (`meshOrigin + position * meshExtent + offset`, then the MVP matrix);
//   * the fragment shader keeps the exact cutout, lighting and alpha rules.
// sRGB decoding happens in the sampler (Rgba8UnormSrgb textures), so tint and
// lighting run in linear space like the WebGL renderer, which relied on its
// sRGB attachment. The sRGB surface encodes the linear result on write.

struct Camera {
    // Per frame: `projection * view`.
    view_projection: mat4x4<f32>,
    // The `-centre` translation that parks the model bounds at the origin.
    // renderer.ts applied this to the scene pass only; the grid pass used a
    // zero offset, which lives in its own uniform buffer.
    offset: vec3<f32>,
    // Inclusive source block layers, as `[low, high, enabled, 0]`.
    section: vec4<f32>,
};

struct Part {
    // Batch origin/extent, or 0/1 for absolute float positions.
    origin: vec3<f32>,
    extent: vec3<f32>,
    column: f32,
};

override alpha_mode: u32;

struct Light {
    // xyz: direction toward the light; w: ambient level.
    direction: vec4<f32>,
    // Sunlight, boundary fog enabled, source-space eye X/Z.
    levels: vec4<f32>,
    // `ColumnTransition::uniform`: style, then blocks a moving column travels.
    motion: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<uniform> lighting: Light;
@group(1) @binding(0) var<uniform> part: Part;
@group(2) @binding(0) var block_texture: texture_2d<f32>;
@group(2) @binding(1) var block_sampler: sampler;
// Each 4x4 patch shares a one-column border with adjacent patches. Missing
// cells are -1, settled cells are 0, moving cells are their remaining travel.
@group(3) @binding(0) var<uniform> travel: array<vec4<f32>, 9>;

// `Role` in world/terrain.rs; terrain draws select it by vertex range.
const ROLE_MERGED: u32 = 0u;
const ROLE_COLUMN: u32 = 1u;
const ROLE_SEAM: u32 = 2u;

fn cell_index(column: vec2<f32>) -> u32 {
    let cell = vec2<u32>(vec2<i32>(floor(column)) + 2) & vec2<u32>(3u);
    return 7u + cell.y * 6u + cell.x;
}

fn displacement(index: u32) -> f32 {
    return travel[index / 4u][index % 4u];
}

// Settled cells are present, missing cells absent, moving cells in between.
fn presence(index: u32) -> f32 {
    return 1.0 - abs(displacement(index));
}

// Fog follows a residency field interpolated between column centres, so the
// loaded perimeter fades along a smooth curve instead of column steps.
fn boundary_fog(index: u32, point: vec2<f32>, from_eye: vec2<f32>, normal: vec2<f32>) -> f32 {
    let offset = point - 0.5;
    let toward = offset >= vec2<f32>(0.0);
    let sign = select(vec2<f32>(-1.0), vec2<f32>(1.0), toward);
    let row = select(index - 6u, index + 6u, toward.y);
    let here = presence(index);
    let side = presence(select(index - 1u, index + 1u, toward.x));
    let end = presence(row);
    let corner = presence(select(row - 1u, row + 1u, toward.x));
    // Smoothstep weights keep the field's slope continuous across cell edges.
    let weight = smoothstep(vec2<f32>(0.0), vec2<f32>(1.0), abs(offset));
    let field = mix(mix(here, side, weight.x), mix(end, corner, weight.x), weight.y);
    let outward = -sign * vec2<f32>(
        mix(side - here, corner - end, weight.y),
        mix(end - here, corner - side, weight.x),
    );
    let steepness = length(outward);
    if steepness < 1e-4 {
        return 0.0;
    }
    // Only soften edges where the view continues out of loaded terrain.
    let facing = smoothstep(0.0, 0.65, dot(outward / steepness, from_eye) / max(length(from_eye), 16.0));
    // Exposed cut walls stay clear so their cross-section reads.
    let on_cut = (abs(offset) > vec2<f32>(0.499)) & (sign * normal > vec2<f32>(0.99));
    let wall = max(select(0.0, 1.0 - side, on_cut.x), select(0.0, 1.0 - end, on_cut.y));
    return smoothstep(0.0, 0.5, 1.0 - field) * facing * (1.0 - wall);
}

const FOG_COLOR = vec3<f32>(0.57, 0.72, 0.87);
const STYLE_GROW: f32 = 1.0;
// Share of a Grow block's threshold taken from coarse noise instead of the
// neighbour front; the front alone sweeps across a column in straight lines.
const GROWTH_NOISE: f32 = 0.65;
// Progress over which one Grow block condenses from fog to its own colour.
const GROWTH_BAND: f32 = 0.3;

fn block_hash(block: vec3<i32>) -> f32 {
    let p = bitcast<vec3<u32>>(block);
    var h = (p.x * 73856093u) ^ (p.y * 19349663u) ^ (p.z * 83492791u);
    h = (h ^ (h >> 16u)) * 0x7feb352du;
    h = (h ^ (h >> 15u)) * 0x846ca68bu;
    h = h ^ (h >> 16u);
    return f32(h >> 8u) / 16777215.0;
}

fn value_noise(p: vec3<f32>) -> f32 {
    let cell = vec3<i32>(floor(p));
    let u = smoothstep(vec3<f32>(0.0), vec3<f32>(1.0), fract(p));
    let c = vec2<i32>(0, 1);
    let y0 = mix(
        mix(block_hash(cell + c.xxx), block_hash(cell + c.yxx), u.x),
        mix(block_hash(cell + c.xyx), block_hash(cell + c.yyx), u.x),
        u.y,
    );
    let y1 = mix(
        mix(block_hash(cell + c.xxy), block_hash(cell + c.yxy), u.x),
        mix(block_hash(cell + c.xyy), block_hash(cell + c.yyy), u.x),
        u.y,
    );
    return mix(y0, y1, u.z);
}

// Distance across the cell from its nearest settled side, or from its centre
// when no side is settled; `point` is the block centre within the cell.
fn growth_front(index: u32, point: vec2<f32>) -> f32 {
    var front = 2.0;
    if displacement(index - 1u) == 0.0 { front = min(front, point.x); }
    if displacement(index + 1u) == 0.0 { front = min(front, 1.0 - point.x); }
    if displacement(index - 6u) == 0.0 { front = min(front, point.y); }
    if displacement(index + 6u) == 0.0 { front = min(front, 1.0 - point.y); }
    if front > 1.0 {
        return length(point - 0.5) * 1.414;
    }
    return front;
}

// How far a block of a Grow column has condensed at `progress`: 0 hidden,
// 1 fully its own colour. Every fragment of a block shares the result.
fn grown(block: vec3<i32>, index: u32, cell: vec2<f32>, progress: f32) -> f32 {
    let point = (vec2<f32>(block.xz) + 0.5) / 16.0 - cell;
    let threshold = clamp(
        mix(growth_front(index, point), value_noise(vec3<f32>(block) / 7.0), GROWTH_NOISE)
            + (block_hash(block) - 0.5) * 0.08,
        0.0,
        1.0,
    );
    return clamp((progress - (1.0 - GROWTH_BAND) * threshold) / GROWTH_BAND, 0.0, 1.0);
}

fn project(local: vec3<f32>, drop: f32) -> vec4<f32> {
    return camera.view_projection * vec4<f32>(local + camera.offset - vec3<f32>(0, drop * lighting.motion.y, 0), 1.0);
}

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) tex_uv: vec2<f32>,
    @location(1) normal: vec4<f32>,
    @location(2) tint: vec4<f32>,
    // Source block space y before the camera's centring offset.
    @location(3) block_y: f32,
    // Centroid: an MSAA edge pixel centre can fall past the quad into a
    // neighbouring column, whose motion would then discard the fragment.
    @location(4) @interpolate(perspective, centroid) source_xz: vec2<f32>,
    @location(5) @interpolate(flat) role: u32,
    @location(6) @interpolate(flat) opacity: f32,
};

// 24-byte compact vertex: UNORM16x4 position, float2 uv, SNORM8x4 normal,
// UNORM8x4 color. The normalized position is expanded by the part uniforms.
@vertex
fn vertex_compact(
    @location(0) packed_position: vec4<f32>,
    @location(1) tex_uv: vec2<f32>,
    @location(2) normal: vec4<f32>,
    @location(3) tint: vec4<f32>,
) -> VertexOutput {
    var output: VertexOutput;
    let local = part.origin + packed_position.xyz * part.extent;
    let cell = u32(part.column);
    let drop = displacement(cell);
    output.position = project(local, drop);
    output.opacity = 1.0 - drop;
    output.tex_uv = tex_uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    output.source_xz = local.xz;
    output.role = ROLE_COLUMN;
    return output;
}

// 28-byte wide vertex: float3 absolute position, float2 uv, SNORM8x4 normal,
// UNORM8x4 color. The part uniforms are 0/1, so the position passes through.
@vertex
fn vertex_float(
    @location(0) position: vec3<f32>,
    @location(1) tex_uv: vec2<f32>,
    @location(2) normal: vec4<f32>,
    @location(3) tint: vec4<f32>,
) -> VertexOutput {
    var output: VertexOutput;
    let local = part.origin + position * part.extent;
    let cell = u32(part.column);
    let drop = displacement(cell);
    output.position = project(local, drop);
    output.opacity = 1.0 - drop;
    output.tex_uv = tex_uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    output.source_xz = local.xz;
    output.role = ROLE_COLUMN;
    return output;
}

// Core's tiled UV orientation, with both triangles wound outwards.
const TERRAIN_UV = array<vec2<f32>, 6>(
    vec2<f32>(0, 0), vec2<f32>(1, 1), vec2<f32>(1, 0),
    vec2<f32>(0, 0), vec2<f32>(0, 1), vec2<f32>(1, 1),
);

@vertex
fn vertex_terrain(
    @builtin(vertex_index) vertex_index: u32,
    @location(0) min_corner: vec3<f32>,
    @location(1) size: vec2<u32>,
    @location(2) normal: vec4<f32>,
    @location(3) tint: vec4<f32>,
) -> VertexOutput {
    let span = vec2<f32>(size);
    let uv = TERRAIN_UV[vertex_index % 6u] * span;
    let flipped = span - uv;
    var offset: vec3<f32>;
    if normal.y != 0.0 {
        offset = vec3<f32>(uv.x, 0.0, select(uv.y, flipped.y, normal.y < 0.0));
    } else if normal.x != 0.0 {
        offset = vec3<f32>(0.0, flipped.y, select(uv.x, flipped.x, normal.x > 0.0));
    } else {
        offset = vec3<f32>(select(uv.x, flipped.x, normal.z < 0.0), flipped.y, 0.0);
    }
    let local = min_corner + offset;
    var output: VertexOutput;
    let role = vertex_index / 6u;
    // Resolve the owner once per quad, never from a corner shared with an adjacent column.
    let owner = (min_corner.xz + 0.5 - normal.xz * 0.25) / 16.0;
    let drop = select(0.0, displacement(cell_index(owner)), role == ROLE_COLUMN);
    output.position = project(local, drop);
    output.opacity = 1.0 - drop;
    if role == ROLE_SEAM {
        // Seams bind the entering column's patch, so the face's own column
        // may only be addressable as a border cell.
        let across = cell_index((min_corner.xz + 0.5 + normal.xz * 0.25) / 16.0);
        let step = vec2<i32>(round(normal.xz));
        let own = u32(i32(across) - step.x - 6 * step.y);
        output.opacity = select(0.0, 1.0, displacement(across) > 0.0 && displacement(own) == 0.0);
    }
    output.role = role;
    output.tex_uv = uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    output.source_xz = local.xz;
    return output;
}

@fragment
fn fragment_scene(
    input: VertexOutput,
    @builtin(front_facing) front_facing: bool,
) -> @location(0) vec4<f32> {
    // Block centers sit on integer source layers and block cells span half a
    // layer either side. A fragment belongs to the cell containing it, except
    // on a horizontal cell boundary: the face of a full block belongs to the
    // block on the opposite side of its outward normal. Faces inside a cell
    // (slabs, stairs) keep the cell regardless of their normal.
    if camera.section.z > 0.5 {
        let y = input.block_y;
        let cell = floor(y + 0.5);
        var layer = cell;
        // Quantized positions can land just either side of a half-layer
        // boundary, so test both sides before snapping to the plane.
        let f = fract(y + 0.5);
        if f < 0.01 || f > 0.99 {
            let plane = floor(y) + 0.5;
            if input.normal.y > 0.5 {
                layer = floor(plane);
            } else if input.normal.y < -0.5 {
                layer = floor(plane) + 1.0;
            }
        }
        if layer < camera.section.x || layer > camera.section.y {
            discard;
        }
    }
    let base = textureSample(block_texture, block_sampler, input.tex_uv) * input.tint;
    let owner = (input.source_xz + 0.5 - input.normal.xz * 0.25) / 16.0;
    let index = cell_index(owner);
    if input.opacity == 0.0 || (input.role == ROLE_MERGED && displacement(index) > 0.0) {
        discard;
    }
    if (alpha_mode == 1u && base.a < 0.5) {
        discard;
    }
    let normal = normalize(input.normal.xyz) * select(-1.0, 1.0, front_facing);
    // A moving column condenses out of the boundary fog colour.
    var fade = input.opacity;
    var mist = 0.0;
    if input.role != ROLE_SEAM && input.opacity < 1.0 {
        if lighting.motion.x == STYLE_GROW {
            let block = vec3<i32>(floor(
                vec3<f32>(input.source_xz.x, input.block_y, input.source_xz.y) + 0.5
                    - input.normal.xyz * 0.25,
            ));
            let shown = grown(block, index, floor(owner), input.opacity);
            if shown == 0.0 {
                discard;
            }
            fade = 1.0;
            // Back faces are the far side of a hollow column seen through a gap.
            mist = select(0.8, 1.0 - shown, front_facing);
        } else {
            mist = 1.0 - input.opacity;
        }
    }
    let light = lighting.direction.w
        + lighting.levels.x * max(dot(normal, normalize(lighting.direction.xyz)), 0.0);
    var color = base.rgb * light;
    if lighting.levels.y > 0.0 && input.role != ROLE_SEAM {
        let point = clamp((input.source_xz + 0.5) / 16.0 - floor(owner), vec2<f32>(0.0), vec2<f32>(1.0));
        let haze = boundary_fog(index, point, input.source_xz - lighting.levels.zw, normal.xz);
        color = mix(color, FOG_COLOR, 0.36 * haze);
    }
    color = mix(color, FOG_COLOR, 0.85 * mist * mist);
    // Blended materials use straight alpha, solid and cutout passes use premultiplied alpha.
    if alpha_mode == 2u {
        return vec4<f32>(color, base.a * fade);
    }
    return vec4<f32>(color * fade, fade);
}
