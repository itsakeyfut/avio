# ff-format

[![Crates.io](https://img.shields.io/crates/v/ff-format.svg)](https://crates.io/crates/ff-format)
[![Docs.rs](https://docs.rs/ff-format/badge.svg)](https://docs.rs/ff-format)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**The plain Rust types the `ff-*` crates use to pass frames, formats and timestamps between
each other.**

`ff-format` defines video and audio frames, pixel and sample formats, channel layouts, codecs,
colour and HDR metadata, stream information and timestamps. `ff-decode` hands these types back
and `ff-encode` takes them in, so code that moves frames between crates never touches an FFmpeg
struct. It does not link FFmpeg.

What it covers:

- `VideoFrame` and `AudioFrame`, with their planes, strides and timestamp.
- `PixelFormat`, `SampleFormat` and `ChannelLayout`.
- `VideoCodec` and `AudioCodec`.
- Colour tags (`ColorSpace`, `ColorRange`, `ColorPrimaries`, `ColorTransfer`) and HDR10
  metadata (`Hdr10Metadata`, `MasteringDisplay`).
- `Rational` and `Timestamp` for exact media time.
- Stream and container information, as `ff-probe` reports it.

## A pure building block

`ff-format` is a pure part. Like a semiconductor in an appliance, it works the same whatever is
built from it and never needs to know what that is: avio, another engine, a streaming service
or a game. Its types describe a frame, a format or an instant in time, and say nothing about
what the frame is for. Anything specific to a domain, such as timelines, tracks, clips, edits
or history, stays in the code that uses it.

## Where it sits

`ff-format` depends only on `ff-common`. Every crate above it builds on it, from `ff-probe`,
`ff-decode` and `ff-encode` up to `ff-render` and avio.

## Install

```toml
[dependencies]
ff-format = "0.18"
```

This crate does not need FFmpeg installed.

## Example

```rust
use ff_format::{Rational, Timestamp};

fn main() {
    // A timestamp is a PTS value in a time base. At 1/1000 s,
    // 2500 units are 2.5 seconds.
    let ms = Rational::new(1, 1000);
    let ts = Timestamp::new(2500, ms) + Timestamp::new(1000, ms);
    assert_eq!(ts.as_secs_f64(), 3.5);

    // The same instant in a 90 kHz time base, and as a frame index at 30 fps.
    let rescaled = ts.rescale(Rational::new(1, 90_000));
    println!("{ts} = pts {} at 90 kHz, frame {}", rescaled.pts(), rescaled.as_frame_number(30.0));
}
```

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `serde` | no | `Serialize` and `Deserialize` for the format types |

## Learn more

- API reference: <https://docs.rs/ff-format>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-format/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option.
