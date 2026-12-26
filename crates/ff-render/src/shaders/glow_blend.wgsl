// Glow pass 2: additive blend. Adds the blurred highlights (scaled by
// `intensity`) back onto the original frame and clamps to [0, 1].

@group(0) @binding(0) var original_tex: texture_2d<f32>;
@group(0) @binding(1) var glow_tex: texture_2d<f32>;
@group(0) @binding(2) var<uniform> u: BlendUniforms;

// Matches Rust BlendUniforms (field order/size kept in sync).
struct BlendUniforms {
    intensity: f32,   // additive weight of the glow layer
    _pad0:     f32,
    _pad1:     f32,
    _pad2:     f32,
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(in.position.xy);
    let base = textureLoad(original_tex, coord, 0);
    let glow = textureLoad(glow_tex, coord, 0).rgb;
    let rgb = clamp(base.rgb + glow * u.intensity, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, base.a);
}
