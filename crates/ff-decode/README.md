# ff-decode

[![Crates.io](https://img.shields.io/crates/v/ff-decode.svg)](https://crates.io/crates/ff-decode)
[![Docs.rs](https://docs.rs/ff-decode/badge.svg)](https://docs.rs/ff-decode)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Decode video, audio and images into frames you can work with, with seeking and optional
hardware decoding.**

`ff-decode` opens a file, an image sequence or a network stream and hands back `VideoFrame` and
`AudioFrame` values whose position is already a `Timestamp`. It can convert pixel and sample
formats and scale on the way out, so frames arrive in the shape your code wants.

What it covers:

- `VideoDecoder` and `AudioDecoder`, both also usable as iterators.
- Output pixel format, size, sample format, sample rate and channel count.
- Keyframe and exact seeking.
- Image sequences (`frame%04d.png`, OpenEXR) through the same `VideoDecoder`.
- Hardware decoding (NVDEC, QSV, AMF, VideoToolbox, VA-API) with a software fallback.
- Network input, and an async API behind the `tokio` feature.

## A pure building block

`ff-decode` is a pure part. It knows nothing of avio, of any engine, or of the domain it ends
up in, whether that is editing, streaming, analysis, a game or a small tool. Like a
semiconductor on a circuit board, it behaves the same in all of them and never needs to know
which one it is in. A file or stream goes in, decoded frames come out. Anything specific to a
domain, such as timelines, tracks, clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-decode` depends on `ff-sys`, `ff-common` and `ff-format`. `ff-analysis`, `ff-pipeline`,
`ff-preview`, `ff-stream` and avio build on it.

## Install

```toml
[dependencies]
ff-decode = "0.18"
ff-format = "0.18"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

```rust,no_run
use ff_decode::VideoDecoder;
use ff_format::PixelFormat;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `open` returns a builder; `build` opens the file.
    let mut decoder = VideoDecoder::open("video.mp4")
        .output_format(PixelFormat::Rgba)
        .build()?;
    println!("{}x{}, {:?}", decoder.width(), decoder.height(), decoder.duration());

    // `decode_one` returns `Ok(None)` at the end of the stream.
    let mut count = 0;
    while let Some(frame) = decoder.decode_one()? {
        let at = frame.timestamp().as_duration();
        println!("frame {count} at {at:?}: {} bytes of RGBA", frame.data().len());
        count += 1;
    }
    Ok(())
}
```

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `hwaccel` | yes | Nothing yet: hardware decoding is always built and chosen at run time with `HardwareAccel` |
| `tokio` | no | `AsyncVideoDecoder` and `AsyncAudioDecoder`, with a `futures::Stream` interface |
| `srt` | no | SRT network input |

## Learn more

- API reference: <https://docs.rs/ff-decode>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-decode/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
