# What avio does not do

- **The engine does not model every editing paradigm.** It commits to tracks, a per-clip effect stack,
  keyframes and compositing. Node-based and magnetic-timeline models are out of its scope; an application
  that wants one builds on the `ff-*` crates directly.
- **avio does not wrap every FFmpeg feature.** It covers the range editing and delivery need: decoding,
  encoding, filtering, compositing, preview, streaming, GPU rendering and analysis.
- **The primitives carry no editing opinions.** Keeping them free of the model is held by the dependency
  direction: the model lives only in `avio`, at the top.
