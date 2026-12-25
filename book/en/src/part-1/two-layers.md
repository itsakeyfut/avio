# Engine and primitives

The avio workspace has two parts with different jobs.

**`avio` is the engine.** It comes with one editing model: a `Timeline` where clips sit on video and
audio tracks, effects on each clip, keyframed animation, transitions and compositing, and undo and redo.
Every frame you see is computed from that model. If you want an editing model that is ready to use,
build on `avio`.

**The `ff-*` crates are the primitives.** There are thirteen of them: `ff-sys`, `ff-common`,
`ff-format`, `ff-probe`, `ff-decode`, `ff-analysis`, `ff-encode`, `ff-remux`, `ff-filter`,
`ff-pipeline`, `ff-stream`, `ff-preview` and `ff-render`. Between them they read media information,
decode, encode, change containers without re-encoding, run filter graphs, analyse media, composite,
stream and render on the GPU. They have no notion of timelines, tracks, clips, edits or edit history.
If you want your own editing model, or you just want to process media safely in Rust, build on these
instead. None of avio's design comes with them.

## How the work is divided

The engine decides *what* to edit; the primitives decide *how* to process one frame. To decide where a
type belongs, ask whether it needs time, tracks, clips, edits or edit history. If it does, it goes in
`avio`; if not, in an `ff-*` crate.

This line does not rely on care alone; the dependency graph enforces it. The editing model lives only in
`avio`, at the top of the graph, and no primitive depends on `avio`.

```text
ff-sys → ff-common → ff-format → ff-probe / ff-decode / ff-encode / ff-remux → ff-filter
       → ff-pipeline → ff-stream / ff-preview / ff-render → avio
ff-decode → ff-analysis
```

## No unsafe in your code

The `unsafe` needed to call FFmpeg is kept inside the crates, so your application never has to write
`unsafe`. Errors also tell you what went wrong, instead of passing FFmpeg's return codes straight back.

## Frames computed from the model

The state of an edit is a value that is never modified in place, and the frame at any moment is
computed from that value alone. Undo is then just going back to an earlier state, and the preview and
the export can be built from the same computation. Three code paths actually run it: export on the CPU,
export on the GPU, and the real-time preview. They are implemented separately, so wherever their
results have to match, tests check that they do.
