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

// Leaves the dark and middle tones and eases what's brighter in under white (ITU-R BT.2390).
fn ease(light: f32) -> f32 {
    let top = light_to_pq(place.peak);
    let white = light_to_pq(place.white) / top;
    let v = min(light_to_pq(light) / top, 1.0);
    let knee = 1.5 * white - 0.5;
    if v <= knee {
        return light;
    }
    let t = (v - knee) / (1.0 - knee);
    let t2 = t * t;
    let t3 = t2 * t;
    let eased = (2.0 * t3 - 3.0 * t2 + 1.0) * knee
        + (t3 - 2.0 * t2 + t) * (1.0 - knee)
        + (3.0 * t2 - 2.0 * t3) * white;
    return pq_to_light(vec3<f32>(eased * top)).x;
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
    return pow(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
}
