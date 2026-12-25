# Why an engine

avio began as a safe FFmpeg wrapper. Its gaps were found by building
[avio-editor-demo](https://github.com/itsakeyfut/avio-editor-demo), an editor with an egui interface,
on top of it, and telling whether a bug belonged to the demo, to egui or to avio was hard. That is what
led to verifying editing features against avio alone.

The reusable, hard and valuable part of a video editor turned out to be the **engine**: the editing
model, the render graph, the agreement between preview and export, frame accuracy and undo. The user
interface is not that part. avio commits to being the engine.

Editing applications differ, though, in how they model an edit: an object timeline, tracks, a magnetic
timeline. Forcing one model on everyone would be a trap. So avio splits the concern. The engine has one
modern model, and the primitives let anyone build their own.

## Two audiences

- "I want a ready editing model": use `avio`.
- "I want to build my own model", or "I need safe decode, encode, transcode or streaming": use the
  `ff-*` crates.

The separation lets the engine be opinionated without locking anyone out: the primitives are the way
around it. The aim is a stable 1.0, a production-grade engine validated by real applications built on
it.
