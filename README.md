# avio

[![Crates.io](https://img.shields.io/crates/v/avio.svg)](https://crates.io/crates/avio)
[![Docs.rs](https://docs.rs/avio/badge.svg)](https://docs.rs/avio)
[![CI](https://github.com/itsakeyfut/avio/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/itsakeyfut/avio/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**A video editing engine for Rust, built on safe FFmpeg crates you can also use on their own.**

Put clips on a timeline, edit with undo and redo, preview, and export. Or skip the engine and combine
the `ff-*` crates into a media tool of your own. Either way, your code never needs `unsafe`.

> avio is pre-1.0. The API may change between minor versions.

**[Read the book](https://itsakeyfut.github.io/avio/)** ([日本語](https://itsakeyfut.github.io/avio/ja/))
for a guided tour, or the API reference on [docs.rs](https://docs.rs/avio).

## Install

```toml
[dependencies]
avio = "0.19"
```

avio links against FFmpeg 7.x or 8.x, so install its development libraries first (`brew install
ffmpeg`, the `libav*-dev` packages, or vcpkg on Windows). [Installing avio](https://itsakeyfut.github.io/avio/part-1/installing.html)
has the exact commands for each platform and the feature flags.

## Your first program

Two clips, one fading into the other, exported to a file:

```rust,no_run
use std::time::Duration;
use avio::{Clip, EncoderConfig, Timeline, XfadeTransition};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let two_seconds = Duration::from_secs(2);
    let fade = Duration::from_millis(500);

    let timeline = Timeline::builder()
        .canvas(1920, 1080)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new("a.mp4").trim(Duration::ZERO, two_seconds),
            Clip::new("b.mp4")
                .trim(Duration::ZERO, two_seconds)
                .offset(two_seconds - fade)
                .with_transition(XfadeTransition::Fade, fade),
        ])
        .build()?;

    timeline.render("output.mp4", EncoderConfig::builder().build())?;
    Ok(())
}
```

## Features

- **An editing model**: tracks, clips, effects, keyframes, transitions, text and shapes, speed ramps,
  with undo and redo on an immutable `Timeline`.
- **A preview that matches the export**: the real-time preview and the export are computed from the
  same model.
- **CPU or GPU**: the export runs on the GPU (wgpu) when it can and on FFmpeg's filters when not, with
  the two kept in agreement by tests.
- **Delivery settings**: codecs, colour tags, hardware encoders, HLS and DASH output.
- **Primitives with no editing model**: decode, encode, remux, filter, analyse, preview and render
  with the `ff-*` crates alone.

## Crates

| Crate | What it does |
|---|---|
| [`avio`](https://crates.io/crates/avio) | The editing engine: `Timeline`, `Clip`, `Editor`, render |
| [`ff-probe`](https://crates.io/crates/ff-probe) | Reads media information |
| [`ff-decode`](https://crates.io/crates/ff-decode) | Decodes video and audio |
| [`ff-encode`](https://crates.io/crates/ff-encode) | Encodes video and audio |
| [`ff-remux`](https://crates.io/crates/ff-remux) | Changes containers without re-encoding |
| [`ff-filter`](https://crates.io/crates/ff-filter) | Filter graphs and compositing |
| [`ff-pipeline`](https://crates.io/crates/ff-pipeline) | Decode, filter and encode as one pipeline |
| [`ff-stream`](https://crates.io/crates/ff-stream) | HLS and DASH output |
| [`ff-preview`](https://crates.io/crates/ff-preview) | Real-time playback and proxies |
| [`ff-render`](https://crates.io/crates/ff-render) | GPU compositing (wgpu) |
| [`ff-analysis`](https://crates.io/crates/ff-analysis) | Scene, silence, loudness and waveform analysis |
| [`ff-format`](https://crates.io/crates/ff-format) | Shared types |
| [`ff-common`](https://crates.io/crates/ff-common) | Shared traits and buffer pooling |
| [`ff-sys`](https://crates.io/crates/ff-sys) | Raw FFmpeg bindings |

All crates share one version and are released together.

## Platforms

Windows, macOS and Linux, with hardware acceleration through NVENC/NVDEC, QSV, AMF, VideoToolbox and
VA-API. Rust 1.93.0 (edition 2024) or later.

## Used by

- [avio-editor-demo](https://github.com/itsakeyfut/avio-editor-demo): a video editor built on avio,
  where most of its API is tried first.
- [ascii-term](https://github.com/itsakeyfut/ascii-term): a terminal media player that renders video
  as coloured ASCII art.

## Contributing

Issues and pull requests are welcome; see [CONTRIBUTING](.github/CONTRIBUTING.md).

## License

Dual-licensed under [MIT](./LICENSE-MIT) or [Apache-2.0](./LICENSE-APACHE), at your option. FFmpeg is
LGPL 2.1 or later by default; the `gpl` feature enables GPL-licensed codecs (libx264, libx265).

The audio fixture used in the tests is by [Music Atelier Amacha](https://amachamusic.chagasi.com/)
(甘茶の音楽工房), used with permission under the site's terms.
