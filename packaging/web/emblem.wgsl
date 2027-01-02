// xy: soft light position relative to the mark, z: dark surface.
@group(0) @binding(3) var<uniform> lamp: vec4f;

@vertex
fn mark_vertex(@builtin(vertex_index) id: u32) -> @builtin(position) vec4f {
    let corners = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    return vec4f(corners[id], 0, 1);
}

// Fold the three faces of the app icon onto one 120-degree sector.
fn emblem(p: vec2f) -> f32 {
    var q = vec2f(abs(p.x), p.y);
    if (q.y > -q.x * 0.57735027) {
        q = vec2f(abs(0.8660254 * q.y - 0.5 * q.x), -0.8660254 * q.x - 0.5 * q.y);
    }
    let edge = segdist(q, vec2f(0, -76), vec2f(65.82, -38)).x;
    let spoke = segdist(q, vec2f(0), vec2f(0, -49)).x;
    let corner = min(segdist(q, vec2f(32, -31), vec2f(43, -24.65)).x,
                     segdist(q, vec2f(43, -24.65), vec2f(43, -12)).x);
    return min(min(edge, spoke), corner) - 5.8;
}

@fragment
fn mark_fragment(@builtin(position) pixel_pos: vec4f) -> @location(0) vec4f {
    let scale = g.viewport.x / 288.0;
    let p = (pixel_pos.xy - 0.5 * g.viewport) / scale;
    let d = emblem(p);
    let grad = vec2f(dpdx(d), dpdy(d)) * scale;
    let dark = lamp.z > 0.5;
    let falloff = gauss(length(lamp.xy - p), 105.0);
    let shadow = gauss(max(0.0, emblem(p - vec2f(0, 2.5))), 4.0);
    var result = vec4f(0, 0, 0, shadow * select(0.08, 0.16, dark));
    if (d < 0.5 / scale) {
        var c: Ctx;
        // Feed the emblem's local normal to Rune's circular bevel.
        c.q = grad * 6.0;
        c.half = vec2f(6.0);
        c.r = 6.0;
        c.d = d;
        var i: Inst;
        i.aux.y = 1.0;
        let base = select(vec3f(0.06, 0.073, 0.095), vec3f(0.4, 0.43, 0.48), dark);
        i.c0 = vec4f(base * (0.74 + 0.9 * falloff), 1);
        i.p0 = vec4f(0.68, 0.0, 2.8, atan2(lamp.x, -lamp.y));
        let satin = plastic(i, c, 1.0, pixel_pos.xy).rgb;
        result = mix(result, vec4f(to_srgb(satin), 1.0), clamp(0.5 - d * scale, 0.0, 1.0));
    }
    return result;
}
