// Renders one mip level from the level above it, which is bound alone. Each fragment entry point
// serves one sample type.

@group(0) @binding(0) var color_level: texture_2d<f32>;
@group(0) @binding(0) var depth_level: texture_depth_2d;
@group(0) @binding(0) var sint_level: texture_2d<i32>;
@group(0) @binding(0) var uint_level: texture_2d<u32>;

@vertex
fn vertex_screen(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let ndc = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    return vec4<f32>(ndc, 0.0, 1.0);
}

struct Footprint {
    low: vec2<i32>,
    high: vec2<i32>,
    weight: vec2<f32>,
};

// The four texels around a pixel's centre. Filtering by hand also covers formats the GPU cannot
// filter. Odd sizes shift the weights instead of dropping the last row.
fn footprint(pixel: vec2<f32>, size: vec2<u32>) -> Footprint {
    let halved = max(size / vec2<u32>(2u), vec2<u32>(1u));
    let at = pixel * (vec2<f32>(size) / vec2<f32>(halved)) - 0.5;
    let low = floor(at);
    let corner = vec2<i32>(low);
    return Footprint(
        corner,
        min(corner + vec2<i32>(1), vec2<i32>(size) - vec2<i32>(1)),
        at - low,
    );
}

@fragment
fn mip_float(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let f = footprint(position.xy, textureDimensions(color_level));
    let below = mix(
        textureLoad(color_level, f.low, 0),
        textureLoad(color_level, vec2<i32>(f.high.x, f.low.y), 0),
        f.weight.x,
    );
    let above = mix(
        textureLoad(color_level, vec2<i32>(f.low.x, f.high.y), 0),
        textureLoad(color_level, f.high, 0),
        f.weight.x,
    );
    return mix(below, above, f.weight.y);
}

@fragment
fn mip_depth(@builtin(position) position: vec4<f32>) -> @builtin(frag_depth) f32 {
    let f = footprint(position.xy, textureDimensions(depth_level));
    let below = mix(
        textureLoad(depth_level, f.low, 0),
        textureLoad(depth_level, vec2<i32>(f.high.x, f.low.y), 0),
        f.weight.x,
    );
    let above = mix(
        textureLoad(depth_level, vec2<i32>(f.low.x, f.high.y), 0),
        textureLoad(depth_level, f.high, 0),
        f.weight.x,
    );
    return mix(below, above, f.weight.y);
}

@fragment
fn mip_sint(@builtin(position) position: vec4<f32>) -> @location(0) vec4<i32> {
    let f = footprint(position.xy, textureDimensions(sint_level));
    return textureLoad(sint_level, f.low, 0);
}

@fragment
fn mip_uint(@builtin(position) position: vec4<f32>) -> @location(0) vec4<u32> {
    let f = footprint(position.xy, textureDimensions(uint_level));
    return textureLoad(uint_level, f.low, 0);
}
