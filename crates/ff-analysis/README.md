# ff-analysis

[![Crates.io](https://img.shields.io/crates/v/ff-analysis.svg)](https://crates.io/crates/ff-analysis)
[![Docs.rs](https://docs.rs/ff-analysis/badge.svg)](https://docs.rs/ff-analysis)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Find scene cuts, silence, black frames and keyframes in a file, and measure waveforms,
histograms and video scopes.**

`ff-analysis` reads media and reports what it finds; it never changes the input. Use it to
decide where to cut, what to skip or how a shot is exposed, and leave the decision itself to
your own code.

What it covers:

- `SceneDetector`: timestamps where the picture changes.
- `SilenceDetector`: ranges where the audio stays below a threshold.
- `BlackFrameDetector`: frames that are nearly black.
- `KeyframeEnumerator`: keyframe timestamps.
- `HistogramExtractor`: luminance and RGB histograms per frame.
- `WaveformAnalyzer`: audio peak and RMS levels over time.
- `ScopeAnalyzer`: waveform, vectorscope, RGB parade and histogram for one decoded frame.

## A pure building block

`ff-analysis` is a pure part. It does not know about avio, about any engine, or about what its
findings will be used for, whether that is cutting an edit, tagging a library or checking an
upload. Like a semiconductor, it works the same whatever device it ends up in. Media goes in,
measurements come out. Anything specific to a domain, such as timelines, tracks, clips, edits
or history, stays in the code that uses it.

## Where it sits

`ff-analysis` depends on `ff-decode`, `ff-format` and `ff-sys`. avio builds on it.

## Install

```toml
[dependencies]
ff-analysis = "0.19"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

```rust,no_run
use ff_analysis::WaveformAnalyzer;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // One peak and RMS reading for every 100 ms of audio, both in dBFS.
    let samples = WaveformAnalyzer::new("clip.mp4")
        .interval(Duration::from_millis(100))
        .run()?;

    for s in &samples {
        println!("{:?}: peak {:.1} dBFS, rms {:.1} dBFS", s.timestamp, s.peak_db, s.rms_db);
    }
    Ok(())
}
```

## Learn more

- API reference: <https://docs.rs/ff-analysis>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-analysis/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
