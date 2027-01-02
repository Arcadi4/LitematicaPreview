// Project relative to the camera's render origin. Keep column ownership,
// section cuts and transition noise in the original block coordinate system.
// sRGB decoding happens in the sampler (Rgba8UnormSrgb textures), so tint and
// lighting run in linear space like the WebGL renderer, which relied on its
// sRGB attachment. The sRGB surface encodes the linear result on write.

struct Camera {
    // Per frame: `projection * view`.
    view_projection: mat4x4<f32>,
    // Negative render origin: chunk-aligned in streamed worlds.
    offset: vec3<f32>,
    // Inclusive source block layers and whether they apply, then the width in pixels of the line
    // around a cut; 0 draws cut ground like any other.
    section: vec4<f32>,
};

struct Part {
    // Chunk-local origin for streamed geometry.
    origin: vec3<f32>,
    chunk_x: i32,
    extent: vec3<f32>,
    chunk_z: i32,
};

override alpha_mode: u32;

struct Environment {
    // Fog mode (off / perspective / parallel), render eye or ray XZ.
    fog: vec3<f32>,
    dimension: i32,
    // `ColumnTransition::uniform`: style, then blocks a moving column travels.
    motion: vec4<f32>,
    // Render-relative positions to shadow map clip space.
    sun_projection: mat4x4<f32>,
    // Direction toward the sun, then blocks per shadow texel; 0 without a sun.
    sun: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<uniform> environment: Environment;
@group(0) @binding(2) var shadow_map: texture_depth_2d;
@group(0) @binding(3) var shadow_sampler: sampler_comparison;
// The blocks the cut goes through; see `Scene::ground`.
@group(0) @binding(4) var cut_ground: texture_2d<u32>;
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

fn cell_index(column: vec2<i32>) -> u32 {
    let cell = vec2<u32>(column + 2) & vec2<u32>(3u);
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
fn boundary_fog(index: u32, point: vec2<f32>, ray: vec2<f32>, normal: vec2<f32>) -> f32 {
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
    let facing = smoothstep(0.0, 0.65, dot(outward / steepness, ray));
    // Exposed cut walls stay clear so their cross-section reads.
    let on_cut = (abs(offset) > vec2<f32>(0.499)) & (sign * normal > vec2<f32>(0.99));
    let wall = max(select(0.0, 1.0 - side, on_cut.x), select(0.0, 1.0 - end, on_cut.y));
    return smoothstep(0.0, 0.5, 1.0 - field) * facing * (1.0 - wall);
}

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
fn grown(local: vec3<i32>, chunk: vec2<i32>, index: u32, cell: vec2<f32>, progress: f32) -> f32 {
    let point = (vec2<f32>(local.xz) + 0.5) / 16.0 - cell;
    let block = local + vec3<i32>(chunk.x, 0, chunk.y) * 16;
    let threshold = clamp(
        mix(growth_front(index, point), value_noise(vec3<f32>(block) / 7.0), GROWTH_NOISE)
            + (block_hash(block) - 0.5) * 0.08,
        0.0,
        1.0,
    );
    return clamp((progress - (1.0 - GROWTH_BAND) * threshold) / GROWTH_BAND, 0.0, 1.0);
}

// Integer cancellation keeps GPU fast math from adding sub-block offsets
// to a distant absolute coordinate before subtracting the camera origin.
fn render_origin(chunk: vec2<i32>) -> vec2<f32> {
    let whole = floor(camera.offset.xz);
    return vec2<f32>(chunk * 16 + vec2<i32>(whole)) + fract(camera.offset.xz);
}

fn settle(position: vec3<f32>, drop: f32) -> vec3<f32> {
    return position - vec3<f32>(0, drop * environment.motion.y, 0);
}

// Block centers sit on integer source layers and block cells span half a
// layer either side. A fragment belongs to the cell containing it, except
// on a horizontal cell boundary: the face of a full block belongs to the
// block on the opposite side of its outward normal. Faces inside a cell
// (slabs, stairs) keep the cell regardless of their normal.
fn outside_section(y: f32, normal_y: f32) -> bool {
    if camera.section.z <= 0.5 {
        return false;
    }
    var layer = floor(y + 0.5);
    // Quantized positions can land just either side of a half-layer
    // boundary, so test both sides before snapping to the plane.
    let f = fract(y + 0.5);
    if f < 0.01 || f > 0.99 {
        let plane = floor(y) + 0.5;
        if normal_y > 0.5 {
            layer = floor(plane);
        } else if normal_y < -0.5 {
            layer = floor(plane) + 1.0;
        }
    }
    return layer < camera.section.x || layer > camera.section.y;
}

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) tex_uv: vec2<f32>,
    @location(1) normal: vec4<f32>,
    @location(2) tint: vec4<f32>,
    // Source block space y before the camera's centring offset. Centroid, like `local_xz`: the
    // sides of blocks above a cut end on it, and a pixel centre past that end would survive it.
    @location(3) @interpolate(perspective, centroid) block_y: f32,
    // Centroid: an MSAA edge pixel centre can fall past the quad into a
    // neighbouring column, whose motion would then discard the fragment.
    @location(4) @interpolate(perspective, centroid) local_xz: vec2<f32>,
    @location(5) @interpolate(flat) role: u32,
    @location(6) @interpolate(flat) opacity: f32,
    @location(7) @interpolate(flat) chunk: vec2<i32>,
    // Settled position relative to the render origin. The shadow map can be older than a
    // column's motion, so a moving column would shade itself at its drawn position.
    @location(8) relative: vec3<f32>,
};

fn mesh_vertex(
    delta: vec3<f32>,
    tex_uv: vec2<f32>,
    normal: vec4<f32>,
    tint: vec4<f32>,
) -> VertexOutput {
    var output: VertexOutput;
    let chunk = vec2<i32>(part.chunk_x, part.chunk_z);
    let drop = displacement(cell_index(chunk));
    let origin = render_origin(chunk);
    let local = part.origin + delta;
    output.relative = vec3<f32>(origin.x, camera.offset.y, origin.y) + local;
    output.position = camera.view_projection * vec4<f32>(settle(output.relative, drop), 1.0);
    output.opacity = 1.0 - drop;
    output.tex_uv = tex_uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    output.local_xz = local.xz;
    output.chunk = chunk;
    output.role = ROLE_COLUMN;
    return output;
}

// Compact positions are normalized within the batch's bounding box.
@vertex
fn vertex_compact(
    @location(0) packed_position: vec4<f32>,
    @location(1) tex_uv: vec2<f32>,
    @location(2) normal: vec4<f32>,
    @location(3) tint: vec4<f32>,
) -> VertexOutput {
    return mesh_vertex(packed_position.xyz * part.extent, tex_uv, normal, tint);
}

// 28-byte wide vertex: float3 position relative to the part origin, float2 uv,
// SNORM8x4 normal, UNORM8x4 color.
@vertex
fn vertex_float(
    @location(0) position: vec3<f32>,
    @location(1) tex_uv: vec2<f32>,
    @location(2) normal: vec4<f32>,
    @location(3) tint: vec4<f32>,
) -> VertexOutput {
    return mesh_vertex(position, tex_uv, normal, tint);
}

// `IndexedBatch::draws` in scene.rs draws the liquids of shaded batches as this instance.
const INSTANCE_SHADED_LIQUID: u32 = 1u;
// Core darkens the sides of liquids in the other layouts, by the axis they face.
const LIQUID_X: f32 = 0.6;
const LIQUID_Z: f32 = 0.8;
const LIQUID_DOWN: f32 = 0.5;

// The compact layout with light kept apart from the tint. Only ambient occlusion matters here:
// `light` holds block light, sky light and ambient occlusion.
@vertex
fn vertex_shaded(
    @builtin(instance_index) instance: u32,
    @location(0) packed_position: vec4<f32>,
    @location(1) tex_uv: vec2<f32>,
    @location(2) normal: vec4<f32>,
    @location(3) tint: vec4<f32>,
    @location(4) light: vec4<f32>,
) -> VertexOutput {
    var shade = light.z;
    if instance == INSTANCE_SHADED_LIQUID {
        let facing = normal.xyz * normal.xyz;
        shade *= dot(facing, vec3<f32>(LIQUID_X, select(LIQUID_DOWN, 1.0, normal.y > 0.0), LIQUID_Z));
    }
    let shaded = vec4<f32>(tint.rgb * shade, tint.a);
    return mesh_vertex(packed_position.xyz * part.extent, tex_uv, normal, shaded);
}

// Core's tiled UV orientation, with both triangles wound outwards.
const TERRAIN_UV = array<vec2<f32>, 6>(
    vec2<f32>(0, 0), vec2<f32>(1, 1), vec2<f32>(1, 0),
    vec2<f32>(0, 0), vec2<f32>(0, 1), vec2<f32>(1, 1),
);

@vertex
fn vertex_terrain(
    @builtin(vertex_index) vertex_index: u32,
    @location(0) chunk: vec2<i32>,
    @location(1) corner: u32,
    @location(2) size: vec2<u32>,
    @location(3) normal: vec4<f32>,
    @location(4) tint: vec4<f32>,
) -> VertexOutput {
    let corner_xz = vec2<u32>(corner & 255u, (corner >> 8u) & 255u);
    let layer = bitcast<i32>(corner) >> 16u;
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
    let origin = render_origin(chunk);
    let min_corner = vec3<f32>(f32(corner_xz.x), f32(layer), f32(corner_xz.y)) - 0.5;
    let local = min_corner + offset;
    var output: VertexOutput;
    let role = vertex_index / 6u;
    let cell = cell_index(chunk);
    let drop = select(0.0, displacement(cell), role == ROLE_COLUMN);
    output.relative = vec3<f32>(origin.x, camera.offset.y, origin.y) + local;
    output.position = camera.view_projection * vec4<f32>(settle(output.relative, drop), 1.0);
    output.opacity = 1.0 - drop;
    if role == ROLE_SEAM {
        // Seams bind the entering column's patch, so the face's own column
        // may only be addressable as a border cell.
        let step = vec2<i32>(round(normal.xz));
        let own = u32(i32(cell) - step.x - 6 * step.y);
        output.opacity = select(0.0, 1.0, displacement(cell) > 0.0 && displacement(own) == 0.0);
    }
    output.role = role;
    output.tex_uv = uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    output.local_xz = local.xz;
    output.chunk = chunk;
    return output;
}

// Linear brightness by the axis a face points along. Opposite sides share a
// level, so any two faces meeting at a block edge differ from every viewpoint.
const FACE_UP: f32 = 1.0;
const FACE_DOWN: f32 = 0.42;
const FACE_X: f32 = 0.56;
const FACE_Z: f32 = 0.76;
// Blended faces are not depth-sorted, so distinct levels would expose their
// draw order. Core already shades the sides of liquids.
const FACE_BLENDED: f32 = 0.92;

fn face_light(normal: vec3<f32>) -> f32 {
    if alpha_mode == 2u {
        return FACE_BLENDED;
    }
    return dot(normal * normal, vec3<f32>(FACE_X, select(FACE_DOWN, FACE_UP, normal.y > 0.0), FACE_Z));
}

// Share of a face's light that remains in shadow.
const SHADE: f32 = 0.5;
// A low sun gives warm light and leaves cool shadows. Both are neutral with the sun high.
const LOW_SUN = vec3<f32>(1.0, 0.77, 0.52);
const LOW_SHADE = vec3<f32>(0.90, 0.95, 1.12);

// Shadow map coverage around a point, 1 in full sun.
fn sun_exposure(relative: vec3<f32>, normal: vec3<f32>) -> f32 {
    // The offset keeps a face from shadowing itself across texel steps.
    let lifted = relative + normal * environment.sun.w * 1.5;
    let clip = (environment.sun_projection * vec4<f32>(lifted, 1.0)).xyz;
    if any(abs(clip.xy) >= vec2<f32>(1.0)) {
        return 1.0;
    }
    // Behind the map's far side, only recorded casters shade; the cleared depth is 0.
    let depth = max(clip.z, 0.0);
    let uv = clip.xy * vec2<f32>(0.5, -0.5) + 0.5;
    let texel = 1.0 / vec2<f32>(textureDimensions(shadow_map));
    var lit = 0.0;
    for (var x = -1; x <= 1; x++) {
        for (var y = -1; y <= 1; y++) {
            lit += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + vec2<f32>(vec2<i32>(x, y)) * texel, depth);
        }
    }
    return lit / 9.0;
}

struct Lighting {
    light: vec3<f32>,
    fog: vec3<f32>,
};

fn sunlight(relative: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    if environment.sun.w == 0.0 {
        return vec3<f32>(1.0);
    }
    let steep = abs(normal);
    // Plants are crossed sprites, and blended faces are unsorted; neither has a dark side.
    let flat = alpha_mode == 2u || max(steep.x, max(steep.y, steep.z)) < 0.9;
    let facing = select(smoothstep(0.0, 0.2, dot(normal, environment.sun.xyz)), 1.0, flat);
    let lift = select(normal, vec3<f32>(0.0, 1.0, 0.0), flat);
    let low = 1.0 - smoothstep(0.2, 0.6, environment.sun.y);
    let lit = mix(vec3<f32>(1.0), LOW_SUN, low);
    let shade = SHADE * mix(vec3<f32>(1.0), LOW_SHADE, low);
    return mix(shade, lit, min(facing, sun_exposure(relative, lift)));
}

fn lighting(relative: vec3<f32>, normal: vec3<f32>) -> Lighting {
    if environment.dimension == -1 {
        return Lighting(vec3<f32>(1.15, 0.58, 0.36), vec3<f32>(0.48, 0.10, 0.05));
    }
    if environment.dimension == 1 {
        return Lighting(vec3<f32>(0.82, 0.61, 1.18), vec3<f32>(0.26, 0.14, 0.43));
    }
    return Lighting(sunlight(relative, normal), vec3<f32>(0.57, 0.72, 0.87));
}

const CUT_SATURATION: f32 = 0.7;
const CUT_SHADE: f32 = 0.42;
const CUT_LINE = vec3<f32>(0.9);
// The widest line on small blocks, as a share of the block.
const CUT_LINE_SHARE: f32 = 0.3;
// Texels that stand for a whole face, as shares of it. Mirrored, so turned faces use the same ones.
const CUT_TEXELS = array<f32, 4>(1.5 / 16.0, 5.5 / 16.0, 10.5 / 16.0, 14.5 / 16.0);

fn ground_row(block: vec2<i32>) -> u32 {
    let columns = vec2<i32>(textureDimensions(cut_ground)) / 4;
    let remainder = (block >> vec2<u32>(4u)) % columns;
    let tile = select(remainder, remainder + columns, remainder < vec2<i32>(0));
    let row = block.y & 15;
    let offset = vec2<i32>(row & 3, row >> 2u);
    return textureLoad(cut_ground, tile * 4 + offset, 0).r;
}

fn is_cut(block: vec2<i32>) -> bool {
    let row = ground_row(block);
    return ((row >> 16u) & (row >> u32(block.x & 15)) & 1u) == 1u;
}

// Whether the cut passes through air here. Unknown where no column is loaded, so false.
fn is_open(block: vec2<i32>) -> bool {
    let row = ground_row(block);
    return ((row >> 16u) & ~(row >> u32(block.x & 15)) & 1u) == 1u;
}

// One dark colour per material, so that cut ground looks the same from any distance. `within` is
// the place of `tex_uv` in its block, and `turn` maps steps across the block to steps in the texture.
fn cut_tone(tex_uv: vec2<f32>, tint: vec3<f32>, within: vec2<f32>, turn: mat2x2<f32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(block_texture));
    var sum = vec3<f32>(0.0);
    for (var i = 0u; i < 16u; i++) {
        let point = vec2<f32>(CUT_TEXELS[i % 4u], CUT_TEXELS[i / 4u]);
        let texel = fract(tex_uv + turn * (point - within)) * size;
        sum += textureLoad(block_texture, vec2<i32>(texel), 0).rgb;
    }
    // The brightest channel carries the corner shade from blocks above the cut.
    let even = sum / 16.0 * tint / max(max(tint.r, tint.g), max(tint.b, 1e-3));
    let grey = vec3<f32>(dot(even, vec3<f32>(0.2126, 0.7152, 0.0722)));
    return mix(grey, even, CUT_SATURATION) * CUT_SHADE;
}

// How much of a pixel the line around the cut covers. `within` is its place in `block`, and
// `across` and `down` are the blocks it spans along each screen axis.
fn cut_line(block: vec2<i32>, within: vec2<f32>, across: vec2<f32>, down: vec2<f32>) -> f32 {
    let pixel = max(sqrt(across * across + down * down), vec2<f32>(1e-6));
    let gap = min(within, 1.0 - within) / pixel;
    let side = select(vec2<i32>(-1), vec2<i32>(1), within > vec2<f32>(0.5));
    var nearest = 1e6;
    if is_open(block + vec2<i32>(side.x, 0)) {
        nearest = gap.x;
    }
    if is_open(block + vec2<i32>(0, side.y)) {
        nearest = min(nearest, gap.y);
    }
    if is_open(block + side) {
        nearest = min(nearest, max(gap.x, gap.y));
    }
    let width = min(camera.section.w, CUT_LINE_SHARE / max(pixel.x, pixel.y));
    return clamp(width + 0.5 - nearest, 0.0, 1.0);
}

// Depth-only pass from the sun.
@fragment
fn fragment_shadow(input: VertexOutput) {
    if outside_section(input.block_y, input.normal.y) {
        discard;
    }
    let alpha = textureSample(block_texture, block_sampler, input.tex_uv).a * input.tint.a;
    let owner = floor((input.local_xz + 0.5 - input.normal.xz * 0.25) / 16.0);
    let index = cell_index(input.chunk + vec2<i32>(owner));
    if input.opacity == 0.0 || (input.role == ROLE_MERGED && displacement(index) > 0.0) {
        discard;
    }
    if alpha_mode == 1u && alpha < 0.5 {
        discard;
    }
}

@fragment
fn fragment_scene(
    input: VertexOutput,
    @builtin(front_facing) front_facing: bool,
) -> @location(0) vec4<f32> {
    // Derivatives need uniform control flow. Centroid positions jump at quad edges, so
    // `relative` stands in for `local_xz`.
    let across = dpdx(input.relative.xz);
    let down = dpdy(input.relative.xz);
    let uv_steps = mat2x2<f32>(dpdx(input.tex_uv), dpdy(input.tex_uv));
    if outside_section(input.block_y, input.normal.y) {
        discard;
    }
    let base = textureSample(block_texture, block_sampler, input.tex_uv) * input.tint;
    let owner = floor((input.local_xz + 0.5 - input.normal.xz * 0.25) / 16.0);
    let index = cell_index(input.chunk + vec2<i32>(owner));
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
        if environment.motion.x == STYLE_GROW {
            let block = vec3<i32>(floor(
                vec3<f32>(input.local_xz.x, input.block_y, input.local_xz.y) + 0.5
                    - input.normal.xyz * 0.25,
            ));
            let shown = grown(block, input.chunk, index, owner, input.opacity);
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
    var albedo = base.rgb;
    var line = 0.0;
    if camera.section.w > 0.0 && alpha_mode == 0u && normal.y > 0.9
        && abs(input.block_y - camera.section.y - 0.5) < 0.02 {
        let corner = floor(input.local_xz + 0.5);
        let block = input.chunk * 16 + vec2<i32>(corner);
        if is_cut(block) {
            let within = input.relative.xz - render_origin(input.chunk) + 0.5 - corner;
            let steps = mat2x2<f32>(down.y, -across.y, -down.x, across.x);
            let turn = uv_steps * steps * (1.0 / determinant(steps));
            albedo = cut_tone(input.tex_uv, input.tint.rgb, within, turn);
            line = cut_line(block, within, across, down);
        }
    }
    let palette = lighting(input.relative, normal);
    var color = albedo * face_light(normal) * palette.light;
    color = mix(color, CUT_LINE, line);
    if environment.fog.x > 0.0 && input.role != ROLE_SEAM {
        let point = clamp((input.local_xz + 0.5) / 16.0 - owner, vec2<f32>(0.0), vec2<f32>(1.0));
        var ray = environment.fog.yz;
        if environment.fog.x == 1.0 {
            let from_eye = (render_origin(input.chunk) + input.local_xz) - environment.fog.yz;
            ray = from_eye / max(length(from_eye), 16.0);
        }
        let haze = boundary_fog(index, point, ray, normal.xz);
        color = mix(color, palette.fog, 0.36 * haze);
    }
    color = mix(color, palette.fog, 0.85 * mist * mist);
    // Blended materials use straight alpha, solid and cutout passes use premultiplied alpha.
    if alpha_mode == 2u {
        return vec4<f32>(color, base.a * fade);
    }
    return vec4<f32>(color * fade, fade);
}
