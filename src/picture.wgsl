// Left, top, right and bottom, in clip space.
@group(0) @binding(0) var<uniform> corners: vec4<f32>;
@group(0) @binding(1) var picture: texture_2d<f32>;
@group(0) @binding(2) var smooth_pixels: sampler;

struct Corner {
    @builtin(position) at: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn corner(@builtin(vertex_index) i: u32) -> Corner {
    let uv = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    return Corner(vec4<f32>(mix(corners.xy, corners.zw, uv), 0.0, 1.0), uv);
}

// Rune blends in sRGB, so the picture's colours go through as they are. mpv leaves the fourth
// byte undefined.
@fragment fn pixel(c: Corner) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSampleLevel(picture, smooth_pixels, c.uv, 0.0).rgb, 1.0);
}
