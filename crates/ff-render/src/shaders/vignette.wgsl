// Position-based radial vignette: darkens toward the corners with a smooth
// falloff. Purely per-texel (the output pixel depends only on its own colour and
// position), so it uses `textureLoad` and needs no sampler.

@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> u: VignetteUniforms;

// Matches Rust VignetteUniforms (field order/size kept in sync).
struct VignetteUniforms {
    radius:   f32,   // normalised distance where darkening begins (0..1)
    strength: f32,   // maximum darkening at the corners (0 = off, 1 = to black)
    feather:  f32,   // width of the falloff band past `radius`
    _pad:     f32,
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Distance from centre, normalised so a corner is ~1.0.
    let d = length(in.uv - vec2<f32>(0.5)) * 2.0;
    // Guard against feather == 0 making smoothstep's edges coincide (0/0).
    let edge1 = u.radius + max(u.feather, 1e-5);
    let v = smoothstep(u.radius, edge1, d);
    let factor = 1.0 - v * u.strength;

    let color = textureLoad(input_tex, vec2<i32>(in.position.xy), 0);
    return vec4<f32>(color.rgb * factor, color.a);
}
