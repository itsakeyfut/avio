# Feature specifications

How each feature avio offers behaves, across the crates that implement it: the decisions, the reason
for each, and the tests that hold them. A crate's purpose is in its
[`design.md`](../specs/crates/); a feature page links there rather than repeating it.

- `ja/`: the Japanese pages, **the source**.
- `en/`: the English pages, translated from them, with the same file names.

A pull request that changes how a feature behaves updates its page in the same pull request: the
Japanese page first, and the English page to match. Where the two disagree, the Japanese text is right.

| Page | Japanese | English |
|---|---|---|
| Colour | [ja/color.md](ja/color.md) | [en/color.md](en/color.md) |
| Speed and speed ramps | [ja/speed.md](ja/speed.md) | [en/speed.md](en/speed.md) |
| Render routes | [ja/render-routes.md](ja/render-routes.md) | [en/render-routes.md](en/render-routes.md) |

The other pages (the editing model, time and placement, audio, transitions, effects and presets,
generated sources, the preview, export settings, source interpretation, project files and edits from
analysis) are tracked in #2080.
