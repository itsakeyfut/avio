# ff-render

[![Crates.io](https://img.shields.io/crates/v/ff-render.svg)](https://crates.io/crates/ff-render)
[![Docs.rs](https://docs.rs/ff-render/badge.svg)](https://docs.rs/ff-render)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Composite video layers and apply effects on the GPU with wgpu, with a CPU path for machines
that have no GPU.**

`ff-render` runs colour grading, blend modes, keying, masks, transforms, scaling and crossfades
as WGSL shaders over frames that are already decoded. A `RenderGraph` chains effect nodes over
one frame; a `Compositor` stacks several layers into one. The built-in nodes also have a CPU
implementation, for tests and for machines without a GPU. Frames can come from any source.

What it covers:

- `RenderGraph`, with built-in nodes such as `ColorGradeNode`, `BlendModeNode`,
  `ChromaKeyNode`, `LumaMaskNode`, `TransformNode` and `CrossfadeNode`.
- 43 blend modes, from `Normal` and `Multiply` to FFmpeg's full `blend` set, on the CPU and
  the GPU.
- `YuvUploadNode`: planar YUV in, without converting to RGBA on the CPU first.
- `Compositor`: layers with a transform, a blend mode and an opacity each.
- `GpuFrameSink`: a render graph between an `ff-preview` player and its sink.

## A pure building block

`ff-render` is a pure part. It does not know about avio, about any engine, or about whether its
layers come from an editor, a game or a broadcast overlay. Like a semiconductor in an
appliance, it works the same whatever is built from it and never needs to know what that is.
Pixels and layer settings go in, one composited frame comes out. Anything specific to a domain,
such as timelines, tracks, clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-render` depends on `ff-preview` (for the `FrameSink` trait) and `ff-format`, and uses wgpu
for the GPU. avio builds on it with its `gpu` feature.

## Install

```toml
[dependencies]
ff-render = { version = "0.19", features = ["wgpu"] }
```

Without the `wgpu` feature only the CPU path is built. FFmpeg's development libraries must be
installed, because `ff-preview` links them; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

The CPU path needs no GPU and no feature, so it runs anywhere:

```rust
use ff_render::{BlendMode, BlendModeNode, ColorGradeNode, RenderGraph};

fn main() {
    let (width, height) = (4, 4);
    let overlay = vec![255u8; width * height * 4];

    // Brighten, then multiply-blend an overlay at 80% opacity.
    let graph = RenderGraph::new_cpu()
        .push_cpu(ColorGradeNode::new(0.2, 1.0, 1.0, 0.0, 0.0))
        .push_cpu(BlendModeNode::new(BlendMode::Multiply, 0.8, overlay, width as u32, height as u32));

    let frame = vec![128u8; width * height * 4];
    let output = graph.process_cpu(&frame, width as u32, height as u32);
    assert_eq!(output.len(), frame.len());
}
```

With the `wgpu` feature, `RenderGraph::new(context)` and `push` build the same graph on the
GPU, and `process_gpu` runs it.

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `wgpu` | no | The GPU path: `RenderContext`, `RenderGraph::process_gpu` and `Compositor` |
| `display` | no | Handing the composited texture to an `ff-preview` sink without reading it back to the CPU |

## Learn more

- API reference: <https://docs.rs/ff-render>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-render/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
