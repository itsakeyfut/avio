# Two layers: an engine and its primitives

avio is two things in one workspace.

**`avio` is the engine.** It owns one editing model: a `Timeline` of video and audio tracks holding
clips, a per-clip effect stack, keyframed properties, transitions and compositing, with undo and redo.
Every rendered frame is derived from that model. If you want a ready-made editing model, you build on
`avio`.

**The `ff-*` crates are the primitives.** `ff-sys`, `ff-common`, `ff-format`, `ff-probe`, `ff-decode`,
`ff-analysis`, `ff-encode`, `ff-remux`, `ff-filter`, `ff-pipeline`, `ff-stream`, `ff-preview` and
`ff-render` are safe building blocks: probing, decoding, encoding, stream-copy remuxing, filter graphs,
media analysis, a compositor, streaming output and GPU rendering. They know nothing about timelines,
tracks, clips, edits or history. If you want to design your own editing model, or you only need safe
media plumbing in Rust, you build on them and avio imposes nothing on you.

## What each layer answers

The engine answers **what** to edit; the primitives answer **how** to execute one frame. The test for
which side a type belongs on is whether it needs time, tracks, clips, edits or history to do its job.
If it does, it belongs in `avio`; if not, in an `ff-*` crate.

The rule is held by the dependency direction, not by discipline alone: the editing model sits at the top
of the graph, in `avio`, and no primitive depends on it.

```text
ff-sys → ff-common → ff-format → ff-probe / ff-decode / ff-encode / ff-remux → ff-filter
       → ff-pipeline → ff-stream / ff-preview / ff-render → avio
ff-decode → ff-analysis
```

## Safe by construction

Every `unsafe` FFmpeg call is encapsulated inside the crates, so application code never needs `unsafe`.
Errors carry readable context rather than raw FFmpeg return codes.

## One model, derived

The edit state is an immutable value, and the scene rendered at any time is a pure function of it. That
is what makes undo a history of versions, and what lets the preview and the export be built from the same
derivation. avio has three executors for that derivation: the CPU export, the GPU export and the
real-time preview. They are separate, so where they must agree, a test proves it.
