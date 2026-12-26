// Two-phase dip through a solid colour, reproducing FFmpeg's `fadeblack` /
// `fadewhite` (`vf_xfade.c`, FADEBLACK_TRANSITION). The colour is reached about a
// fifth of the way in and held through the middle -- not a linear ramp to the
// midpoint. Mirrors `DipToColorNode::process_cpu` so the CPU and GPU paths agree.
//
// `u.color` may sit outside [0, 1]: FFmpeg dips to luma 0 / 255, which expands past
// the displayable range. Nothing clamps until the write to the Rgba8Unorm target.
// Luma 0 and 255 expanded out of limited range: `-16 / 219` and `(255 - 16) / 219`.
const PLANE_MIN: f32 = -16.0 / 219.0;
const PLANE_MAX: f32 = 239.0 / 219.0;

@group(0) @binding(0) var tex_a: texture_2d<f32>;
@group(0) @binding(1) var tex_b: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var<uniform> u: DipUniforms;

struct DipUniforms {
    progress: f32,
    _pad0:    f32,
    _pad1:    f32,
    _pad2:    f32,
    color:    vec4<f32>,
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // FFmpeg's progress is the complement of ours.
    let g = 1.0 - u.progress;
    let phase = 0.2;
    let s1 = smoothstep(1.0 - phase, 1.0, g);
    let s2 = smoothstep(phase, 1.0, g);
    let a = textureSample(tex_a, samp, in.uv);
    let b = textureSample(tex_b, samp, in.uv);
    // The dip covers only what the two sides cover. The CPU route mixes the two
    // premultiplied sides with the dip colour as `xfade` does, takes the alpha from a
    // plain fade of the sides' alphas, and divides back by it. That division clamps
    // each YUV plane to its full range, so it is the luma that is held, to
    // `cov * [PLANE_MIN, PLANE_MAX]`, and the chroma survives. Capping each RGB
    // channel instead would grey out a dip whose clip colour is still in the mix.
    // So: the mix with the colour unscaled, its BT.709 luma clamped to that range by
    // moving all three channels together, at alpha `cov`. Where both sides are opaque
    // `cov` is 1 and the range sits outside what the Rgba8Unorm write keeps, so this
    // is the plain dip; where neither covers it is transparent, so whatever lies
    // behind the canvas shows through (#2098).
    let cov = a.a * g + b.a * (1.0 - g);
    let bg = u.color.rgb;
    let leaving  = a.rgb * s1 + bg * (1.0 - s1);
    let arriving = bg * s2 + b.rgb * (1.0 - s2);
    let mixed = leaving * g + arriving * (1.0 - g);
    let y = dot(mixed, vec3<f32>(0.2126, 0.7152, 0.0722));
    let held = clamp(y, cov * PLANE_MIN, cov * PLANE_MAX);
    return vec4<f32>(mixed + vec3<f32>(held - y), cov);
}
