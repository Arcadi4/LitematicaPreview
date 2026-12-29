// The loading surface shares rune-fx's Globals, liquid_metal and studio lighting.
// xy: light in points relative to the mark, z: time, w: downloaded fraction.
@group(0) @binding(3) var<uniform> loading: vec4f;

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
    return min(min(edge, spoke), corner) - 6.8;
}

@fragment
fn mark_fragment(@builtin(position) pixel_pos: vec4f) -> @location(0) vec4f {
    let scale = g.viewport.x / 288.0;
    let p = (pixel_pos.xy - 0.5 * g.viewport) / scale;
    let d = emblem(p);
    let grad = vec2f(dpdx(d), dpdy(d)) * scale;
    let lamp = loading.xy - p;
    let spot = gauss(length(lamp), 34.0);
    let level = mix(94.0, -94.0, loading.w);
    let depth = p.y - level;
    let blue = smoothstep(-2.0, 2.0, depth);
    let waterline = gauss(depth, 3.0) * gauss(d, 7.0);
    let ice = vec3f(0.22, 0.65, 1.0);
    let shadow = gauss(max(0.0, emblem(p - vec2f(0, 4))), 5.0) * 0.22;
    let spill = 0.2 * spot + 0.16 * gauss(d, 16.0) * blue + 0.32 * waterline;
    var result = vec4f(ice * spill, spill + shadow * (1.0 - spill));
    if (d < 0.5 / scale) {
        var c: Ctx;
        c.p = p;
        // Feed the emblem's local normal to Rune's circular bevel.
        c.q = grad * 6.0;
        c.half = vec2f(6.0);
        c.r = 6.0;
        c.d = d;
        c.t = loading.z;
        c.seed = 37u;
        var i: Inst;
        i.aux.y = 1.0;
        i.c0 = vec4f(mix(vec3f(0.66, 0.74, 0.88), vec3f(0.028, 0.39, 0.96), blue), 1);
        i.c1 = vec4f(1.0 + 1.3 * spot);
        i.p0 = vec4f(0.55, 75.0, 0.72, 4.6);
        i.p1 = vec4f(0.0, -0.45 + loading.x * 0.004, 0.1, 1.1);
        let metal = liquid_metal(i, c, 1.0, pixel_pos.xy).rgb;
        let specular = pow(max(0.0, dot(normalize(vec3f(grad, 0.65)), normalize(vec3f(lamp, 18.0)))), 6.0);
        let light = ice * (0.018 + 0.045 * blue + 0.27 * spot + waterline) + vec3f(1.8 * specular * spot);
        result = mix(result, vec4f(to_srgb(shoulder(metal + light)), 1.0), clamp(0.5 - d * scale, 0.0, 1.0));
    }
    return result;
}
