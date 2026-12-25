# Choosing a Rust FFmpeg library

Several crates let you use FFmpeg from Rust, and each works at a different level. Pick one based on
what you want to build.

| Library | Level | Editing model | `unsafe` in your code | Needs at run time | Typical use |
|---|---|---|:---:|---|---|
| **avio** + `ff-*` | A high-level engine, with primitives you can combine | Yes | No | libav*, linked | Video editing applications, streaming services |
| `ffmpeg-next` | A thin wrapper that maps closely to libav* | No | Some | libav*, linked | Fine control over the FFmpeg API |
| `ez-ffmpeg` | A high-level API close to the FFmpeg command line | No | No | libav*, linked | Conversion and filtering, the way you would on the command line |
| `video-rs` | High-level tools for reading and writing frames | No | No | libav*, linked | Frame processing for computer vision and machine learning |
| `ffmpeg-sidecar` | Runs the `ffmpeg` command as a child process | No | No | The `ffmpeg` executable | Driving the command line through an iterator |

`ffmpeg-the-third` is a fork of `ffmpeg-next` that is still maintained. If you need raw FFmpeg bindings,
there are `ffmpeg-sys-next` and `rusty_ffmpeg`. Outside FFmpeg, the `gstreamer` bindings give you a
media framework that includes editing features.

Of these, only avio provides an editing model: a timeline of tracks and clips, effects and keyframes on
each clip, and a preview that matches the exported file. If you do not need the editing model, the
`ff-*` crates underneath work on their own. They let you decode, encode, filter, stream and composite on
the GPU safely, without bringing any editing concepts along.

## Where avio fits

avio sits between low-level bindings and large frameworks. It is a safe editing engine that covers what
you need for editing and delivery, built on primitives you can reuse. Those primitives also work for
media processing that has nothing to do with editing, such as decoding, encoding, converting and
streaming safely in Rust.
