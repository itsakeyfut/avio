# ff-filter

[![Crates.io](https://img.shields.io/crates/v/ff-filter.svg)](https://crates.io/crates/ff-filter)
[![Docs.rs](https://docs.rs/ff-filter/badge.svg)](https://docs.rs/ff-filter)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Build FFmpeg filter graphs with method calls and run video and audio frames through them.**

`ff-filter` turns a chain of builder calls (scale, crop, colour, fades, overlays, text, audio
gain and EQ) into an FFmpeg filter graph, so you never write a filter-graph string. `build`
checks the values first and returns a `FilterError` for one out of range. You push frames in
and pull processed frames out.

What it covers:

- `FilterGraph` and its builder, for video and audio.
- Geometry, colour grading, blurs, denoising, keying, tone mapping, text and transitions.
- Multi-input graphs such as overlays and crossfades, with one input slot per stream.
- Animated parameters with keyframes and easing.
- Composers that stack several layers into one frame, for export and for real-time preview.
- Loudness and quality measurement.
- Hardware filtering through CUDA, VideoToolbox or VA-API.

## A pure building block

`ff-filter` is a pure part. It does not know about avio, about any engine, or about the program
it ends up in, be it an editor, a streaming server, a game or a batch tool. Like a
semiconductor in an appliance, it works the same whatever is built from it. Frames in, frames
out: what a frame means to the caller is not its concern. Anything specific to a domain, such
as timelines, tracks, clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-filter` depends on `ff-sys`, `ff-common` and `ff-format`. `ff-pipeline` and avio build on
it, and so does `ff-preview` with its `timeline` or `proxy` feature.

## Install

```toml
[dependencies]
ff-filter = "0.18"
ff-format = "0.18"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

Frames usually come from a decoder. Here one is made by hand, so the example needs only this
crate and `ff-format`.

```rust,no_run
use ff_filter::{FilterGraph, ScaleAlgorithm};
use ff_format::VideoFrame;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut graph = FilterGraph::builder()
        .scale(640, 360, ScaleAlgorithm::Fast)
        .eq(0.1, 1.2, 1.0) // brightness, contrast, saturation
        .build()?;

    let frame = VideoFrame::from_rgba(1280, 720, vec![128; 1280 * 720 * 4])?;

    // Push into input slot 0, then pull whatever the graph has ready.
    graph.push_video(0, &frame)?;
    while let Some(out) = graph.pull_video()? {
        println!("{}x{} {:?}", out.width(), out.height(), out.format());
    }
    Ok(())
}
```

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `serde` | no | `Serialize` and `Deserialize` for filter descriptions and animation types |

## Learn more

- API reference: <https://docs.rs/ff-filter>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-filter/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
