// A 3x3 colour matrix on the stored (non-linearised) RGB, alpha kept. Each output
// channel is one row dotted with the input colour, then clamped to 0..1.

// Matches the Rust side: three rows, each padded to a vec4.
struct ColorMatrixUniforms {
    r: vec4<f32>,
    g: vec4<f32>,
    b: vec4<f32>,
}

@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var<uniform> u: ColorMatrixUniforms;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let color = textureLoad(input_tex, vec2<i32>(in.position.xy), 0);
    let rgb = vec3<f32>(
        dot(u.r.xyz, color.rgb),
        dot(u.g.xyz, color.rgb),
        dot(u.b.xyz, color.rgb),
    );
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), color.a);
}
