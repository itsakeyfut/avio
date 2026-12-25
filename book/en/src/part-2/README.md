# The rules of the editing model

*This part is still being written.*

It will cover the rules you need to know to use the editing model, the ones rustdoc alone does not get
across. For example: a `Timeline` is a value that is never modified in place, and you edit it through
`apply`. `validate` only reports problems; an empty report does not guarantee that the export will
succeed. At which stage each rule is checked, and why. How an edit spreads across grouped clips. What a
locked track refuses. How the render path is chosen from what is on the timeline. Until then, see the
API reference at [docs.rs/avio](https://docs.rs/avio).
