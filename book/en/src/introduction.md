# Introduction

avio is a Rust library for building video editing engines. It sits on a set of safe FFmpeg crates
(`ff-*`), which you can also use on their own, without avio.

This book walks through avio step by step. The first half covers what avio is, the rules its editing
model follows, and how to build a small application with it. The second half covers the `ff-*` crates:
what each one does, and how to build an editing model of your own directly on top of them. The API
details are in rustdoc ([docs.rs/avio](https://docs.rs/avio) and each `ff-*` crate's docs.rs page), so
the book links there instead of repeating them.

## Where to start

- **If you want to use the editing model as it is,** read Parts I to III. You build an edit from
  `avio`'s `Timeline`, clips, tracks and effects, and get a preview that looks the same as the exported
  file.
- **If you want to design your own editing model,** read Part I, then go on to Parts IV to VI. The
  `ff-*` crates handle decoding, encoding, filtering, compositing, streaming and analysis, but they have
  no notion of timelines or edits, so they fit whatever design you choose.

## Status

avio has not reached 1.0 yet. The API may change, and a minor release can include breaking changes.
Parts of this book that are not written yet say what they will cover.
