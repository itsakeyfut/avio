// Bilinear-sampled blit — used by ScaleNode.
// The GPU pipeline writes to whatever output texture size was created by
// the graph, achieving resampling at no extra cost.
@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var tex_sampler: sampler;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(input_tex, tex_sampler, in.uv);
}
