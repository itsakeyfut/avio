//! Multi-track video composition onto a solid-colour canvas.

use std::path::PathBuf;
use std::time::Duration;

use ff_format::{Color, TextSpec};

use crate::animation::AnimatedValue;
use crate::blend::BlendMode;
use crate::composite::CompositeOp;
use crate::error::FilterError;
use crate::graph::graph::FilterGraph;
use crate::graph::types::Rgb;

/// The source of a composited [`VideoLayer`]'s frames.
///
/// `File`/`Still`/`Lavfi` are opened via the `movie` filter (a media file, or a
/// `lavfi` filtergraph string via the lavfi demuxer). `Text`/`Solid` are
/// **generated** inline via the `color` filter source (and `drawtext` for text), so
/// they render without any file or the lavfi demuxer.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum LayerSource {
    /// A media file opened via `movie=filename=<path>`.
    File(PathBuf),
    /// A single-image file, held for as long as the composition runs.
    ///
    /// The same `movie` source as [`File`](Self::File) with its loop count set to
    /// infinite and its output conformed to the composition's frame rate. An image
    /// yields one frame and then signals EOF, and a layer that has ended stops
    /// contributing, so a still placed as a `File` appears in the first output frame
    /// and nowhere else (#1802). Which variant a caller uses is its decision: this one
    /// says "hold this frame", which is only correct for a source that has exactly one.
    ///
    /// Holding needs the composition to have a length, because a held frame has no end of
    /// its own; without one the source is used as it comes and contributes its single
    /// frame. This is the composition graph only: the realtime path carries its own layer
    /// types and is untouched by this variant.
    Still(PathBuf),
    /// A `lavfi` filtergraph string opened via `movie=<str>:format_name=lavfi`.
    Lavfi(String),
    /// A generated text/title layer over a transparent canvas.
    Text(TextSpec),
    /// A generated solid-color fill.
    Solid(Color),
}

/// A low-resolution proxy substitute for a [`VideoLayer`]'s source.
///
/// When set on [`VideoLayer::proxy`], frames are decoded from [`path`](Self::path)
/// instead of the layer's `source`, then scaled up to `width` × `height` (the
/// original source resolution) before any other processing. This lets callers
/// render from small proxy files for speed while producing full-resolution output.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ProxySource {
    /// Path to the proxy media file to decode from.
    pub path: PathBuf,
    /// Original source width, in pixels. Decoded proxy frames are scaled to this.
    pub width: u32,
    /// Original source height, in pixels. Decoded proxy frames are scaled to this.
    pub height: u32,
}

impl ProxySource {
    /// A proxy at `path` standing in for a `width` x `height` source.
    ///
    /// ```
    /// use ff_filter::ProxySource;
    ///
    /// let proxy = ProxySource::new("clip_proxy.mp4", 1920, 1080);
    /// assert_eq!(proxy.width, 1920);
    /// ```
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, width: u32, height: u32) -> Self {
        Self {
            path: path.into(),
            width,
            height,
        }
    }
}

/// A single video layer in a [`MultiTrackComposer`] composition.
///
/// Layers are composited in the order they are added, the first
/// ([`add_layer`](MultiTrackComposer::add_layer)) at the bottom of the stack.
/// Trim / timeline placement are expressed by the caller as leading
/// [`FilterStep`](crate::graph::filter_step::FilterStep)s in [`effects`](Self::effects)
/// (e.g. [`Trim`](crate::graph::filter_step::FilterStep::Trim) +
/// [`OffsetPts`](crate::graph::filter_step::FilterStep::OffsetPts)); this layer type is
/// model-free.
///
/// The `x`, `y`, `scale_x`, `scale_y`, `rotation`, and `opacity` fields accept
/// either a constant ([`AnimatedValue::Static`]) or a time-varying keyframe
/// track ([`AnimatedValue::Track`]).  The initial filter graph is built from
/// the value at `Duration::ZERO`; per-frame updates are added in issue #363.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct VideoLayer {
    /// Where this layer's frames come from (a file, a `lavfi` string, or a
    /// generated text/solid source).
    pub source: LayerSource,
    /// Optional low-resolution proxy to decode from instead of `source`.
    ///
    /// When `Some`, frames are decoded from the proxy and scaled up to the
    /// original source resolution before trim/effects/compositing, so the
    /// output is identical in size to a non-proxy render. Only meaningful for a
    /// [`LayerSource::File`] source.
    pub proxy: Option<ProxySource>,
    /// X offset on the canvas in pixels (top-left origin).
    pub x: AnimatedValue<f64>,
    /// Y offset on the canvas in pixels.
    pub y: AnimatedValue<f64>,
    /// Horizontal scale factor applied to the source frame (`1.0` = original width).
    pub scale_x: AnimatedValue<f64>,
    /// Vertical scale factor applied to the source frame (`1.0` = original height).
    pub scale_y: AnimatedValue<f64>,
    /// Clockwise rotation in degrees (`0.0` = no rotation).
    pub rotation: AnimatedValue<f64>,
    /// Opacity (`0.0` = fully transparent, `1.0` = fully opaque).
    pub opacity: AnimatedValue<f64>,
    /// How this layer blends with the layer(s) below it.
    ///
    /// [`BlendMode::Normal`] uses the `FFmpeg` `overlay` filter (standard alpha-over composite).
    /// All other modes use the `FFmpeg` `blend` filter with the corresponding `all_mode`.
    /// Defaults to [`BlendMode::Normal`].
    ///
    /// Colour blend only — applies when [`composite_op`](Self::composite_op) is
    /// [`CompositeOp::Over`]. For a non-`Over` composite op the layer is composited
    /// by the Porter-Duff operator and `blend_mode` is not additionally applied.
    pub blend_mode: BlendMode,
    /// Porter-Duff alpha-compositing operator for placing this layer over the
    /// canvas. Defaults to [`CompositeOp::Over`] (standard alpha-over).
    ///
    /// `Over` keeps the existing [`blend_mode`](Self::blend_mode) compositing
    /// (overlay / `blend all_mode`). `Under`/`In`/`Out`/`Atop`/`Xor` composite the
    /// layer via the corresponding Porter-Duff construction (the colour
    /// `blend_mode` is not applied in that case).
    ///
    /// For a non-`Over` op, [`opacity`](Self::opacity) uses its initial value
    /// only — animated opacity is not tracked per-frame on these paths (the
    /// `blend all_opacity` / `overlay` alpha is set once at build time).
    pub composite_op: CompositeOp,
    /// Per-layer video filter steps applied to this layer's decoded stream before compositing.
    ///
    /// Applied in order after scale/rotate/opacity and before the `overlay` node.
    ///
    /// A timeline trim (`Trim` + `ResetPts`) belongs at the front, so it precedes
    /// everything timing-sensitive. The clip's **placement** (`OffsetPts`) belongs after a
    /// `Speed` rather than before it: `setpts=PTS/factor` scales every timestamp upstream
    /// of itself, so a placement emitted first is scaled along with the content and the
    /// clip starts at `offset / speed` instead of at `offset`.
    ///
    /// Typical use: `FilterStep::Eq { brightness, contrast, saturation }` for per-clip
    /// color correction. An empty `Vec` (the default) is a no-op.
    pub effects: Vec<crate::graph::filter_step::FilterStep>,
    /// The colour range to read a file or image source as, in place of what its frames
    /// record; `None` reads their own. Whichever it is, the layer is converted to the
    /// limited range the composition works in before anything else touches it.
    pub source_range: Option<ff_format::ColorRange>,
    /// The YCbCr matrix a file or image source was encoded with. `Some` converts the
    /// layer from it to BT.709, the matrix the composition and its output work in, in
    /// the same step that converts the range (#1986). `None` leaves the values as they
    /// are.
    pub source_matrix: Option<ff_format::ColorSpace>,
}

impl VideoLayer {
    /// Creates a layer that draws `source` unchanged at the canvas origin.
    ///
    /// The other fields start neutral: no proxy, `x` and `y` at `0.0`, `scale_x`
    /// and `scale_y` at `1.0`, no rotation, opacity `1.0`, [`BlendMode::Normal`],
    /// [`CompositeOp::Over`], no effects, and `source_range` and `source_matrix`
    /// `None`. Assign a field to change it.
    ///
    /// # Examples
    ///
    /// ```
    /// use ff_filter::{AnimatedValue, LayerSource, VideoLayer};
    ///
    /// let mut layer = VideoLayer::new(LayerSource::File("clip.mp4".into()));
    /// layer.x = AnimatedValue::Static(100.0);
    /// layer.opacity = AnimatedValue::Static(0.5);
    /// assert!(layer.effects.is_empty());
    /// ```
    #[must_use]
    pub fn new(source: LayerSource) -> Self {
        Self {
            source,
            proxy: None,
            x: AnimatedValue::Static(0.0),
            y: AnimatedValue::Static(0.0),
            scale_x: AnimatedValue::Static(1.0),
            scale_y: AnimatedValue::Static(1.0),
            rotation: AnimatedValue::Static(0.0),
            opacity: AnimatedValue::Static(1.0),
            blend_mode: BlendMode::Normal,
            composite_op: CompositeOp::Over,
            effects: Vec::new(),
            source_range: None,
            source_matrix: None,
        }
    }
}

/// Composes multiple video layers onto a solid-colour canvas.
///
/// Layers are composited in the order they are added (first at the bottom).  The
/// resulting [`FilterGraph`] is source-only — call [`FilterGraph::pull_video`]
/// in a loop to extract the output frames.  The graph terminates when the
/// last (top) layer finishes.
///
/// # Examples
///
/// ```ignore
/// use ff_filter::{LayerSource, MultiTrackComposer, VideoLayer};
///
/// let mut graph = MultiTrackComposer::new(1920, 1080)
///     .add_layer(VideoLayer::new(LayerSource::File("clip.mp4".into())))
///     .build()?;
///
/// while let Some(frame) = graph.pull_video()? {
///     // encode or display `frame`
/// }
/// ```
pub struct MultiTrackComposer {
    canvas_width: u32,
    canvas_height: u32,
    background: Rgb,
    frame_rate: f64,
    duration: Option<Duration>,
    layers: Vec<VideoLayer>,
}

impl MultiTrackComposer {
    /// Creates a new composer with a black canvas and no layers.
    pub fn new(canvas_width: u32, canvas_height: u32) -> Self {
        Self {
            canvas_width,
            canvas_height,
            background: Rgb {
                r: 0.0,
                g: 0.0,
                b: 0.0,
            },
            frame_rate: 30.0,
            duration: None,
            layers: Vec::new(),
        }
    }

    /// Sets the canvas background colour and returns the updated composer.
    #[must_use]
    pub fn background(self, rgb: Rgb) -> Self {
        Self {
            background: rgb,
            ..self
        }
    }

    /// Sets the output frame rate (frames per second) of the composition.
    ///
    /// The background canvas and the per-layer `fps` conform are generated at
    /// this rate, so it MUST match the rate the caller encodes/muxes at —
    /// otherwise the composited video is stretched or compressed by
    /// `this_rate / encode_rate` while the audio stays correct, desyncing A/V.
    /// Defaults to `30.0`.
    #[must_use]
    pub fn frame_rate(self, fps: f64) -> Self {
        Self {
            frame_rate: if fps > 0.0 { fps } else { 30.0 },
            ..self
        }
    }

    /// Sets how long the composition is, and returns the updated composer.
    ///
    /// This is the composition's own length, not any layer's: the background
    /// canvas is generated for exactly this long, so the graph ends here whatever
    /// the layers are doing. A layer that starts late or runs past the end is
    /// placed against that canvas rather than defining it.
    ///
    /// **Set it whenever the length is known.** Without it the canvas is
    /// generated indefinitely and the composition has to end with the last layer
    /// in the list instead, which makes the result depend on the order layers
    /// were added rather than on where they sit in time.
    #[must_use]
    pub fn duration(self, duration: Duration) -> Self {
        Self {
            duration: Some(duration),
            ..self
        }
    }

    /// Appends a video layer and returns the updated composer.
    ///
    /// A layer that cross-fades from its predecessor carries a
    /// [`FilterStep::XFade`](crate::graph::filter_step::FilterStep::XFade) in its
    /// [`effects`](VideoLayer::effects); the compositor wires the transition's
    /// second input from the preceding layer at build time.
    #[must_use]
    pub fn add_layer(self, layer: VideoLayer) -> Self {
        let mut layers = self.layers;
        layers.push(layer);
        Self { layers, ..self }
    }

    /// Builds a source-only [`FilterGraph`] that composites all layers.
    ///
    /// # Errors
    ///
    /// - [`FilterError::CompositionFailed`] — canvas width or height is zero,
    ///   no layers were added, or an underlying `FFmpeg` graph-construction
    ///   call failed.
    pub fn build(self) -> Result<FilterGraph, FilterError> {
        if self.canvas_width == 0 || self.canvas_height == 0 {
            return Err(FilterError::CompositionFailed {
                reason: format!(
                    "canvas dimensions must be non-zero: {}x{}",
                    self.canvas_width, self.canvas_height
                ),
            });
        }
        if self.layers.is_empty() {
            return Err(FilterError::CompositionFailed {
                reason: "no layers".to_string(),
            });
        }
        // Layers are composited in insertion order (caller emits them in the
        // intended bottom-to-top order); the compositor no longer reorders.
        let layers = self.layers;
        super::composition_inner::build_video_composition(
            self.canvas_width,
            self.canvas_height,
            self.background,
            self.frame_rate,
            &layers,
            self.duration,
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::graph::filter_step::FilterStep;

    /// The canvas is what ends the composition, so whether it carries a duration is
    /// the whole of the fix for #1803. Asserted as a string because CI's Linux
    /// `FFmpeg` is built without filters and cannot construct the graph to look.
    #[test]
    fn canvas_args_should_carry_the_duration_only_when_one_is_set() {
        let black = Rgb {
            r: 0.0,
            g: 0.0,
            b: 0.0,
        };
        let without = super::super::composition_inner::canvas_args(black, 1920, 1080, "30", None);
        assert_eq!(without, "c=#000000:s=1920x1080:r=30");

        let with = super::super::composition_inner::canvas_args(
            black,
            1920,
            1080,
            "30",
            Some(Duration::from_millis(12_500)),
        );
        assert_eq!(with, "c=#000000:s=1920x1080:r=30:d=12.500000");
    }

    /// A still is held by cloning its final frame, not by looping the source: looping
    /// was measured to hang the export for an `image2` input (a JPEG) while working for
    /// `png_pipe` (a PNG), so the spelling is what the fix for #1802 turns on. Asserted
    /// as strings because CI's Linux `FFmpeg` is built without filters and cannot
    /// construct the graph to look.
    #[test]
    fn still_source_args_should_clone_the_last_frame_and_retime_it() {
        let tpad = super::super::composition_inner::still_tpad_args();
        assert_eq!(
            tpad, "stop=-1:stop_mode=clone",
            "stop=-1 is infinite and clone repeats the frame; a finite count ends the still early"
        );

        let setpts = super::super::composition_inner::rate_setpts_expr("30");
        assert_eq!(
            setpts, "expr=N/(30)/TB",
            "a cloned frame repeats its source timestamp, so the rate has to be reimposed"
        );
        // A rate that is itself a division has to survive being spliced in.
        assert_eq!(
            super::super::composition_inner::rate_setpts_expr("30000/1001"),
            "expr=N/(30000/1001)/TB"
        );
    }

    #[test]
    fn composer_zero_canvas_size_should_err() {
        let result = MultiTrackComposer::new(0, 1080)
            .add_layer(VideoLayer {
                source_range: None,
                source_matrix: None,
                source: LayerSource::File("clip.mp4".into()),
                proxy: None,
                x: AnimatedValue::Static(0.0),
                y: AnimatedValue::Static(0.0),
                scale_x: AnimatedValue::Static(1.0),
                scale_y: AnimatedValue::Static(1.0),
                rotation: AnimatedValue::Static(0.0),
                opacity: AnimatedValue::Static(1.0),
                blend_mode: BlendMode::Normal,
                composite_op: CompositeOp::Over,
                effects: vec![],
            })
            .build();
        assert!(
            matches!(result, Err(FilterError::CompositionFailed { .. })),
            "expected CompositionFailed for zero width, got {result:?}"
        );

        let result = MultiTrackComposer::new(1920, 0)
            .add_layer(VideoLayer {
                source_range: None,
                source_matrix: None,
                source: LayerSource::File("clip.mp4".into()),
                proxy: None,
                x: AnimatedValue::Static(0.0),
                y: AnimatedValue::Static(0.0),
                scale_x: AnimatedValue::Static(1.0),
                scale_y: AnimatedValue::Static(1.0),
                rotation: AnimatedValue::Static(0.0),
                opacity: AnimatedValue::Static(1.0),
                blend_mode: BlendMode::Normal,
                composite_op: CompositeOp::Over,
                effects: vec![],
            })
            .build();
        assert!(
            matches!(result, Err(FilterError::CompositionFailed { .. })),
            "expected CompositionFailed for zero height, got {result:?}"
        );
    }

    #[test]
    fn composer_canvas_larger_than_track_should_succeed() {
        // A 1920×1080 canvas is larger than a typical 640×480 source track.
        // Canvas size is independent of layer resolution — placement at (x, y)
        // is handled by the overlay filter; no auto-scale is applied.
        // The validation guard must not reject non-zero canvas dimensions.
        // If the build fails it must be for an FFmpeg reason (e.g. source file
        // not found), not because of canvas size.
        let result = MultiTrackComposer::new(1920, 1080)
            .add_layer(VideoLayer {
                source_range: None,
                source_matrix: None,
                source: LayerSource::File("nonexistent_640x480.mp4".into()),
                proxy: None,
                x: AnimatedValue::Static(100.0),
                y: AnimatedValue::Static(100.0),
                scale_x: AnimatedValue::Static(1.0),
                scale_y: AnimatedValue::Static(1.0),
                rotation: AnimatedValue::Static(0.0),
                opacity: AnimatedValue::Static(1.0),
                blend_mode: BlendMode::Normal,
                composite_op: CompositeOp::Over,
                effects: vec![],
            })
            .build();
        if let Err(FilterError::CompositionFailed { ref reason }) = result {
            assert!(
                !reason.contains("canvas") && !reason.contains("zero"),
                "build failed due to canvas size, which must not happen for 1920x1080: {reason}"
            );
        }
        // Ok(_) is also acceptable if the movie source happened to be present.
    }

    #[test]
    fn composer_empty_layers_should_return_err() {
        let result = MultiTrackComposer::new(1920, 1080).build();
        assert!(
            matches!(result, Err(FilterError::CompositionFailed { .. })),
            "expected CompositionFailed, got {result:?}"
        );
    }

    #[test]
    fn video_layer_with_proxy_should_insert_scale_filter() {
        // When a proxy is set, a scale filter is inserted right after the movie
        // source to upscale to the original resolution. Build fails (nonexistent
        // file) but must NOT fail at "filter not found: scale".
        let result = MultiTrackComposer::new(1920, 1080)
            .add_layer(VideoLayer {
                source_range: None,
                source_matrix: None,
                source: LayerSource::File("nonexistent.mp4".into()),
                proxy: Some(ProxySource {
                    path: "nonexistent_proxy_quarter.mp4".into(),
                    width: 1920,
                    height: 1080,
                }),
                x: AnimatedValue::Static(0.0),
                y: AnimatedValue::Static(0.0),
                scale_x: AnimatedValue::Static(1.0),
                scale_y: AnimatedValue::Static(1.0),
                rotation: AnimatedValue::Static(0.0),
                opacity: AnimatedValue::Static(1.0),
                blend_mode: BlendMode::Normal,
                composite_op: CompositeOp::Over,
                effects: vec![],
            })
            .build();
        assert!(result.is_err(), "expected error (nonexistent proxy file)");
        if let Err(FilterError::CompositionFailed { ref reason }) = result {
            assert!(
                !reason.contains("filter not found: scale"),
                "scale filter must exist and be created for proxy upscale; got: {reason}"
            );
        }
    }

    #[test]
    fn video_layer_with_offset_pts_effect_should_insert_setpts() {
        // A timeline offset is expressed by the caller as an OffsetPts effect,
        // which builds a `setpts` node. Build fails (nonexistent file) but NOT at
        // "filter not found: setpts".
        let result = MultiTrackComposer::new(1920, 1080)
            .add_layer(VideoLayer {
                source_range: None,
                source_matrix: None,
                source: LayerSource::File("nonexistent.mp4".into()),
                proxy: None,
                x: AnimatedValue::Static(0.0),
                y: AnimatedValue::Static(0.0),
                scale_x: AnimatedValue::Static(1.0),
                scale_y: AnimatedValue::Static(1.0),
                rotation: AnimatedValue::Static(0.0),
                opacity: AnimatedValue::Static(1.0),
                blend_mode: BlendMode::Normal,
                composite_op: CompositeOp::Over,
                effects: vec![FilterStep::OffsetPts { seconds: 2.0 }],
            })
            .build();
        assert!(result.is_err(), "expected error (nonexistent file)");
        if let Err(FilterError::CompositionFailed { ref reason }) = result {
            assert!(
                !reason.contains("filter not found: setpts"),
                "setpts must exist in FFmpeg and be created; got: {reason}"
            );
        }
    }

    #[test]
    fn layer_without_timeline_effects_should_not_insert_setpts() {
        // A layer whose effects carry no Trim/OffsetPts inserts no `setpts` node.
        let result = MultiTrackComposer::new(1920, 1080)
            .add_layer(VideoLayer {
                source_range: None,
                source_matrix: None,
                source: LayerSource::File("nonexistent.mp4".into()),
                proxy: None,
                x: AnimatedValue::Static(0.0),
                y: AnimatedValue::Static(0.0),
                scale_x: AnimatedValue::Static(1.0),
                scale_y: AnimatedValue::Static(1.0),
                rotation: AnimatedValue::Static(0.0),
                opacity: AnimatedValue::Static(1.0),
                blend_mode: BlendMode::Normal,
                composite_op: CompositeOp::Over,
                effects: vec![],
            })
            .build();
        if let Err(FilterError::CompositionFailed { ref reason }) = result {
            assert!(
                !reason.contains("setpts"),
                "no setpts node must appear without timeline effects; got: {reason}"
            );
        }
    }
}
