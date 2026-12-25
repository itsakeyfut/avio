# ff-encode

[![Crates.io](https://img.shields.io/crates/v/ff-encode.svg)](https://crates.io/crates/ff-encode)
[![Docs.rs](https://docs.rs/ff-encode/badge.svg)](https://docs.rs/ff-encode)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Encode video and audio frames into a file, with settings checked before encoding starts.**

`ff-encode` takes `VideoFrame` and `AudioFrame` values and writes them to a container through a
builder: codec, size, frame rate, bitrate mode, per-codec options and HDR metadata. `build`
validates the settings before any FFmpeg context exists, so a bad combination fails as an
`EncodeError` instead of partway through a file.

What it covers:

- `VideoEncoder`, `AudioEncoder` and `ImageEncoder`.
- H.264, H.265, VP9, AV1, ProRes and DNxHD/HR video; AAC, Opus, MP3, FLAC, Vorbis and PCM audio.
- Constant bitrate, CRF and constrained VBR, plus typed options for each codec.
- HDR10 and HLG colour tagging and metadata.
- Hardware encoders (NVENC, QSV, AMF, VideoToolbox, VA-API) with a software fallback.
- Progress callbacks, writing to any seekable writer, and an async API behind `tokio`.

## A pure building block

`ff-encode` is a pure part. Whether its output becomes an exported edit, a screen recording or
a game replay, it neither knows nor needs to, much as a screw works the same in any appliance
it ends up in. Frames and settings go in, a file comes out. It has no idea avio or any other
engine exists. Anything specific to a domain, such as timelines, tracks, clips, edits or
history, stays in the code that uses it.

## Where it sits

`ff-encode` depends on `ff-sys` and `ff-format`. `ff-pipeline`, `ff-stream` and avio build on
it.

## Install

```toml
[dependencies]
ff-encode = "0.19"
ff-format = "0.19"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

Frames usually come from a decoder. Here they are made by hand, so the example needs nothing
but this crate and `ff-format`: two seconds of mid-grey at 30 fps.

```rust,no_run
use ff_encode::{BitrateMode, VideoCodec, VideoEncoder};
use ff_format::VideoFrame;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (width, height) = (640, 360);
    let mut encoder = VideoEncoder::create("output.mp4")
        .video(width, height, 30.0)
        .video_codec(VideoCodec::H264)
        .bitrate_mode(BitrateMode::Crf(23)) // 0 to 51, lower is better
        .build()?;

    let grey = VideoFrame::from_rgba(width, height, vec![128; (width * height * 4) as usize])?;
    for _ in 0..60 {
        encoder.push_video(&grey)?;
    }

    // `finish` flushes the encoder and writes the trailer; dropping the
    // encoder does not.
    encoder.finish()?;
    Ok(())
}
```

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `hwaccel` | yes | Hardware encoder detection |
| `gpl` | no | The GPL-licensed encoders libx264 and libx265 |
| `tokio` | no | `AsyncVideoEncoder` and `AsyncAudioEncoder` |
| `preview-image` | no | Sprite sheets and animated GIF previews |

Without `gpl`, only LGPL-compatible encoders are used. A request for H.264 or H.265 then goes to
a hardware encoder, or, where none is available, to VP9 or AV1 respectively.

## Learn more

- API reference: <https://docs.rs/ff-encode>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-encode/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default. The `gpl`
feature enables GPL-licensed codecs (libx264, libx265); a binary built with it must meet the
GPL's terms.
