struct Place {
    // Left, top, right and bottom, in clip space.
    corners: vec4<f32>,
    // How the colours are coded: 0 as the screen shows them, 1 as PQ, 2 as HLG.
    coded: f32,
    // The brightest the video gets and how bright plain white is, in cd/m².
    peak: f32,
    white: f32,
    // 1 when mpv's rgb30 has red and blue where the texture format names the reverse.
    swap_rb: f32,
}

@group(0) @binding(0) var<uniform> place: Place;
@group(0) @binding(1) var picture: texture_2d<f32>;
@group(0) @binding(2) var smooth_pixels: sampler;

struct Corner {
    @builtin(position) at: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn corner(@builtin(vertex_index) i: u32) -> Corner {
    let uv = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let c = place.corners;
    return Corner(vec4<f32>(mix(c.xy, c.zw, uv), 0.0, 1.0), uv);
}

// Rune blends in sRGB, so the picture's colours go through as they are. mpv leaves the fourth
// byte undefined.
@fragment fn pixel(c: Corner) -> @location(0) vec4<f32> {
    var coded = textureSampleLevel(picture, smooth_pixels, c.uv, 0.0).rgb;
    if place.swap_rb == 1.0 {
        coded = coded.bgr;
    }
    if place.coded == 0.0 {
        return vec4<f32>(coded, 1.0);
    }
    return vec4<f32>(for_this_screen(coded), 1.0);
}

// PQ (SMPTE ST 2084), to and from cd/m².
fn pq_to_light(v: vec3<f32>) -> vec3<f32> {
    let p = pow(v, vec3<f32>(1.0 / 78.84375));
    let y = max(p - 0.8359375, vec3<f32>(0.0)) / (18.8515625 - 18.6875 * p);
    return 10000.0 * pow(y, vec3<f32>(1.0 / 0.1593017578125));
}

fn light_to_pq(light: f32) -> f32 {
    let y = pow(light / 10000.0, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y), 78.84375);
}

// HLG (ITU-R BT.2100), as a screen of 1,000 cd/m² shows it.
fn hlg_to_light(v: vec3<f32>) -> vec3<f32> {
    let bright = (exp((v - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
    let scene = select(bright, v * v / 3.0, v <= vec3<f32>(0.5));
    let luma = dot(scene, vec3<f32>(0.2627, 0.6780, 0.0593));
    return 1000.0 * scene * pow(max(luma, 1e-6), 0.2);
}

// Two-segment monotonic Hermite spline in PQ space: lifts dark/mid tones gently toward
// libplacebo's spline look while compressing highlights smoothly under SDR white.
fn ease(light: f32) -> f32 {
    if light <= 0.0 {
        return 0.0;
    }
    let src_max = light_to_pq(max(place.peak, place.white));
    let dst_max = light_to_pq(place.white);
    if src_max <= dst_max + 1e-5 {
        return min(light, place.white);
    }
    let x = min(light_to_pq(light), src_max);
    let ref_span = light_to_pq(1000.0) - dst_max;
    let blend = clamp((src_max - dst_max) / max(ref_span, 1e-5), 0.0, 1.0);
    let kx = min(light_to_pq(40.0), dst_max * 0.82);
    let ky = min(kx * (1.0 + 0.045 * blend), dst_max * 0.82);
    let sec_lo = ky / max(kx, 1e-6);
    let sec_hi = (dst_max - ky) / max(src_max - kx, 1e-6);
    let s0 = min(1.0, 2.5 * sec_lo);
    let s1 = min(1.0 - 0.48 * blend, 2.5 * min(sec_lo, sec_hi));
    var pq: f32;
    if x <= kx {
        let t = x / max(kx, 1e-6);
        let t2 = t * t;
        let t3 = t2 * t;
        pq = (t3 - 2.0 * t2 + t) * (s0 * kx)
            + (-2.0 * t3 + 3.0 * t2) * ky
            + (t3 - t2) * (s1 * kx);
    } else {
        let dx = max(src_max - kx, 1e-6);
        let t = (x - kx) / dx;
        let t2 = t * t;
        let t3 = t2 * t;
        pq = (2.0 * t3 - 3.0 * t2 + 1.0) * ky
            + (t3 - 2.0 * t2 + t) * (s1 * dx)
            + (-2.0 * t3 + 3.0 * t2) * dst_max;
    }
    return pq_to_light(vec3<f32>(clamp(pq, 0.0, dst_max))).x;
}

fn compress_channel(dist: f32, threshold: f32) -> f32 {
    if dist <= threshold {
        return dist;
    }
    let span = 1.0 - threshold;
    let over = dist - threshold;
    return threshold + span * over / (span + over);
}

// Smooth per-channel gamut compression (ACES RGC style) with BT.709 luminance preservation,
// keeping in-gamut colours untouched while avoiding neon clipping and cyan/magenta shifts.
fn compress_gamut(rgb: vec3<f32>) -> vec3<f32> {
    let luma_w = vec3<f32>(0.2126, 0.7152, 0.0722);
    let y_in = max(dot(rgb, luma_w), 0.0);
    let a = max(max(rgb.r, rgb.g), max(rgb.b, 1e-6));
    let dr = compress_channel((a - rgb.r) / a, 0.88);
    let dg = compress_channel((a - rgb.g) / a, 0.88);
    let db = compress_channel((a - rgb.b) / a, 0.90);
    var out = a * (vec3<f32>(1.0) - vec3<f32>(dr, dg, db));
    let y_out = dot(out, luma_w);
    if y_out > 1e-6 {
        out = out * (y_in / y_out);
    }
    let top = max(max(out.r, out.g), out.b);
    if top > 1.0 {
        let yc = min(y_in, 1.0);
        if top > yc + 1e-6 {
            let k = (1.0 - yc) / (top - yc);
            out = mix(vec3<f32>(yc), out, k);
        } else {
            out = vec3<f32>(yc);
        }
    }
    return max(out, vec3<f32>(0.0));
}

fn for_this_screen(coded: vec3<f32>) -> vec3<f32> {
    var light: vec3<f32>;
    if place.coded == 1.0 {
        light = pq_to_light(coded);
    } else {
        light = hlg_to_light(coded);
    }
    // All three by the same amount, which keeps the hue.
    let most = max(max(light.r, light.g), max(light.b, 1e-4));
    let shown = light * (ease(most) / most / place.white);
    // BT.2020's colours in BT.709's.
    let rgb = vec3<f32>(
        dot(shown, vec3<f32>(1.660491, -0.587641, -0.072850)),
        dot(shown, vec3<f32>(-0.124550, 1.132900, -0.008349)),
        dot(shown, vec3<f32>(-0.018151, -0.100579, 1.118730)),
    );
    return pow(compress_gamut(rgb), vec3<f32>(1.0 / 2.2));
}
