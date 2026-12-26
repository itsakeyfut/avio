@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var tex_sampler: sampler;
@group(0) @binding(2) var<uniform> u: ColorGradeUniforms;

struct ColorGradeUniforms {
    brightness:  f32,
    contrast:    f32,
    saturation:  f32,
    temperature: f32,
    tint:        f32,
    _pad0:       f32,
    _pad1:       f32,
    _pad2:       f32,
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let color = textureSample(input_tex, tex_sampler, in.uv);
    var rgb = color.rgb;

    rgb = rgb + u.brightness;

    // Contrast: pivot at 0.5.
    rgb = (rgb - 0.5) * u.contrast + 0.5;

    // Temperature (warm/cool): shift R and B in opposite directions.
    rgb.r = rgb.r + u.temperature * 0.1;
    rgb.b = rgb.b - u.temperature * 0.1;

    // Tint (green ↔ magenta): shift G.
    rgb.g = rgb.g + u.tint * 0.1;

    // Saturation: blend toward luma (BT.709 coefficients).
    let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    rgb = mix(vec3<f32>(luma), rgb, u.saturation);

    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, color.a);
}
