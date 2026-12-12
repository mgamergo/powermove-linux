struct Params {
    channels: u32,
    target_width: u32,
    target_height: u32,
    mastering_mode: u32,
    mastering_source: f32,
    mastering_target: f32,
    mastering_reference: f32,
    pad0: f32,
};
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: Params;

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4f {
    var positions = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    return vec4f(positions[index], 0.0, 1.0);
}

fn dec(v: f32) -> f32 {
    let m = abs(v);
    return sign(v) * select(pow((m + 0.055) / 1.055, 2.4), m / 12.92, m <= 0.04045);
}

// The SDR delivery rule on one premultiplied, display-encoded sample: each
// straight colour is mapped into the SDR gamut. PQ/HLG mastering skips this
// SDR mapping so encoded output can use the light above reference white. The
// range overlay below still classifies the unmapped floating-point texel.
fn deliver(c: vec4f) -> vec4f {
    if params.mastering_mode == 1u || params.mastering_mode == 2u || c.a <= 0.0 {
        return c;
    }
    let may_unpremultiply = c.a >= 0.000244140625;
    let straight_alpha = c.a <= 1.0 && may_unpremultiply;
    var straight = c.rgb;
    if straight_alpha {
        straight = c.rgb / c.a;
    }
    straight = pm_css_gamut_srgb(straight);
    if straight_alpha {
        straight = straight * c.a;
    }
    return vec4f(straight, c.a);
}


fn pq(n: f32) -> f32 {
    let y = pow(max(n, 0.0) / 10000.0, 2610.0 / 16384.0);
    return pow(
        (3424.0 / 4096.0 + 2413.0 / 128.0 * y) / (1.0 + 2392.0 / 128.0 * y),
        2523.0 / 32.0,
    );
}

fn unpq(e: f32) -> f32 {
    let p = pow(max(e, 0.0), 32.0 / 2523.0);
    return 10000.0 * pow(
        max(p - 3424.0 / 4096.0, 0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p),
        16384.0 / 2610.0,
    );
}

// BT.2390 in display light, matching viewer.metal and pm_color::tonemap.
fn eetf(n: f32, source_peak: f32, target_peak: f32) -> f32 {
    let pw = pq(source_peak);
    let m = pq(target_peak) / pw;
    let e = clamp(pq(n) / pw, 0.0, 1.0);
    let k = 1.5 * m - 0.5;
    if m >= 1.0 || e < k {
        return unpq(e * pw);
    }
    let t = (e - k) / (1.0 - k);
    let t2 = t * t;
    let t3 = t2 * t;
    return unpq(((2.0 * t3 - 3.0 * t2 + 1.0) * k + (t3 - 2.0 * t2 + t) * (1.0 - k) + (-2.0 * t3 + 3.0 * t2) * m) * pw);
}

fn hlg(l: f32) -> f32 {
    if l <= 1.0 / 12.0 {
        return sqrt(3.0 * max(l, 0.0));
    }
    return 0.17883277 * log(12.0 * l - 0.28466892) + 0.55991073;
}

// Convert linear Rec.709 through the viewer's linear-P3 working colour into
// the BT.2020 HDR signal selected by Mastering::params. Mode 1 is PQ and
// mode 2 HLG; other modes are not HDR presentation on Linux.
fn mastering(v: vec3f) -> vec3f {
    let p3 = vec3f(
        0.8224621 * v.r + 0.1775380 * v.g,
        0.0331941 * v.r + 0.9668058 * v.g,
        0.0170827 * v.r + 0.0723974 * v.g + 0.9105199 * v.b,
    );
    var c = vec3f(
        0.753833 * p3.r + 0.198597 * p3.g + 0.047570 * p3.b,
        0.045744 * p3.r + 0.941777 * p3.g + 0.012479 * p3.b,
        -0.001210 * p3.r + 0.017602 * p3.g + 0.983609 * p3.b,
    ) * params.mastering_reference;
    c = vec3f(
        eetf(c.r, params.mastering_source, params.mastering_target),
        eetf(c.g, params.mastering_source, params.mastering_target),
        eetf(c.b, params.mastering_source, params.mastering_target),
    );
    if params.mastering_mode == 1u {
        return vec3f(pq(c.r), pq(c.g), pq(c.b));
    }
    c = max(c / params.mastering_target, vec3f(0.0));
    let y = dot(c, vec3f(0.2627, 0.6780, 0.0593));
    let gamma = 1.2 + 0.42 * (log2(params.mastering_target / 1000.0) / log2(10.0));
    c = c * select(0.0, pow(y, 1.0 / gamma - 1.0), y > 0.0);
    return vec3f(hlg(c.r), hlg(c.g), hlg(c.b));
}

fn texel(i: vec2i, size: vec2i) -> vec4f {
    return deliver(textureLoad(source, vec2u(clamp(i, vec2i(0), size - vec2i(1))), 0));
}

// A bilinear tap at uv (clamped to the edge) of delivered texels. Delivery is
// per source texel, before interpolation: a reduction averages what the SDR
// delivery holds, never light above white.
fn tap(uv: vec2f) -> vec4f {
    let size = vec2i(textureDimensions(source));
    let q = uv * vec2f(size) - vec2f(0.5);
    let i = vec2i(floor(q));
    let f = q - floor(q);
    return mix(
        mix(texel(i, size), texel(i + vec2i(1, 0), size), f.x),
        mix(texel(i + vec2i(0, 1), size), texel(i + vec2i(1, 1), size), f.x),
        f.y,
    );
}

// Match viewer.metal's presentation scaling: bilinear for enlargement and a
// footprint average of up to 6x6 bilinear taps for reduction, all in
// premultiplied delivered values. Channel conversion happens only afterwards.
fn scaled(p: vec2f, extent: vec2f) -> vec4f {
    let size = vec2f(textureDimensions(source));
    let ratio = size / extent;
    let k = vec2i(clamp(ceil(ratio), vec2f(1.0), vec2f(6.0)));
    if k.x == 1 && k.y == 1 {
        return tap(p / extent);
    }
    let corner = p - vec2f(0.5);
    var sum = vec4f(0.0);
    for (var j = 0; j < k.y; j++) {
        for (var i = 0; i < k.x; i++) {
            let q = corner + (vec2f(f32(i), f32(j)) + vec2f(0.5)) / vec2f(k);
            sum += tap(q / extent);
        }
    }
    return sum / f32(k.x * k.y);
}

@fragment
fn fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let out_size = vec2f(f32(params.target_width), f32(params.target_height));
    let uv = position.xy / out_size;
    var c = scaled(position.xy, out_size);
    var v = vec3f(0.0);
    if c.a > 0.0 {
        v = c.rgb / c.a;
    }
    if params.channels >= 1u && params.channels <= 3u {
        let channel = params.channels - 1u;
        v = vec3f(v[channel]);
        c.a = 1.0;
    } else if params.channels == 4u {
        v = vec3f(c.a);
        c.a = 1.0;
    } else if params.channels == 5u {
        v = mix(v * c.a, vec3f(1.0, 0.0, 0.0), 0.5 * (1.0 - c.a));
        c.a = 1.0;
    } else if params.channels == 6u {
        // Match viewer.metal: classify the nearest pre-map floating-point
        // texel in linear light, never the clipped 8-bit presentation texel.
        // Linux presents the SDR view, whose peak is 1.0 in Rec. 709.
        let size = vec2f(textureDimensions(source));
        let at = vec2u(clamp(floor(uv * size), vec2f(0.0), size - vec2f(1.0)));
        let r = textureLoad(source, at, 0);
        var e = vec3f(0.0);
        if r.a > 0.0 {
            e = r.rgb / r.a;
        }
        let l = vec3f(dec(e.r), dec(e.g), dec(e.b));
        let over = max(l.r, max(l.g, l.b)) > 1.0005;
        let outside = min(l.r, min(l.g, l.b)) < -0.0005;
        if over {
            v = mix(v, vec3f(1.0, 0.0, 1.0), 0.6);
        }
        if outside {
            v = mix(v, vec3f(0.0, 1.0, 1.0), 0.6);
        }
    }
    if params.mastering_mode == 1u || params.mastering_mode == 2u {
        v = vec3f(dec(v.r), dec(v.g), dec(v.b));
        v = mastering(v);
    }
    return vec4f(v * c.a, c.a);
}
