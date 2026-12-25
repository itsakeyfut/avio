# Choosing a Rust FFmpeg library

Several good crates wrap FFmpeg in Rust. They sit at different levels, so the right one depends on what
you are building.

| Library | Layer | Editing model | `unsafe` in your code | Runtime dependency | Best for |
|---|---|---|:---:|---|---|
| **avio** + `ff-*` | High-level engine and composable primitives | Yes | None | Linked libav* | Video editing applications and delivery services |
| `ffmpeg-next` | Thin safe wrapper, close to libav* | No | Some | Linked libav* | Full low-level control of the FFmpeg API |
| `ez-ffmpeg` | High-level, mirrors the FFmpeg command line | No | None | Linked libav* | Transcoding and filter jobs close to the command line |
| `video-rs` | High-level frame toolkit | No | None | Linked libav* | Reading and writing frames (computer vision, ML) |
| `ffmpeg-sidecar` | Drives the `ffmpeg` binary as a subprocess | No | None | `ffmpeg` executable | Driving the command line with an iterator API |

`ffmpeg-the-third` is a maintained fork of `ffmpeg-next`. For raw bindings there are `ffmpeg-sys-next`
and `rusty_ffmpeg`. For a media framework outside FFmpeg with its own editing layer, there are the
`gstreamer` bindings.

avio is the one of these that ships an editing model: a timeline of tracks and clips, a per-clip effect
stack with keyframes, and a preview that matches the exported file. If you do not need that model, the
`ff-*` primitives underneath it work on their own for safe decoding, encoding, filtering, streaming and
GPU compositing, with no editing concepts imposed.

## Where avio sits

Between low-level bindings and full frameworks: a safe, batteries-included editing engine with reusable
primitives underneath. The primitives also serve plain media plumbing, safe decode, encode, transcode and
stream in Rust, which is a real use of their own beyond editing.
