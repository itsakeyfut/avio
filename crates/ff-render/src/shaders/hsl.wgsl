// Hue / saturation / lightness adjustment. Converts the stored RGB to HSL,
// applies a hue rotation, a saturation multiplier, and a lightness offset, then
// converts back. Operates on the stored (non-linearised) values, matching the
// other colour nodes.

@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> u: HslUniforms;

// Matches Rust HslUniforms (field order/size kept in sync).
struct HslUniforms {
    hue_shift:  f32,   // degrees, -180..180
    saturation: f32,   // multiplier (0 = grey, 1 = unchanged)
    lightness:  f32,   // additive offset, -1..1
    _pad:       f32,
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let color = textureLoad(input_tex, vec2<i32>(in.position.xy), 0);
    var hsl = rgb_to_hsl(color.rgb);
    hsl.x = hsl.x + u.hue_shift / 360.0;
    hsl.y = clamp(hsl.y * u.saturation, 0.0, 1.0);
    hsl.z = clamp(hsl.z + u.lightness, 0.0, 1.0);
    let rgb = hsl_to_rgb(hsl);
    return vec4<f32>(rgb, color.a);
}
