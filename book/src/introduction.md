# Introduction

avio is a video editing engine for Rust, built on a family of safe FFmpeg primitive crates that you can
also use on their own.

This book is the guided path through it. It teaches in order: what avio is, the rules its editing model
keeps, and how to build a small application with it; then what the `ff-*` primitives are, a tour of each
crate, and how to build on the primitives directly, with an editing model of your own. The API reference
is rustdoc, on [docs.rs/avio](https://docs.rs/avio) and the docs.rs page of each `ff-*` crate, and the
book sends you there rather than repeating it.

## Two ways through the book

- **You want a ready editing model.** Read Parts I to III. You will build on `avio`'s `Timeline`,
  clips, tracks and effects, and get a preview that matches the exported file.
- **You want to build your own.** Read Part I, then Parts IV to VI. The `ff-*` crates decode, encode,
  filter, composite, stream and analyse media, and know nothing about timelines or edits, so they impose
  no model on you.

## Status

avio is pre-1.0. The API is still evolving and may change between minor versions. Parts of this book
that are not written yet say what they will cover.
