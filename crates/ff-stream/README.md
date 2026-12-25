# ff-stream

[![Crates.io](https://img.shields.io/crates/v/ff-stream.svg)](https://crates.io/crates/ff-stream)
[![Docs.rs](https://docs.rs/ff-stream/badge.svg)](https://docs.rs/ff-stream)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Package a video as HLS or DASH, at one bitrate or a ladder of them, or push it live.**

`ff-stream` writes the playlists, manifests and segments that adaptive players expect. Give it
an input file and the renditions you want, and it encodes and segments them in one pass. For
live output it takes frames you push and sends them to HLS, DASH, RTMP or SRT. Uploading the
result to a server or CDN is left to you.

What it covers:

- `HlsOutput` and `DashOutput`: one rendition from a file.
- `AbrLadder`: several renditions from one file, with a master playlist.
- `LiveHlsOutput`, `LiveDashOutput` and `LiveAbrLadder`: segmented output from pushed frames.
- `RtmpOutput`, and `SrtOutput` behind the `srt` feature.
- `FanoutOutput`: the same frames to several outputs at once.

## A pure building block

`ff-stream` is a pure part. It does not know whether the video it packages came from avio,
another engine, a camera or a game, and it does not need to. Like a semiconductor in an
appliance, it does the same work whatever is built around it. A file or a stream of frames goes
in, playlists and segments come out. Anything specific to a domain, such as timelines, tracks,
clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-stream` depends on `ff-decode`, `ff-encode`, `ff-pipeline`, `ff-format`, `ff-common` and
`ff-sys`. No other crate in the workspace builds on it.

## Install

```toml
[dependencies]
ff-stream = "0.18"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

Three HLS renditions from one source:

```rust,no_run
use ff_stream::{AbrLadder, Rendition};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    AbrLadder::new("source.mp4")
        .add_rendition(Rendition::new(1920, 1080, 6_000_000))
        .add_rendition(Rendition::new(1280, 720, 3_000_000))
        .add_rendition(Rendition::new(854, 480, 1_500_000))
        .hls("hls_output/")?;
    // hls_output/master.m3u8, plus one sub-directory per rendition.
    Ok(())
}
```

Call `.dash("dash_output/")` instead for a DASH manifest.

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `srt` | no | `SrtOutput`; needs an FFmpeg build with libsrt |

## Learn more

- API reference: <https://docs.rs/ff-stream>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-stream/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
