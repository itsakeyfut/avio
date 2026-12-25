# ff-probe

[![Crates.io](https://img.shields.io/crates/v/ff-probe.svg)](https://crates.io/crates/ff-probe)
[![Docs.rs](https://docs.rs/ff-probe/badge.svg)](https://docs.rs/ff-probe)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Read what a media file contains (duration, streams, codecs, resolution) without decoding it.**

`ff-probe` opens a file, reads its container and stream headers, and returns a `MediaInfo` with
typed accessors. Reach for it when you need to know what a file is before deciding what to do
with it: whether it has audio, how long it runs, which codec a stream uses. It only reads; it
never writes or changes a file.

## A pure building block

`ff-probe` is a pure part. It does not know about avio, about any engine, or about whether it
is feeding an editor, an upload checker or a media library, and it does not need to, any more
than a screw needs to know what appliance it holds together. A path goes in and a description
of the file comes out. Anything specific to a domain, such as timelines, tracks, clips, edits
or history, stays in the code that uses it.

## Where it sits

`ff-probe` depends on `ff-sys` and `ff-format`; the `MediaInfo` it returns is an `ff-format`
type. `ff-preview` and avio build on it.

## Install

```toml
[dependencies]
ff-probe = "0.19"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

```rust,no_run
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let info = ff_probe::open("video.mp4")?;
    println!("{}, {:?}", info.format(), info.duration());

    if let Some(video) = info.primary_video() {
        println!(
            "video: {}x{} at {:.2} fps, {:?}",
            video.width(),
            video.height(),
            video.fps(),
            video.codec()
        );
    }
    if let Some(audio) = info.primary_audio() {
        println!(
            "audio: {} Hz, {} channels, {:?}",
            audio.sample_rate(),
            audio.channels(),
            audio.codec()
        );
    }
    Ok(())
}
```

## Learn more

- API reference: <https://docs.rs/ff-probe>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-probe/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
