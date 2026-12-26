struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

struct SceneSlot {
    rect: vec4<f32>,
    clip: vec4<f32>,
    fade: vec4<u32>,
    origin: vec2<f32>,
    stops: vec2<f32>,
}

@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var filtering: sampler;
@group(0) @binding(2) var<uniform> slot: SceneSlot;

@vertex
fn vs(@builtin(vertex_index) index: u32, @builtin(instance_index) crop: u32) -> Vertex {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    // Rune's Metal compiler has no `unpack2x16unorm`.
    let margins = vec2<f32>(vec2<u32>(crop & 0xffffu, crop >> 16u)) / 65535.0;
    let v = mix(margins.x, 1.0 - margins.y, uv.y);
    return Vertex(vec4<f32>(2.0 * uv.x - 1.0, 1.0 - 2.0 * uv.y, 0.0, 1.0), vec2<f32>(uv.x, v));
}

@fragment
fn fs(vertex: Vertex) -> @location(0) vec4<f32> {
    if slot.rect.z > 0.0 {
        // A layer or a partial repaint can expose only part of the original slot.
        let p = vertex.position.xy + slot.origin;
        let uv = (p - slot.rect.xy) / slot.rect.zw;
        let coverage = clip_alpha_stops(p, slot.clip, slot.fade, slot.stops);
        return textureSample(scene, filtering, uv) * coverage;
    }
    return textureSample(scene, filtering, vertex.uv);
}
