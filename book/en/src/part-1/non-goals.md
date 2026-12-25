# What avio does not cover

- **It does not try to support every style of editing.** The engine handles an editing model of
  tracks, effects on each clip, keyframes and compositing. Node-based editing and magnetic timelines are
  out of scope; to build an application like that, use the `ff-*` crates directly.
- **It does not wrap all of FFmpeg.** It covers what editing and delivery need: decoding, encoding,
  filtering, compositing, preview, streaming, GPU rendering and analysis.
- **It keeps editing concepts out of the primitives.** The editing model lives only in `avio`, at the
  top, and the dependency graph keeps it that way.
