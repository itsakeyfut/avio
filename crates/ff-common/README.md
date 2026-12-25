# ff-common

[![Crates.io](https://img.shields.io/crates/v/ff-common.svg)](https://crates.io/crates/ff-common)
[![Docs.rs](https://docs.rs/ff-common/badge.svg)](https://docs.rs/ff-common)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Buffer pools that let frame memory be reused instead of allocated again for every frame.**

Decoding and filtering allocate large buffers on every frame. `ff-common` provides the
`FramePool` trait, a ready-made pool (`VecPool`) and `PooledBuffer`, which returns its memory
to the pool when it is dropped. It does not link FFmpeg and contains no `unsafe`.

## A pure building block

`ff-common` is a pure part, like a screw: it does the same job in whatever it ends up holding
together, and never needs to know what that is. It knows nothing of avio, of any engine, or of
whether its buffers carry video for an editor, a game or a command-line tool. You give it bytes
to keep and it hands them back when asked. Anything specific to a domain, such as timelines,
tracks, clips, edits or history, stays in the code that uses it.

## Where it sits

`ff-common` sits just above `ff-sys` in the dependency order but does not depend on it, or on
any other `ff-*` crate. `ff-format`, `ff-decode`, `ff-filter`, `ff-pipeline`, `ff-stream`
and avio build on it.

## Install

```toml
[dependencies]
ff-common = "0.19"
```

This crate does not need FFmpeg installed.

## Example

```rust
use ff_common::{FramePool, VecPool};

fn main() {
    // A pool that keeps up to 4 buffers for reuse. `new` returns an Arc,
    // so the pool can be shared between threads.
    let pool = VecPool::new(4);

    // Hand the pool a buffer, then take it back out.
    pool.release(vec![0u8; 2048]);
    assert_eq!(pool.available(), 1);

    {
        // `acquire` returns the smallest buffer that fits, resized to the
        // requested length.
        let buf = pool.acquire(1024).unwrap();
        assert_eq!(buf.len(), 1024);
        assert_eq!(pool.available(), 0);
    }

    // Dropping `buf` returned it to the pool.
    assert_eq!(pool.available(), 1);
}
```

## Learn more

- API reference: <https://docs.rs/ff-common>
- What this crate is for: [design.md](https://github.com/itsakeyfut/avio/blob/main/docs/specs/crates/ff-common/design.md)
- The book: <https://itsakeyfut.github.io/avio/> (Japanese: <https://itsakeyfut.github.io/avio/ja/>)

## License

MIT OR Apache-2.0, at your option.
