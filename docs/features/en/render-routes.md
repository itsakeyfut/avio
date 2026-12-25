# Render routes

This page sets out the three routes that turn a timeline into frames, and how the route is chosen.

## The three routes

- **The CPU export** composites with FFmpeg filter graphs (ff-filter). It handles every feature and is
  the reference route.
- **The GPU export** composites with wgpu (ff-render). It is used only for timelines it supports.
- **The preview** plays in real time (ff-preview), with a CPU compositor and a GPU compositor.

All three compute frames from the same editing model, but each is a separate implementation.

- Reason: each is good at something different. That is why, wherever their results have to match,
  tests check that they do.

## How the route is chosen

**`Timeline::render` uses the GPU only when the timeline can be drawn there, and otherwise exports on
the CPU.** The decision is made from the timeline's content alone, before the export starts, and never
changes partway through. `Timeline::render_forcing_cpu` always exports on the CPU.

- Reason: switching partway would draw some frames on one route and the rest on the other.

The GPU export is not used, for example, when the timeline has any of the following. One track is
enough to put the whole export on the CPU.

- a clip whose speed is not 1, or a clip with a speed ramp;
- a rotated clip;
- an effect that keeps state across frames (motion blur, for one) on stacked tracks;
- a still image clip;
- a generated source: text, solid colour or a shape;
- a source that needs its primaries or transfer converted;
- a transition on a track other than the base, or between clips that are positioned or scaled;
- an effect or blend mode with no GPU counterpart.

## Agreement between the routes

Where the results have to match, tests draw the same timeline on two routes and compare them:

- blend modes: `blend_route_parity`;
- transitions: `gpu_export_tests::gpu_export_should_match_the_cpu_export_for_every_rendered_transition`;
- placement and transforms: `gpu_parity_tests`;
- the preview against the export: `preview_export_parity`.

A GPU test also checks that the GPU route actually ran for its input.

- Reason: a timeline the GPU cannot draw falls back to the CPU, so without that check the test would
  compare the CPU with itself.

## A layer's size and placement

**A scale is a factor of the layer's own frame.** 1.0 is its own size and 0.5 is half of it on each
axis, whatever the canvas is. A constant scale and an animated one follow the same rule.

- Reason: relative to the canvas, a frame of another aspect was stretched, and the rule changed at
  exactly 1.0.
- Test: `scaled_layer_placement`

The scale is applied after the framing and the effects. The GPU route scales last, on the layer's
transform, so the two match. On the GPU a layer is at least one pixel in size, as the CPU's
`max(1, round(iw * s))` is, so a zoom from zero does not fail the export.

**Before a blend, a composite operator or a transition, the layer is placed on a transparent frame the
size of the canvas,** because those stages need inputs of one size.

- A photographic blend is computed over the whole canvas; the placed layer's alpha is then put back
  and the result laid over the layers below, so outside the layer they are unchanged.
- A transition places both sides, the incoming one on a canvas that starts at its clip's start. The
  fade is premultiplied and done in 4:4:4 YUV. A dip to black or white shows only where the two clips
  cover.
- Placement happens in RGBA: a format with subsampled chroma moves the position onto the chroma grid.
- The construction and its measurements are in #2052.

On the CPU route the canvas is opaque, so an `Under` layer is hidden there and shown on the GPU route
(#2060).
