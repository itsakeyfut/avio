// Divides each colour by its alpha, turning premultiplied colour into straight
// colour, as FFmpeg's `unpremultiply` does: a pixel that is fully transparent or
// fully opaque is left as it is. Purely per-texel, so it uses `textureLoad`.

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vertex_idx: u32) -> VertexOutput {
    var positions = array<vec2<f32>, 6>(
        vec2<f32>(-1.0,  1.0), vec2<f32>( 1.0,  1.0), vec2<f32>(-1.0, -1.0),
        vec2<f32>(-1.0, -1.0), vec2<f32>( 1.0,  1.0), vec2<f32>( 1.0, -1.0),
    );
    var out: VertexOutput;
    out.position = vec4<f32>(positions[vertex_idx], 0.0, 1.0);
    return out;
}

@group(0) @binding(0) var input_tex: texture_2d<f32>;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let color = textureLoad(input_tex, vec2<i32>(in.position.xy), 0);
    if (color.a <= 0.0 || color.a >= 1.0) {
        return color;
    }
    return vec4<f32>(min(color.rgb / color.a, vec3<f32>(1.0)), color.a);
}
