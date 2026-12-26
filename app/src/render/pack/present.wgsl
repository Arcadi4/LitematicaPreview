// Shows the finished picture of a pack, whose row 0 is the bottom one and whose values are sRGB
// encoded, and measures the depth at its centre.

@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(0) var depth_buffer: texture_depth_2d;

struct Screen {
    @builtin(position) position: vec4<f32>,
    // From the bottom left corner.
    @location(0) uv: vec2<f32>,
};

@vertex
fn vertex_screen(@builtin(vertex_index) i: u32) -> Screen {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return Screen(vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0), uv);
}

// The target encodes what it stores, so the picture is decoded first.
fn decode(encoded: vec3<f32>) -> vec3<f32> {
    let low = encoded / 12.92;
    let high = pow((encoded + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, encoded <= vec3<f32>(0.04045));
}

@fragment
fn fragment_picture(screen: Screen) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(picture));
    let texel = vec2<i32>(min(screen.uv * size, size - 1.0));
    let encoded = clamp(textureLoad(picture, texel, 0).rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(decode(encoded), 1.0);
}

@fragment
fn fragment_depth() -> @location(0) vec4<f32> {
    let centre = vec2<i32>(textureDimensions(depth_buffer) / vec2<u32>(2u));
    return vec4<f32>(textureLoad(depth_buffer, centre, 0));
}
