# Why build an engine

avio started out as a wrapper for using FFmpeg safely. Missing features were found by building
[avio-editor-demo](https://github.com/itsakeyfut/avio-editor-demo), an editor with an egui interface,
on top of it. When something broke, though, it was hard to tell whether the cause was in the demo, in
egui or in avio. So editing features came to be tested against avio alone.

It became clear that the part of a video editor that can be reused, that is hard to build and that is
worth the most is the **engine**: the editing model, how rendering is put together, keeping the preview
and the export in agreement, frame accuracy, and undo. The user interface is not part of that. So avio
concentrates on the engine.

Applications represent edits differently, though. Some let you place objects freely on a timeline,
some use tracks, and some use a magnetic timeline where clips snap together. Forcing one of these on
everyone does not work. So avio divides the work: the engine has a single, modern editing model, and
any other approach can be built from the primitives.

## Who it is for

- If you want an editing model that is ready to use, use `avio`.
- If you want to build your own editing model, or you need to decode, encode, convert or stream safely,
  use the `ff-*` crates.

With this split, the engine can take a clear position without shutting anyone out: if it does not suit
you, you use the primitives directly. The goal is a stable 1.0, an engine proven in real applications
and ready for production use.
