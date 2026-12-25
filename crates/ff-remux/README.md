# ff-remux

[![Crates.io](https://img.shields.io/crates/v/ff-remux.svg)](https://crates.io/crates/ff-remux)
[![Docs.rs](https://docs.rs/ff-remux/badge.svg)](https://docs.rs/ff-remux)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Trim a file, or replace, extract or add its audio, by copying streams without re-encoding.**

`ff-remux` works at the container level: packets are copied from input to output as they are,
so an operation finishes quickly and loses no quality. Reach for it when the content does not
need to change, only which part of it or which streams end up in the file.

What it covers:

- `StreamCopyTrim`: copy a time range into a new file.
- `AudioReplacement`: swap a video's audio track for another file's.
- `AudioExtractor`: write the audio track to its own file.
- `AudioAdder`: add an audio track to a video that has none.

A stream-copy trim can only cut where the source has keyframes, so its start may land slightly
before the time you asked for. When a cut must be frame-exact, re-encode with `ff-pipeline`.

## A pure building block

`ff-remux` is a pure part. It does not know about avio, about any engine, or about why a file
needs trimming, and it does not need to: a screw holds the same whatever the appliance is. A
file and a time range or an audio track go in, a new file comes out. Anything specific to a
domain, such as timelines, tracks, clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-remux` depends on `ff-sys` and `ff-format`. No other crate in the workspace builds on it.

## Install

```toml
[dependencies]
ff-remux = "0.19"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

Trimming copies the range from 10 s to 25 s into a new file:

```rust,no_run
use ff_remux::StreamCopyTrim;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (start, end) = (Duration::from_secs(10), Duration::from_secs(25));
    StreamCopyTrim::new("input.mp4", start, end, "clip.mp4").run()?;
    Ok(())
}
```

Replacing, extracting and adding audio follow the same pattern:

```rust,no_run
use ff_remux::{AudioAdder, AudioExtractor, AudioReplacement};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    AudioReplacement::new("video.mp4", "music.aac", "with_music.mp4").run()?;
    AudioExtractor::new("video.mp4", "audio.aac").run()?;
    AudioAdder::new("silent.mp4", "voice.aac", "with_voice.mp4").run()?;
    Ok(())
}
```

## Learn more

- API reference: <https://docs.rs/ff-remux>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-remux/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
