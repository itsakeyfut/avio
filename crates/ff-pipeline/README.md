# ff-pipeline

[![Crates.io](https://img.shields.io/crates/v/ff-pipeline.svg)](https://crates.io/crates/ff-pipeline)
[![Docs.rs](https://docs.rs/ff-pipeline/badge.svg)](https://docs.rs/ff-pipeline)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Run decode, filter and encode as one validated transcode, with progress and cancellation.**

`ff-pipeline` connects `ff-decode`, `ff-filter` and `ff-encode` so a transcode is an input, an
optional filter graph and an output with its encoder settings. `build` checks the whole
configuration before any file is opened, and the progress callback can stop the run. It calls
FFmpeg only through the three crates it connects.

What it covers:

- `Pipeline`: one or more inputs (concatenated), a filter graph, and an output.
- `VideoPipeline` and `AudioPipeline`: shorter builders for a single kind of stream.
- `ThumbnailPipeline`: frames or image files at chosen timestamps.
- Metadata, chapters and two-pass encoding.

## A pure building block

`ff-pipeline` is a pure part. It knows nothing of avio, of any engine, or of what the transcode
is for, and it does not need to, just as a screw never asks what appliance it is in. An input
file and encoder settings go in, an output file comes out. Anything specific to a domain, such
as timelines, tracks, clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-pipeline` depends on `ff-decode`, `ff-filter`, `ff-encode`, `ff-format` and `ff-common`.
`ff-stream` and avio build on it, and so does `ff-preview` with its `proxy` feature.

## Install

```toml
[dependencies]
ff-pipeline = "0.18"
ff-filter = "0.18"
ff-format = "0.18"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

```rust,no_run
use ff_filter::{FilterGraph, ScaleAlgorithm};
use ff_format::{AudioCodec, VideoCodec};
use ff_pipeline::{EncoderConfig, Pipeline};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = EncoderConfig::builder()
        .video_codec(VideoCodec::H264)
        .audio_codec(AudioCodec::Aac)
        .crf(23)
        .build();

    // Scale to 720p on the way through.
    let filter = FilterGraph::builder()
        .scale(1280, 720, ScaleAlgorithm::Fast)
        .build()?;

    Pipeline::builder()
        .input("input.mp4")
        .filter(filter)
        .output("output.mp4", config)
        .on_progress(|p| {
            println!("{} frames, {:.1}s", p.frames_processed, p.elapsed.as_secs_f64());
            true // return false to cancel
        })
        .build()?
        .run()?;
    Ok(())
}
```

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `parallel` | no | Parallel frame extraction in `ThumbnailPipeline`, using rayon |

## Learn more

- API reference: <https://docs.rs/ff-pipeline>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-pipeline/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
