// Motion blur via exponential-decay accumulation: blend the current frame with
// the retained previous output. `prev_weight` (uniform) is the weight of the
// accumulated frame; 0 = current frame only (no blur). The Rust side keeps the
// output as the next frame's `prev`, so the blur builds up over time.
@group(0) @binding(0) var tex_current: texture_2d<f32>;
@group(0) @binding(1) var tex_prev: texture_2d<f32>;
@group(0) @binding(2) var<uniform> u: MotionBlurUniforms;

struct MotionBlurUniforms {
    prev_weight: f32,
    _pad0:       f32,
    _pad1:       f32,
    _pad2:       f32,
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(in.position.xy);
    let current = textureLoad(tex_current, coord, 0);
    let prev = textureLoad(tex_prev, coord, 0);
    return mix(current, prev, u.prev_weight);
}
