# ff-preview

[![Crates.io](https://img.shields.io/crates/v/ff-preview.svg)](https://crates.io/crates/ff-preview)
[![Docs.rs](https://docs.rs/ff-preview/badge.svg)](https://docs.rs/ff-preview)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Play a video in real time with audio in sync, seek to an exact frame, and hand each frame to
your own renderer.**

`ff-preview` runs the playback loop: it decodes ahead, keeps video in step with the audio
clock, and delivers frames as RGBA to a `FrameSink` you provide. Playback is controlled from
any thread through a `PlayerHandle`. Drawing to a window and opening an audio device stay with
your application.

What it covers:

- `PreviewPlayer`, split into a `PlayerRunner` that owns the loop and a `PlayerHandle` for
  play, pause, seek and stop.
- `DecodeBuffer`: frame-accurate seeking without the playback loop.
- `FrameSink` and the ready-made `RgbaSink`.
- `ProxyGenerator`: lower-resolution copies of heavy media, behind the `proxy` feature.
- `ScenePlayer`: plays a `Scene`, a flat list of what each layer shows at each moment, behind
  the `timeline` feature.

## A pure building block

`ff-preview` is a pure part. It knows nothing of avio, of any engine, or of the application it
plays inside, and it does not need to, the same way a screw holds just as well in any
appliance. A file goes in, timed frames come out to your sink. Anything specific to a domain,
such as timelines, tracks, clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-preview` depends on `ff-decode`, `ff-probe`, `ff-format` and `ff-sys`, and optionally on
`ff-filter`, `ff-encode` and `ff-pipeline`. `ff-render` and avio (with its `preview` feature)
build on it.

## Install

```toml
[dependencies]
ff-preview = "0.18"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

```rust,no_run
use ff_preview::{PreviewPlayer, RgbaSink};
use std::thread;

fn main() -> Result<(), ff_preview::PreviewError> {
    let (mut runner, handle) = PreviewPlayer::open("video.mp4")?.split();

    // The sink keeps the latest frame where the render thread can read it.
    let sink = RgbaSink::new();
    let latest = sink.frame_handle();
    runner.set_sink(Box::new(sink));

    thread::spawn(move || runner.run());
    handle.play();

    // In your render loop:
    if let Some(frame) = latest.lock().unwrap().as_ref() {
        println!("{}x{} at {:?}", frame.width, frame.height, frame.pts);
    }
    Ok(())
}
```

## Feature flags

| Feature | Default | Enables |
|---|:---:|---|
| `tokio` | no | `AsyncPreviewPlayer` |
| `proxy` | no | `ProxyGenerator` and proxy substitution |
| `timeline` | no | `Scene`, `ScenePlayer` and `SceneRunner` |
| `display` | no | A texture path on `FrameSink`, so frames already on the GPU skip the copy back to RGBA |

## Learn more

- API reference: <https://docs.rs/ff-preview>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-preview/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
