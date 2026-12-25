# The rules of the editing model

*This part is not written yet.*

It will teach the rules a user of the model has to keep in mind, the ones rustdoc cannot state: that a
`Timeline` is an immutable value edited through `apply`, that `validate` is advisory, where each rule is
enforced and why, how a grouped edit propagates, what a locked track refuses, and how the render route
is chosen from the timeline's content. Until then, the API reference is on
[docs.rs/avio](https://docs.rs/avio).
