# WGSL Coding Standards

> Shader **code** conventions for `ff-render`. GPU resource / pipeline conventions are in
> [gpu.md](./gpu.md). Related: [rust.md](./rust.md) (comment policy).

## References

- [WGSL spec](https://www.w3.org/TR/WGSL/) / [Naga](https://github.com/gfx-rs/naga) /
  [wgpu](https://docs.rs/wgpu)

---

## 1. File / module layout

- Shaders live under `ff-render/src/shaders/` as `.wgsl`.
- Code more than one shader needs goes in a prelude file in the same directory, composed in front of
  each shader that uses it. WGSL has no `import`, so the composition is `concat!` of `include_str!`s,
  and it is written in one place: `ff-render/src/shaders.rs`, which holds one `const` per shader.
  Every pipeline takes its source from that module. Do not copy the same math into every file.
  - `fullscreen.wgsl` is the full-screen vertex stage (`VertexOutput`, `vs_main`), composed into
    every shader. A shader whose vertex stage needs anything else keeps its own and is not composed
    with it.
  - Two functions with the same name are not the same function: share one only when the
    copies are the same arithmetic in `f32`, since algebraically equal expressions round
    differently. `blend.wgsl` and `hsl.wgsl` keep separate HSL conversions for that reason
    (#2094).
- A new shader gets a line in the `shaders!` list in `shaders.rs`, and a new prelude goes in that
  file's `PRELUDES` list; a test fails on a `.wgsl` file named by neither.
- Every composed shader is parsed and validated with naga in a unit test
  (`every_shader_should_parse_and_validate_without_a_gpu`), so a shader error fails a CI leg that
  has no GPU adapter. That test cannot see the interface between the stages, nor the bind group
  layout a pipeline pairs it with; those are checked when a GPU test builds the pipeline.

## 2. Naming

| Kind | Convention | Example |
|---|---|---|
| struct | PascalCase | `LayerInstance`, `Globals` |
| function | snake_case | `to_linear`, `sample_layer` |
| constants | UPPER_SNAKE | `PI` |
| variables / fields | snake_case | `opacity` |
| entry points | `vs_main` / `fs_main` | |

Match the corresponding Rust type name (`LayerInstance` <-> Rust `LayerInstance`).

## 3. Struct layout / alignment (most important)

A WGSL `struct` must match the byte layout of its Rust `#[repr(C)]` + `bytemuck::Pod` counterpart
([gpu.md](./gpu.md)). A mismatch is a silent rendering bug.

- **16-byte alignment.** A `vec3<f32>` aligns to 16 bytes and adds 4 bytes of trailing padding —
  pack into `vec4`, or add an explicit padding field.
- `var<uniform>` follows strict (std140-like) alignment; array elements align to 16 bytes.
- Cross-reference field order/size with a Rust-side comment.

```wgsl
// Matches Rust #[repr(C)] LayerInstance (field order and size kept in sync)
struct LayerInstance {
    transform: vec4<f32>,
    opacity:   f32,
    // avoid vec3; keep to 16-byte boundaries
};
```

```wgsl
// Bad: vec3 implicit padding shifts the next field
struct Bad { a: vec3<f32>, b: f32 };
```

## 4. Bindings

Stabilize the `@group` / `@binding` layout.

- **group 0 = frame-global** (viewport, output size, time) in `Globals`.
- **group 1 = per-batch resources** (the layer texture + sampler).
- Instance data is passed via the vertex buffer (`@location`).

```wgsl
@group(0) @binding(0) var<uniform> globals: Globals;
@group(1) @binding(0) var layer_tex: texture_2d<f32>;
@group(1) @binding(1) var layer_sampler: sampler;
```

## 5. Coordinate system

- Fix one convention for the y-axis direction across the project and state it in the prelude comment.
- Convert to NDC (clip space) via `globals`.

## 6. Color

- Compute in **linear** inside the shader. Do not sRGB-encode in the fragment shader (a dedicated
  output pass does the final encode).
- Prefer premultiplied alpha; state the assumption in the prelude.
- Input colors / textures are converted to linear on the CPU side; do not hardcode a color-space
  conversion in the shader.

## 7. Control flow / Naga portability

- Keep branching minimal; favor arithmetic.
- Do not write unbounded loops.
- Mind backend differences (DX12 / Vulkan / Metal via Naga); do not rely on precision-dependent or
  exotic built-ins.

## 8. Comments

- Explain the **why** of non-obvious math (color transforms, blends). Multi-line block comments are
  allowed when one line will not do (see [rust.md](./rust.md)).
- Do not restate the obvious.

## 9. Testing

Cover shader visual output with tolerance-based comparison against reference frames where practical
(skip when no GPU adapter). See [test.md](./test.md).
