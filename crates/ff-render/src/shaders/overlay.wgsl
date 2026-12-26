// Porter-Duff "src over dst" alpha compositing.
@group(0) @binding(0) var tex_base:    texture_2d<f32>;
@group(0) @binding(1) var tex_overlay: texture_2d<f32>;
@group(0) @binding(2) var tex_sampler: sampler;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let base    = textureSample(tex_base,    tex_sampler, in.uv);
    let overlay = textureSample(tex_overlay, tex_sampler, in.uv);
    // src over dst: out_rgb = overlay.rgb * overlay.a + base.rgb * (1 - overlay.a)
    let alpha_ov = overlay.a;
    let out_rgb  = overlay.rgb * alpha_ov + base.rgb * (1.0 - alpha_ov);
    let out_a    = alpha_ov + base.a * (1.0 - alpha_ov);
    return vec4<f32>(out_rgb, out_a);
}
