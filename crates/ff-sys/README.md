# ff-sys

[![Crates.io](https://img.shields.io/crates/v/ff-sys.svg)](https://crates.io/crates/ff-sys)
[![Docs.rs](https://docs.rs/ff-sys/badge.svg)](https://docs.rs/ff-sys)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**FFmpeg bindings and a thin layer of owned FFmpeg handles for the `ff-*` crates.**

`ff-sys` is the bottom of the `ff-*` primitives that avio is built on. It holds the bindgen
output for FFmpeg 7.x and 8.x and a small hand-written layer over it, so that every other crate
reaches FFmpeg through one place. Most code should not depend on it directly: the safe crates
above it (`ff-probe`, `ff-decode`, `ff-encode` and the others) are the intended way in.

What it covers:

- Raw FFmpeg bindings, generated at build time.
- Owned handles (`Frame`, `Packet`, `CodecContext`, `FormatContext`, `ScaleContext`,
  `ResampleContext`, `HwDeviceContext`) that free their FFmpeg resource exactly once on drop.
- `AvError` and `av_error_string` for turning FFmpeg return codes into readable errors.
- Queries on the linked FFmpeg build, such as whether it has SRT support.
- Finding FFmpeg at build time: vcpkg through `VCPKG_ROOT` on Windows (with `LIBCLANG_PATH`
  for bindgen), pkg-config on Linux, Homebrew or pkg-config on macOS.

## A pure building block

`ff-sys` is a pure part. It does not know about avio, about any engine, or about what the
program around it is for, and it never needs to, the way a screw in an appliance holds the same
whatever the appliance turns out to be. It takes FFmpeg calls in and gives back owned handles
and readable errors. Anything specific to a domain, such as timelines, tracks, clips, edits or
history, stays in the code that uses it.

## Where it sits

`ff-sys` is the bottom of the stack and depends on no other `ff-*` crate. Every crate that calls
FFmpeg builds on it: `ff-probe`, `ff-decode`, `ff-encode`, `ff-remux`, `ff-filter`,
`ff-analysis`, `ff-preview` and `ff-stream`.

## Install

```toml
[dependencies]
ff-sys = "0.18"
```

FFmpeg's development libraries must be installed before this crate builds; see
[Installing FFmpeg](https://itsakeyfut.github.io/avio/part-1/installing.html).

## Example

A few helpers are safe to call directly:

```rust,no_run
use ff_sys::{av_error_string, avformat, error_codes};

fn main() {
    // Turn an FFmpeg error code into the message FFmpeg itself would print.
    let msg = av_error_string(error_codes::ENOMEM);
    println!("ENOMEM: {msg}");

    // Ask the linked FFmpeg build whether it was compiled with libsrt.
    println!("SRT available: {}", avformat::srt_available());
}
```

## Learn more

- API reference: <https://docs.rs/ff-sys>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-sys/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option. FFmpeg itself is LGPL 2.1 or later by default.
