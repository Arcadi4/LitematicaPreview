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
    // x: directional sunlight level. Remaining components are unused padding.
    levels: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<uniform> lighting: Light;
@group(1) @binding(0) var<uniform> part: Part;
@group(2) @binding(0) var block_texture: texture_2d<f32>;
@group(2) @binding(1) var block_sampler: sampler;
// A zero-filled binding leaves the entire 4x4 patch visible.
@group(3) @binding(0) var<uniform> hidden: array<vec4<f32>, 4>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) tex_uv: vec2<f32>,
    @location(1) normal: vec4<f32>,
    @location(2) tint: vec4<f32>,
    // Source block space y before the camera's centring offset.
    @location(3) block_y: f32,
    @location(4) column: vec2<f32>,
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
    let world = local + camera.offset;
    output.position = camera.view_projection * vec4<f32>(world, 1.0);
    output.tex_uv = tex_uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    output.column = vec2<f32>(part.column, floor(part.column / 4.0)) + 0.5;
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
    let world = local + camera.offset;
    output.position = camera.view_projection * vec4<f32>(world, 1.0);
    output.tex_uv = tex_uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    output.column = vec2<f32>(part.column, floor(part.column / 4.0)) + 0.5;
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
    let uv = TERRAIN_UV[vertex_index] * span;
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
    let world = local + camera.offset;
    var output: VertexOutput;
    output.position = camera.view_projection * vec4<f32>(world, 1.0);
    output.tex_uv = uv;
    output.normal = normal;
    output.tint = tint;
    output.block_y = local.y;
    // Sample just inside the owning block on a shared vertical plane.
    output.column = (local.xz + 0.5 - normal.xz * 0.25) / 16.0;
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
    // A fixed screen-space threshold keeps depth writes and cutout edges intact.
    let cell = vec2<u32>(vec2<i32>(floor(input.column))) & vec2<u32>(3u);
    let fade = hidden[cell.y][cell.x];
    if fade > 0.0 {
        let pixel = floor(input.position.xy);
        let threshold = fract(52.982 * fract(dot(pixel, vec2<f32>(0.06711056, 0.00583715))));
        if threshold < fade {
            discard;
        }
    }
    if (alpha_mode == 1u && base.a < 0.5) {
        discard;
    }
    let normal = normalize(input.normal.xyz) * select(-1.0, 1.0, front_facing);
    let light = lighting.direction.w
        + lighting.levels.x * max(dot(normal, normalize(lighting.direction.xyz)), 0.0);
    let alpha = select(1.0, base.a, alpha_mode == 2u);
    return vec4<f32>(base.rgb * light, alpha);
}
