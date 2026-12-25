# avio

[![Crates.io](https://img.shields.io/crates/v/avio.svg)](https://crates.io/crates/avio)
[![Docs.rs](https://docs.rs/avio/badge.svg)](https://docs.rs/avio)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**A video editing engine: describe an edit as a timeline, change it with undo and redo, and
render it to a file.**

avio owns the editing model. A `Timeline` holds clips on video and audio tracks; an edit is a
`Command` that produces a new timeline, and an `Editor` keeps the history so every edit can be
undone. Each output frame is derived from the timeline, and the same derivation feeds export
and preview. avio is the editing engine at the top of the `ff-*` crates. Those primitives know
nothing about timelines or edits and can be used without avio, so an application whose editing
model does not fit this one can build its own on them.

What it covers:

- `Timeline`, `Track` and `Clip`: trims, offsets, speed, opacity, transforms and transitions.
- Per-clip effects with keyframed parameters.
- `apply` and `Command` for edits; `Editor` for undo, redo and labelled history steps.
- `render` to a file, with GPU compositing behind the `gpu` feature.
- Real-time preview of a timeline behind the `preview` feature.
- Saving and loading a project file behind the `serde` feature.
- Probing (`open`) and analysis, re-exported from the primitives.

## Where it sits

avio is the top of the stack. It depends on `ff-format`, `ff-common`, `ff-probe`, `ff-decode`,
`ff-encode`, `ff-filter`, `ff-pipeline` and `ff-analysis`, and with its features on
`ff-preview` and `ff-render`. Nothing in the workspace builds on it.

## Install

```toml
[dependencies]
avio = "0.19"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

Build a two-clip timeline with an overlay, make one edit, undo it, and render:

```rust,no_run
use avio::{ClipProperty, Clip, Command, Editor, EncoderConfig, Rational, Timeline};
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let timeline = Timeline::builder()
        .canvas(1920, 1080)
        .frame_rate(Rational::new(30, 1))
        // Track 0 is the bottom layer: two clips, one after the other.
        .video_track(vec![
            Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(3)),
            Clip::new("b.mp4").offset(Duration::from_secs(3)),
        ])
        // Track 1 sits on top, at half opacity.
        .video_track(vec![Clip::new("overlay.mp4").with_opacity(0.5)])
        .build()?;

    let mut editor = Editor::new(timeline);
    let overlay = editor.current().video_tracks()[1].clips[0].id;
    editor.apply(&Command::SetClipProperty {
        clip: overlay,
        property: ClipProperty::Opacity(1.0),
    })?;
    editor.undo(); // back to half opacity

    editor.current().clone().render("output.mp4", EncoderConfig::builder().build())?;
    Ok(())
}
```

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `hwaccel` | yes | Hardware encoders for export |
| `gpl` | no | The GPL-licensed encoders libx264 and libx265 |
| `preview` | no | `TimelinePlayer` for real-time playback of a timeline |
| `serde` | no | Serializing the model, and reading and writing a project file |
| `gpu` | no | Compositing on the GPU through `ff-render`, for export and preview |

## Learn more

- API reference: <https://docs.rs/avio>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/avio/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default. The `gpl`
feature enables GPL-licensed codecs (libx264, libx265); a binary built with it must meet the
GPL's terms.
