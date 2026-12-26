// Linear cross-fade: `tex_from` mixed into `tex_to` by `u.factor`.
@group(0) @binding(0) var tex_from: texture_2d<f32>;
@group(0) @binding(1) var tex_to:   texture_2d<f32>;
@group(0) @binding(2) var tex_sampler: sampler;
@group(0) @binding(3) var<uniform> u: CrossfadeUniforms;

struct CrossfadeUniforms {
    factor: f32,
    _pad0:  f32,
    _pad1:  f32,
    _pad2:  f32,
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let from_color = textureSample(tex_from, tex_sampler, in.uv);
    let to_color   = textureSample(tex_to,   tex_sampler, in.uv);
    return mix(from_color, to_color, u.factor);
}
