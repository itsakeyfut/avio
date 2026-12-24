//! Pure per-clip derivation for the export path.
//!
//! [`Timeline::render`](crate::Timeline::render) interprets each [`Clip`]'s
//! editorial fields into an `ff-filter` [`VideoLayer`] / [`AudioTrack`] for the
//! offline compositor/mixer. That interpretation — the leading trim/offset/speed
//! filter steps, the per-clip effect chain, the trailing cross-fade, and the
//! static-vs-keyframe-vs-track-animation merge — lives here as pure functions so
//! it has exactly one home and can be unit-tested without `FFmpeg`. The `render`
//! caller keeps the I/O (probing source resolution and durations).
//!
//! The compositing part of this interpretation (the per-clip effect chain) is
//! shared with the preview path via [`Clip::video_effect_chain`] /
//! [`Clip::realtime_layer_descriptor`]. The remaining export-only concepts that
//! preview does not yet honour are the `derive(model, t)` unification target of
//! #1351 (see `docs/specs/engine-and-primitives.md` §2.1).

use std::path::Path;
use std::time::Duration;

use ff_filter::{
    AnimatedValue, AnimationTrack, AudioTrack, BlendMode, CompositeOp, FilterStep, Keyframe,
    LayerSource, PitchAlgo, ProxySource, RealtimeLayerDescriptor, ScaleAlgorithm, VideoLayer,
};
use ff_format::ChannelLayout;

use crate::clip::{Clip, ClipSource, FitMode};
use crate::track::TrackAutomation;

/// Resolves a track-level automation slot: `AnimatedValue::Track` when the track
/// carries an animation for the property, else `Static(default)`.
fn track_anim(slot: Option<&AnimationTrack<f64>>, default: f64) -> AnimatedValue<f64> {
    slot.map_or(AnimatedValue::Static(default), |t| {
        AnimatedValue::Track(t.clone())
    })
}

/// The per-clip video transform shared by the export [`VideoLayer`] and the
/// preview [`RealtimeLayerDescriptor`]: the 3-way-merged opacity/position, the
/// scale/rotation, and the blend/composite operators. This is the single
/// interpretation both executors consume; only the temporal steps (trim/offset/
/// speed) and the cross-fade differ between the two paths.
struct VideoTransform {
    opacity: AnimatedValue<f64>,
    x: AnimatedValue<f64>,
    y: AnimatedValue<f64>,
    scale_x: AnimatedValue<f64>,
    scale_y: AnimatedValue<f64>,
    rotation: AnimatedValue<f64>,
    blend_mode: BlendMode,
    composite_op: CompositeOp,
}

/// Computes the shared [`VideoTransform`]: a per-clip keyframe track wins, then a
/// static non-neutral value, then any timeline track-level animation.
fn video_transform(clip: &Clip, automation: &TrackAutomation) -> VideoTransform {
    #[allow(clippy::float_cmp)]
    let opacity = if let Some(track) = &clip.opacity_track {
        AnimatedValue::Track(track.clone())
    } else if clip.opacity != 1.0 {
        AnimatedValue::Static(f64::from(clip.opacity))
    } else {
        track_anim(automation.opacity.as_ref(), 1.0)
    };
    #[allow(clippy::float_cmp)]
    let x = if let Some(track) = &clip.x_track {
        AnimatedValue::Track(track.clone())
    } else if clip.x != 0.0 {
        AnimatedValue::Static(clip.x)
    } else {
        track_anim(automation.x.as_ref(), 0.0)
    };
    #[allow(clippy::float_cmp)]
    let y = if let Some(track) = &clip.y_track {
        AnimatedValue::Track(track.clone())
    } else if clip.y != 0.0 {
        AnimatedValue::Static(clip.y)
    } else {
        track_anim(automation.y.as_ref(), 0.0)
    };
    // The uniform per-clip `scale` drives both axes; a per-clip track wins, then a
    // static non-neutral value, then the per-axis timeline animation (kept
    // independent for `scale_x` vs `scale_y` in the fallback).
    #[allow(clippy::float_cmp)]
    let scale_x = if let Some(track) = &clip.scale_track {
        AnimatedValue::Track(track.clone())
    } else if clip.scale != 1.0 {
        AnimatedValue::Static(clip.scale)
    } else {
        track_anim(automation.scale_x.as_ref(), 1.0)
    };
    #[allow(clippy::float_cmp)]
    let scale_y = if let Some(track) = &clip.scale_track {
        AnimatedValue::Track(track.clone())
    } else if clip.scale != 1.0 {
        AnimatedValue::Static(clip.scale)
    } else {
        track_anim(automation.scale_y.as_ref(), 1.0)
    };
    #[allow(clippy::float_cmp)]
    let rotation = if let Some(track) = &clip.rotation_track {
        AnimatedValue::Track(track.clone())
    } else if clip.rotation != 0.0 {
        AnimatedValue::Static(clip.rotation)
    } else {
        track_anim(automation.rotation.as_ref(), 0.0)
    };
    VideoTransform {
        opacity,
        x,
        y,
        scale_x,
        scale_y,
        rotation,
        blend_mode: clip.blend_mode,
        composite_op: clip.composite_op,
    }
}

/// Multiplies every keyframe value by `dim`, converting a scale **factor** track
/// into a **pixel** track for [`FilterStep::ScaleAnimated`] (which sizes in pixels,
/// while the static compositor node uses `canvas * factor`). Timestamps and easing
/// are preserved so the animation shape is unchanged.
fn scale_track_pixels(track: &AnimationTrack<f64>, dim: u32) -> AnimationTrack<f64> {
    let mut out = AnimationTrack::new();
    for kf in track.keyframes() {
        out = out.push(Keyframe::new(
            kf.timestamp,
            kf.value * f64::from(dim),
            kf.easing.clone(),
        ));
    }
    out
}

/// Maps a scale-factor [`AnimatedValue`] to pixels (`value * dim`), keeping the
/// `Static`/`Track` shape.
fn to_pixels(value: &AnimatedValue<f64>, dim: u32) -> AnimatedValue<f64> {
    match value {
        AnimatedValue::Static(v) => AnimatedValue::Static(v * f64::from(dim)),
        AnimatedValue::Track(t) => AnimatedValue::Track(scale_track_pixels(t, dim)),
    }
}

/// The per-frame geometry: when the merged scale or rotation is animated, returns the
/// self-animating [`FilterStep::ScaleAnimated`]/[`RotateAnimated`] steps to splice
/// into the effect chain plus the **neutralized** static scalars (`scale=1.0` /
/// `rotation=0.0`) so the compositor's static transform node is skipped and the
/// animation is applied once, per frame, identically in preview and export
/// A non-animated axis returns no step and its scalar unchanged.
fn animated_geometry(
    transform: &VideoTransform,
    canvas_width: u32,
    canvas_height: u32,
) -> (
    Vec<FilterStep>,
    AnimatedValue<f64>,
    AnimatedValue<f64>,
    AnimatedValue<f64>,
) {
    let mut steps = Vec::new();
    let mut scale_x = transform.scale_x.clone();
    let mut scale_y = transform.scale_y.clone();
    let mut rotation = transform.rotation.clone();

    // Rotation is emitted BEFORE scale: `RotateAnimated` supersamples around a stable
    // input size, so it must run on the un-scaled frame; an animated `ScaleAnimated`
    // then varies the output size, which the downstream `overlay` handles. (Scale is
    // uniform for the clip `scale`, so the two commute.)
    if matches!(transform.rotation, AnimatedValue::Track(_)) {
        steps.push(FilterStep::RotateAnimated {
            // `angle` is degrees (matching the compositor's static rotate node).
            angle: transform.rotation.clone(),
            fill_color: "black".to_string(),
        });
        rotation = AnimatedValue::Static(0.0);
    }
    // Scale animates as a whole (both axes) whenever either axis is a track, so the
    // single `ScaleAnimated` owns both dimensions and both scalars neutralize.
    if matches!(transform.scale_x, AnimatedValue::Track(_))
        || matches!(transform.scale_y, AnimatedValue::Track(_))
    {
        steps.push(FilterStep::ScaleAnimated {
            width: to_pixels(&transform.scale_x, canvas_width),
            height: to_pixels(&transform.scale_y, canvas_height),
            algorithm: ScaleAlgorithm::Bicubic,
        });
        scale_x = AnimatedValue::Static(1.0);
        scale_y = AnimatedValue::Static(1.0);
    } else if let (AnimatedValue::Static(x), AnimatedValue::Static(y)) = (&scale_x, &scale_y)
        && ((x - 1.0).abs() > f64::EPSILON || (y - 1.0).abs() > f64::EPSILON)
    {
        // Lifted off the layer scalar; the caller appends it as a step (`static_scale`).
        scale_x = AnimatedValue::Static(1.0);
        scale_y = AnimatedValue::Static(1.0);
    }
    (steps, scale_x, scale_y, rotation)
}

/// A static scale as a step of its own: a factor of the layer's frame, `None` at 1.0
/// or when the scale is animated (`animated_geometry` owns that).
///
/// It runs after the picture head, the framing and the effect chain, which is where
/// the GPU route applies a scale (on the layer's transform), so an anamorphic source
/// scales from its display size and a fit or a pixel-sized effect sees the same
/// frame on every route (#1790).
fn static_scale(transform: &VideoTransform) -> Option<FilterStep> {
    match (&transform.scale_x, &transform.scale_y) {
        (AnimatedValue::Static(x), AnimatedValue::Static(y))
            if (x - 1.0).abs() > f64::EPSILON || (y - 1.0).abs() > f64::EPSILON =>
        {
            Some(FilterStep::ScaleBy { x: *x, y: *y })
        }
        _ => None,
    }
}

/// Maps a clip's [`FitMode`] to the canvas-relative framing [`FilterStep`], or
/// `None` for [`FitMode::None`] (native size, no framing). Shared by the export
/// [`video_layer`] and preview [`realtime_descriptor`] paths so both frame a clip
/// against the canvas identically. `cw`/`ch` are the project canvas dimensions.
fn fit_step(clip: &Clip, cw: u32, ch: u32) -> Option<FilterStep> {
    if cw == 0 || ch == 0 {
        return None; // no canvas to frame against
    }
    match clip.fit {
        FitMode::None => None,
        FitMode::Stretch => Some(FilterStep::Scale {
            width: cw,
            height: ch,
            algorithm: ScaleAlgorithm::Bilinear,
        }),
        FitMode::Fit => Some(FilterStep::FitToAspect {
            width: cw,
            height: ch,
            color: "black".to_string(),
        }),
        FitMode::Fill => Some(FilterStep::FillToAspect {
            width: cw,
            height: ch,
        }),
    }
}

/// Where a clip sits on its track's composited stream, and what its two transition
/// boundaries cost it.
///
/// The caller supplies these rather than [`video_layer`] deriving them, because both
/// durations come from `transition::effective_duration` — which probes the source for
/// the handle — while everything else in `derive` is a pure model→primitive mapping.
/// [`Default`] is a clip with no transition at either boundary: the track's only clip,
/// or a layer whose transitions the caller renders itself (the GPU drain).
#[derive(Default)]
pub(crate) struct Placement {
    /// This clip's authored start measured along the track's composited stream, which is
    /// exactly the `xfade` offset a transition on this clip needs. `None` marks the
    /// track's first clip: a transition there is ignored with a warning.
    pub(crate) stream_start: Option<f64>,
    /// This clip's own transition, after the clamp to its predecessor's handle.
    pub(crate) transition: Duration,
    /// The *next* clip's transition, which this clip has to keep producing frames for
    /// past its out-point.
    pub(crate) handle: Duration,
    /// The clip's display size when its pixels are not square, from
    /// `timeline::clip_display_size`; `None` for square, untagged or unprobed sources.
    pub(crate) display_size: Option<(u32, u32)>,
    /// The source's frame rate, from `timeline::clip_source_rate`; `None` for a
    /// generated or unprobed source.
    pub(crate) source_rate: Option<f64>,
}

/// How far a frame's timestamp may sit past a slot boundary and still count as starting
/// in that slot: a container's timestamp rounding, not a frame's timing.
pub(crate) const SLOT_TOLERANCE_SECS: f64 = 0.001;

/// The steps at the head of a layer's picture, before anything that sizes, places
/// or colours it, the same on every route: straight colour first, for a source
/// whose alpha is premultiplied (#1981), then square pixels (#1976).
pub(crate) fn picture_head_steps(clip: &Clip, display_size: Option<(u32, u32)>) -> Vec<FilterStep> {
    let unpremultiply = (clip.interpretation.alpha_mode
        == Some(ff_format::AlphaMode::Premultiplied))
    .then_some(FilterStep::Unpremultiply);
    gamut_step(clip)
        .into_iter()
        .chain(unpremultiply)
        .chain(square_pixels_step(display_size))
        .collect()
}

/// The step that converts a source graded in other primaries or with another
/// transfer to BT.709, or `None` for a BT.709 source (#2015).
///
/// First at the head of the picture, so every effect sees BT.709. The layer is
/// already in the BT.709 matrix and the limited range (#1986), which is what the
/// step is told it receives. A name `colorspace` does not take, an HDR transfer, and
/// a source with alpha, of odd size or RGB, are refused by the export before this
/// is reached.
pub(crate) fn gamut_step(clip: &Clip) -> Option<FilterStep> {
    use ff_format::{ColorPrimaries, ColorTransfer};
    let primaries = clip
        .interpretation
        .color_primaries
        .unwrap_or(ColorPrimaries::Bt709);
    let transfer = clip
        .interpretation
        .color_transfer
        .unwrap_or(ColorTransfer::Bt709);
    // sRGB is BT.709's primaries with the curve images are made for, and every route
    // shows an sRGB image as it is, so it needs no conversion.
    let bt709 = |p: ColorPrimaries, t: ColorTransfer| {
        matches!(p, ColorPrimaries::Bt709 | ColorPrimaries::Unknown)
            && matches!(
                t,
                ColorTransfer::Bt709 | ColorTransfer::Srgb | ColorTransfer::Unknown
            )
    };
    // PQ and HLG need tone mapping, which the export refuses; the preview, which
    // has no such error, shows them unconverted.
    if bt709(primaries, transfer) || matches!(transfer, ColorTransfer::Pq | ColorTransfer::Hlg) {
        return None;
    }
    let primaries = colorspace_primaries(primaries).unwrap_or("bt709");
    let transfer = colorspace_transfer(transfer).unwrap_or("bt709");
    Some(FilterStep::Raw {
        filter: "colorspace".to_string(),
        args: format!("all=bt709:iprimaries={primaries}:itrc={transfer}:ispace=bt709:irange=tv"),
    })
}

/// `colorspace`'s name for primaries, or `None` for primaries it does not take
/// (`libavfilter/vf_colorspace.c`).
pub(crate) fn colorspace_primaries(p: ff_format::ColorPrimaries) -> Option<&'static str> {
    use ff_format::ColorPrimaries;
    Some(match p {
        ColorPrimaries::Bt709 => "bt709",
        ColorPrimaries::Bt470bg => "bt470bg",
        ColorPrimaries::Smpte170m => "smpte170m",
        ColorPrimaries::Smpte240m => "smpte240m",
        ColorPrimaries::Film => "film",
        ColorPrimaries::DciP3 => "smpte431",
        ColorPrimaries::DisplayP3 => "smpte432",
        ColorPrimaries::Bt2020 => "bt2020",
        _ => return None,
    })
}

/// `colorspace`'s name for an SDR transfer, or `None` for one it does not take,
/// PQ and HLG among them (`libavfilter/vf_colorspace.c`).
pub(crate) fn colorspace_transfer(t: ff_format::ColorTransfer) -> Option<&'static str> {
    use ff_format::ColorTransfer;
    Some(match t {
        ColorTransfer::Bt709 => "bt709",
        ColorTransfer::Gamma22 => "gamma22",
        ColorTransfer::Gamma28 => "gamma28",
        ColorTransfer::Smpte170m => "smpte170m",
        ColorTransfer::Smpte240m => "smpte240m",
        ColorTransfer::Linear => "linear",
        ColorTransfer::Srgb => "iec61966-2-1",
        ColorTransfer::Bt2020_10 => "bt2020-10",
        ColorTransfer::Bt2020_12 => "bt2020-12",
        _ => return None,
    })
}

/// The step that turns a clip whose pixels are not square into square pixels at its
/// display size, or `None` when there is nothing to change (#1976).
///
/// It goes at the head of the layer's picture steps on every route, so the fit, the
/// placement and the effects all see a frame of the shape it is displayed at: the CPU
/// export and the preview build it as `scale`, the GPU route maps it to its own scale
/// node, and none of them reads the sample aspect ratio again. Applying the ratio inside
/// each compositor instead would be one rule implemented three times.
pub(crate) fn square_pixels_step(display_size: Option<(u32, u32)>) -> Option<FilterStep> {
    display_size.map(|(width, height)| FilterStep::Scale {
        width,
        height,
        algorithm: ScaleAlgorithm::Bicubic,
    })
}

/// How many output frames a span of `span_secs` seconds of composited material occupies
/// when it starts at `offset_secs`: the frame its end rounds to minus the frame its start
/// rounds to, both by [`offset_frames`], and at least one. `None` when the rate is not
/// usable.
///
/// Rounding both ends with the placement's own rule is what makes adjacent clips tile:
/// one clip's end is the next clip's start, so they meet on the same frame with no slot
/// counted twice and none left over. Taking the ceiling of each clip's length instead
/// counted both halves of a frame two clips share, so two 34.5-frame pieces of a cut
/// clip occupied 70 slots where the programme is 69 (#1972). Rounding the end also
/// absorbs floating-point noise: `1.0 + 0.6 / 0.5` is a hair over `2.2`, and its frame
/// is still 66. A span shorter than a frame still occupies one, as before (#1862); an
/// empty span occupies none.
pub(crate) fn slots_for_span(offset_secs: f64, span_secs: f64, frame_rate: f64) -> Option<u64> {
    // An empty span occupies nothing; only a span shorter than a frame keeps one.
    if span_secs <= 0.0 {
        return Some(0);
    }
    let start = offset_frames(offset_secs, frame_rate)?;
    let end = offset_frames(offset_secs + span_secs, frame_rate)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((end - start).max(1.0) as u64)
}

/// **The one definition of how many frames a clip occupies** (#1972).
///
/// Its composited span (its trimmed source length over its speed) as
/// [`slots_for_span`] counts it from the clip's offset, or `None` when the clip has no
/// out-point and so no known length. `timeline::composition_end` ends the canvas on it,
/// the CPU layer is held and cut to it, and the GPU reader produces exactly it. What a
/// layer delivers on its own cannot be predicted from a formula once `setpts` and `fps`
/// are in the chain (measured in #1974), so the count is a definition every route is
/// made to honour rather than a prediction of what the filters emit.
pub(crate) fn clip_slots(clip: &Clip, frame_rate: f64) -> Option<u64> {
    let span =
        crate::transition::composited_secs(clip.duration()?.as_secs_f64(), clip.playback_rate());
    slots_for_span(clip.offset.as_secs_f64(), span, frame_rate)
}

/// Which output frame a timeline position falls on at `frame_rate`.
///
/// **The one rounding rule for a clip's placement.** The emitted `OffsetPts` and the
/// composition's own length both have to land on the same frame, or the composition ends
/// up a slot longer or shorter than the layer fills (#1862). Both read this, so they
/// cannot drift apart.
///
/// **Rounding, not truncating, and that is load-bearing.** Converting a position into a
/// `Duration` and back is inexact at every rate, because a frame is rarely a whole number
/// of nanoseconds and `Duration::from_secs_f64` is itself approximate: measured over 2006
/// frames, flooring here loses between 135 and 783 of them, at `25/1` and `50/1` as well
/// as at `30000/1001`. Rounding loses none at any rate.
/// `tests/frame_rate_round_trip.rs` pins both halves of that, so this cannot be
/// simplified to a cast without a test going red (#1947).
///
/// `None` when the rate is not a usable number, which leaves a caller free to fall back
/// to the unquantised position rather than collapsing every offset to zero.
pub(crate) fn offset_frames(seconds: f64, frame_rate: f64) -> Option<f64> {
    // Through `ff_format::time::frame_at_seconds`, which is the only implementation of the
    // rule. `Timeline::frame_at` hands a host the answer from the same function, so the
    // position a caller is told a frame is at and the position the export puts it at
    // cannot come to differ (#1827).
    //
    // `f64` rather than the `u64` the primitive returns because `snap_to_frame` divides
    // this back by the rate; the value is a whole number either way.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a frame index large enough to lose precision as f64 is 9.5 million years of material"
    )]
    ff_format::time::frame_at_seconds(seconds, frame_rate).map(|frame| frame as f64)
}

/// Hand-computed frame positions at `30000/1001`, used by the test below.
///
/// Each nanosecond figure is `frame * 1001 / 30000` seconds worked out as an exact
/// fraction and then truncated to nanoseconds, which is what `Duration` holds. They are
/// written out rather than computed so the test cannot agree with the code by performing
/// the same float arithmetic twice, which is what the acceptance criterion asks for.
#[cfg(test)]
const NTSC_POSITIONS: &[(u64, u64)] = &[
    (1, 33_366_666),
    (2, 66_733_333),
    (3, 100_100_000),
    (30, 1_001_000_000),
    (1800, 60_060_000_000),
    (108_000, 3_603_600_000_000),
];

/// A timeline position snapped to the frame [`offset_frames`] puts it on.
fn snap_to_frame(seconds: f64, frame_rate: f64) -> f64 {
    offset_frames(seconds, frame_rate).map_or(seconds, |f| f / frame_rate)
}

/// Derives the export [`VideoLayer`] for one clip.
///
/// `canvas_width`/`canvas_height` are the project canvas dimensions (for the
/// [`fit`](Clip::fit) framing step). `placement` carries the clip's transition
/// boundaries; `proxy` is the caller-probed proxy source, and `still` the caller-probed
/// answer to whether the source is a single image, which decides whether the emitted
/// [`LayerSource`] holds its frame (#1802).
// The canvas size and the frame rate are the project's output format rather than
// separate knobs, but folding them into a struct would touch every caller for no gain
// here; `drain_video_gpu` carries the same allow for the same reason.
#[allow(clippy::too_many_arguments)]
pub(crate) fn video_layer(
    clip: &Clip,
    track_idx: usize,
    automation: &TrackAutomation,
    canvas_width: u32,
    canvas_height: u32,
    frame_rate: f64,
    placement: &Placement,
    proxy: Option<ProxySource>,
    still: bool,
) -> VideoLayer {
    let Placement {
        stream_start,
        transition: transition_dur,
        handle,
        display_size,
        source_rate,
    } = *placement;
    // Timeline trim is emitted first so it precedes everything timing-sensitive, and
    // the clip's placement on the timeline is emitted last of the temporal steps: the
    // retime (`setpts=PTS/factor`) scales every timestamp upstream of it, so an offset
    // emitted before it would be scaled too and the clip would start at
    // `offset / speed` (#1804). `offset` is a position on the timeline, which a retime
    // does not move. The GPU compositor is not a second reading to reconcile against
    // here: it declines a retimed clip outright (`gpu_export.rs`), so the two orders
    // never meet today. #1773 removes that restriction, and the compositor's node
    // order has to adopt this one when it does.
    let mut layer_effects: Vec<FilterStep> = Vec::new();
    // A variable-rate source read by frame index is re-timed before anything reads
    // its timestamps, the trim included: its in- and out-points are on the index
    // clock (#1988).
    if let Some(o) = crate::timeline::index_override(clip) {
        layer_effects.push(FilterStep::FrameIndexPts {
            rate: o.file.as_f64(),
        });
    }
    // A clip placed by index is cut by frame number: the placed times are rounded to
    // the stream's time base, and a time cut at a frame's own time missed it (an
    // in-point at 10/60 s dropped frame 10). A frame is kept from the first whose
    // placed time is at or after the point, as the preview seeks (#1988).
    let index_rate = crate::timeline::index_override(clip).map(|o| o.file.as_f64());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frame_at = |t: Duration, rate: f64| (t.as_secs_f64() * rate - 1e-6).ceil().max(0.0) as u64;
    if clip.in_point.is_some() || clip.out_point.is_some() {
        if let Some(rate) = index_rate {
            layer_effects.push(FilterStep::TrimFrames {
                start: clip.in_point.map_or(0, |d| frame_at(d, rate)),
                end: clip.out_point.map(|d| {
                    frame_at(
                        d + crate::transition::to_source(handle, clip.playback_rate()),
                        rate,
                    )
                }),
            });
        } else {
            layer_effects.push(FilterStep::Trim {
                start: clip.in_point.map(|d| d.as_secs_f64()),
                // The next clip's transition blends against this clip's frames *past* its
                // out-point, so the trim has to let them through. `handle` is
                // already clamped to what the source actually has, and is zero when the
                // next clip carries no transition. It is a timeline span, and this trim runs
                // before `Speed`, so it converts to source seconds first.
                end: clip.out_point.map(|d| {
                    (d + crate::transition::to_source(handle, clip.playback_rate())).as_secs_f64()
                }),
            });
        }
        // A clip cut at an in-point counts its time from the cut, not from the first
        // frame kept after it: a cut between two frames otherwise moves the whole
        // picture up to a frame early, ahead of the sound cut at the in-point and of
        // the GPU route and the preview, which both count from it (#1993). A clip with
        // no in-point counts from its first frame, because an in-point is read on the
        // source's own clock and a source whose first frame is past zero would
        // otherwise hold that frame for the whole gap.
        //
        // At the output's own rate the frames go one to a slot, as the GPU route
        // places them: counting from a cut between two frames would show the first
        // twice and drop the last, so the part of the first frame's lead under one
        // frame is absorbed. A lead of whole frames, a picture that starts after its
        // sound, is kept (#1997).
        let in_secs = clip.in_point.map_or(0.0, |d| d.as_secs_f64());
        let one_to_one = (clip.playback_rate() - 1.0).abs() <= 1e-9
            && clip.speed_track.is_none()
            && frame_rate.is_finite()
            && frame_rate > 0.0
            && source_rate.is_some_and(|r| (r - frame_rate).abs() <= 1e-3);
        layer_effects.push(if one_to_one {
            FilterStep::FromInPointOnGrid {
                seconds: in_secs,
                interval: 1.0 / frame_rate,
            }
        } else if in_secs > 0.0 {
            FilterStep::FromInPoint { seconds: in_secs }
        } else {
            FilterStep::ResetPts
        });
    }
    let rate = clip.playback_rate();
    // A ramp whose mean happens to be 1 still retimes every frame.
    let unity = (rate - 1.0).abs() <= 1e-9 && clip.speed_track.is_none();
    let file = !still && matches!(clip.source, ClipSource::File(_));
    // Make the layer exactly as long as the clip's slots, the length the canvas ends
    // on (#1972). Only a file clip with a known length: a still holds already, and a
    // generated source has no source to run out of.
    let slots = if file && frame_rate.is_finite() && frame_rate > 0.0 {
        clip_slots(clip, frame_rate)
    } else {
        None
    };
    // A stream that reaches its file's end ends at the start of its last frame, so
    // that frame has no length: `Fps` drops it and `Speed` leaves it zero-length, and
    // the slot shows the frame before it or the background (#1989). One clone after it
    // gives it a length; the slot trim below, or the canvas, cuts the clone.
    if file && (!unity || slots.is_some()) {
        layer_effects.push(FilterStep::PadLastFrame);
    }
    if let Some(points) = retime_points(clip) {
        layer_effects.push(FilterStep::Retime { points });
    } else if !unity {
        layer_effects.push(FilterStep::Speed { factor: rate });
    }
    // Holding the last frame covers a source that runs out a slot early, which
    // rendered as background; the trim cuts one that runs a slot long, whose extra
    // frame the canvas cut off the export. Cut on time, not on a frame count: a source
    // at another rate is not converted to the timeline's at unity speed, so its frames
    // are not the output's slots. The transition handle passes through as the trim
    // above lets it, in timeline seconds.
    if let Some(slots) = slots {
        #[allow(clippy::cast_precision_loss)]
        let body = slots as f64 / frame_rate;
        // Put the frames on the output's grid first, so the time cut below keeps exactly
        // `slots` of them. A source at another rate is otherwise not converted at unity
        // speed, and its last kept frame runs past the cut into the next slot, where the
        // composite still shows it (measured: a 25 fps source rendered one slot more
        // than the GPU route). A retimed clip is already on the grid: `Speed` conforms.
        if unity {
            // A frame its container rounded just past a slot boundary still starts in
            // that slot. A millisecond covers the commonest rounding, whole-millisecond
            // timestamps, and is far below any frame interval (#1991).
            layer_effects.push(FilterStep::EarlierPts {
                seconds: SLOT_TOLERANCE_SECS,
            });
            layer_effects.push(FilterStep::Fps { rate: frame_rate });
        }
        layer_effects.push(FilterStep::HoldLastFrame);
        layer_effects.push(FilterStep::Trim {
            start: None,
            end: Some(body + handle.as_secs_f64()),
        });
    }
    if clip.offset > Duration::ZERO {
        layer_effects.push(FilterStep::OffsetPts {
            // Snapped to a whole frame at the timeline rate. A layer cannot show a frame
            // part way through an output slot, so an offset between two of them leaves
            // the composition one slot longer than the layer can fill and that slot
            // renders as background (#1862). Snapping here makes the grid alignment a
            // property of what is emitted rather than something the composition's length
            // has to predict.
            //
            // A sub-frame offset does move, to the nearest slot: it has to land on one,
            // and the two export routes did not previously agree on which. Measured at
            // 30 fps, an offset of 1.01667s showed from slot 30 at 2x and from slot 31 at
            // unity; both now show from 31, the nearest. The shift is at most half a
            // frame and it is what "on a frame boundary" means for a position between
            // two of them. Audio keeps its own quantisation (`adelay` takes whole
            // milliseconds), so the two stay within the frame they always shared.
            seconds: snap_to_frame(clip.offset.as_secs_f64(), frame_rate),
        });
    }
    // Straight colour and square pixels before anything that sizes or places the
    // picture.
    layer_effects.extend(picture_head_steps(clip, display_size));
    // Per-frame scale/rotation: when the model animates them, splice self-animating
    // steps here — after the temporal placement (`Trim`/`ResetPts`/`Speed`/`OffsetPts`),
    // so the `t`-expression sees timeline time — and neutralize the static layer
    // transform below to avoid double-application.
    let transform = video_transform(clip, automation);
    let (geometry, scale_x, scale_y, rotation) =
        animated_geometry(&transform, canvas_width, canvas_height);
    layer_effects.extend(geometry);
    // Frame the source to the project canvas (cover/contain/stretch) before the
    // colour/effect chain; `FitMode::None` emits nothing (native size).
    if let Some(step) = fit_step(clip, canvas_width, canvas_height) {
        layer_effects.push(step);
    }
    // Colour-correction (eq) + caller-attached per-clip video effects, shared
    // with the preview path via `Clip::video_effect_chain`.
    layer_effects.extend(clip.video_effect_chain());
    layer_effects.extend(static_scale(&transform));

    // Cross-fade from the preceding clip on this track, emitted as a trailing
    // step (after the layer's other effects, matching the compositor wiring).
    if let Some(kind) = clip.transition {
        match stream_start {
            // A transition clamped away to nothing is a hard cut: emitting `xfade` with
            // a zero duration would ask FFmpeg for a blend with no frames in it.
            Some(_) if transition_dur.is_zero() => {
                log::warn!(
                    "transition rendered as a hard cut (no handle left on the preceding clip) track={track_idx}"
                );
            }
            Some(stream_start) => {
                // `xfade` gives `output = offset + input1_length`, so anchoring the
                // offset at this clip's own authored start keeps the composited stream
                // exactly as long as a hard cut would. The blend is fed by
                // the predecessor's handle, extended above.
                layer_effects.push(FilterStep::XFade {
                    transition: kind,
                    duration: transition_dur.as_secs_f64(),
                    offset: stream_start.max(0.0),
                });
            }
            None => {
                log::warn!(
                    "transition on a track's first clip ignored (no preceding clip to cross-fade from) track={track_idx}"
                );
            }
        }
    }

    // Pure model→primitive source mapping (no FFmpeg translation here). `still` is a
    // fact about the file that only a probe can establish, so the caller resolves it and
    // passes it in, as it does for `proxy`.
    let source = match &clip.source {
        ClipSource::File(path) if still => LayerSource::Still(path.clone()),
        ClipSource::File(path) => LayerSource::File(path.clone()),
        ClipSource::Text(spec) => LayerSource::Text(spec.clone()),
        ClipSource::Solid(color) => LayerSource::Solid(*color),
        // Drawn once to a still at canvas size, which the render writes first (#1906).
        ClipSource::Shape(spec) => {
            LayerSource::Still(crate::shape::still_path(spec, canvas_width, canvas_height))
        }
    };
    let mut layer = VideoLayer::new(source);
    layer.source_range = clip.interpretation.color_range;
    layer.source_matrix = clip.interpretation.color_space;
    layer.proxy = proxy;
    layer.x = transform.x;
    layer.y = transform.y;
    // Neutralized when scale/rotation is animated (the animation lives in
    // `effects` as `ScaleAnimated`/`RotateAnimated`); unchanged when static.
    layer.scale_x = scale_x;
    layer.scale_y = scale_y;
    layer.rotation = rotation;
    layer.opacity = transform.opacity;
    layer.blend_mode = transform.blend_mode;
    layer.composite_op = transform.composite_op;
    layer.effects = layer_effects;
    layer
}

/// Derives the preview [`RealtimeLayerDescriptor`] for one clip.
///
/// Uses the same [`VideoTransform`] as [`video_layer`] (so both paths share one
/// interpretation) and the same canvas [`fit`](Clip::fit) framing step
/// (`canvas_width`/`canvas_height`), but otherwise carries only the per-clip
/// effect chain: the temporal steps (trim/offset/speed) and the cross-fade are
/// omitted because the preview runner realises them from `ScenePlacement` (in/out
/// points, speed, transition).
///
/// The timeline-level `lavfi_overlay` and a clip's generated (Text/Solid) source
/// are not projected here (preview drops them today); closing that is C4d, not this
/// backbone.
pub(crate) fn realtime_descriptor(
    clip: &Clip,
    automation: &TrackAutomation,
    canvas_width: u32,
    canvas_height: u32,
    display_size: Option<(u32, u32)>,
) -> RealtimeLayerDescriptor {
    let transform = video_transform(clip, automation);
    // Per-frame scale/rotation: the same self-animating steps the export path emits.
    // The preview runner stamps each pushed frame with the timeline PTS, so the
    // `t`-expression evaluates at the same time as export. Placed before
    // the fit/colour chain, matching the export layer order.
    let (geometry, scale_x, scale_y, rotation) =
        animated_geometry(&transform, canvas_width, canvas_height);
    // The same head of the picture as the export layer.
    let mut effects: Vec<FilterStep> = picture_head_steps(clip, display_size);
    effects.extend(geometry);
    // Frame to the canvas (same step as the export path) before the colour chain,
    // so preview and export share one framing interpretation.
    if let Some(step) = fit_step(clip, canvas_width, canvas_height) {
        effects.push(step);
    }
    effects.extend(clip.video_effect_chain());
    effects.extend(static_scale(&transform));
    let mut desc = RealtimeLayerDescriptor::default();
    desc.effects = effects;
    desc.opacity = transform.opacity;
    desc.x = transform.x;
    desc.y = transform.y;
    // Neutralized when animated (the animation lives in `effects`); else unchanged.
    desc.scale_x = scale_x;
    desc.scale_y = scale_y;
    desc.rotation = rotation;
    desc.blend_mode = transform.blend_mode;
    desc.composite_op = transform.composite_op;
    desc
}

/// The most corners a ramp's time map is given: enough that the linear pieces track
/// an eased curve far inside a frame, few enough that the `setpts` expression stays
/// short to evaluate per frame.
const MAX_RETIME_PIECES: usize = 256;

/// A ramped clip's video time map, from source seconds after its in-point to
/// timeline seconds after its start (#1874). `None` without a speed curve.
fn retime_points(clip: &Clip) -> Option<Vec<(f64, f64)>> {
    let map = clip.rate_map()?;
    // Without an out-point the source span is unknown here; mapping up to the last
    // keyframe covers the curve, and past it the map keeps the curve's final rate.
    let span = clip.duration().map_or_else(
        || {
            let last = clip.speed_track.as_ref()?.keyframes().last()?.timestamp;
            Some(map.source_at(last.as_secs_f64()))
        },
        |d| Some(d.as_secs_f64()),
    )?;
    Some(map.retime_points(span, MAX_RETIME_PIECES))
}

/// A ramped clip's audio tempo over the mix's output time: the curve's rate times
/// the reinterpretation factor, moved to the clip's offset (#1874).
fn tempo_track(clip: &Clip) -> Option<AnimationTrack<f64>> {
    const PIECES: u32 = 32;
    let track = clip.speed_track.as_ref().filter(|t| !t.is_empty())?;
    let factor = clip.interpretation.frame_rate.map_or(1.0, |o| o.factor());
    // Baked into dense linear pieces, each clamped to the range `atempo` is safe in.
    // The render refuses a curve that leaves it (`check_speed_ramp`), but what reaches
    // the filter is bounded here whatever the check misses: linear interpolation
    // between two values in range stays in range, which an eased segment between
    // clamped keyframes does not, and the samples are read through `value_at`, the
    // reading the render itself makes, so an unordered track cannot differ.
    let tempo = |t: Duration| {
        let v = track.value_at(t) * factor;
        if v.is_finite() {
            v.clamp(0.5, 2.0)
        } else {
            1.0
        }
    };
    let mut times: Vec<Duration> = track.keyframes().iter().map(|kf| kf.timestamp).collect();
    times.sort();
    times.dedup();
    let mut baked = vec![Duration::ZERO];
    for pair in times.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        baked.extend((0..PIECES).map(|k| {
            a + b
                .saturating_sub(a)
                .mul_f64(f64::from(k) / f64::from(PIECES))
        }));
        // The value just before a keyframe, so a held step stays a step.
        baked.push(b.saturating_sub(Duration::from_nanos(1)));
    }
    baked.extend(times.last());
    baked.sort();
    baked.dedup();
    let scaled = baked.into_iter().fold(AnimationTrack::new(), |t, at| {
        t.push(Keyframe::new(at, tempo(at), ff_filter::Easing::Linear))
    });
    Some(crate::preset::moved(&scaled, clip.offset, true))
}

/// The 3-way-merged audio volume (dB): a per-clip volume track wins, then a static
/// non-zero `volume_db`, then the track-level `volume` automation. This is
/// the single interpretation the export [`audio_track`] and the preview audio
/// projection ([`Timeline::to_scene`](crate::Timeline::to_scene)) share.
#[allow(clippy::float_cmp)]
pub(crate) fn audio_volume(clip: &Clip, automation: &TrackAutomation) -> AnimatedValue<f64> {
    match &clip.volume_track {
        Some(track) => AnimatedValue::Track(track.clone()),
        None if clip.volume_db != 0.0 => AnimatedValue::Static(clip.volume_db),
        None => track_anim(automation.volume.as_ref(), 0.0),
    }
}

/// The 3-way-merged audio pan (`-1.0` left .. `+1.0` right): a non-zero static
/// `Clip.pan` wins, then the track-level `pan` automation, else center (`0.0`).
/// Mirrors [`audio_volume`] and is shared by the export [`audio_track`] and the
/// preview projection ([`Timeline::to_scene`](crate::Timeline::to_scene)) so they
/// cannot diverge.
#[allow(clippy::float_cmp)]
pub(crate) fn audio_pan(clip: &Clip, automation: &TrackAutomation) -> AnimatedValue<f64> {
    if clip.pan != 0.0 {
        AnimatedValue::Static(clip.pan)
    } else {
        track_anim(automation.pan.as_ref(), 0.0)
    }
}

/// The per-clip pitch (semitones): a set `pitch_track` evaluated at its `t=0`
/// value, else the static `Clip.pitch`. Per-sample pitch automation is a deferred
/// primitive capability. Shared by the export [`audio_track`] and
/// the preview projection ([`Timeline::to_scene`](crate::Timeline::to_scene)) so
/// they cannot diverge.
pub(crate) fn audio_pitch(clip: &Clip) -> f64 {
    let Some(track) = clip.pitch_track.as_ref() else {
        return clip.pitch;
    };
    let value = track.value_at(Duration::ZERO);

    // Static evaluation is the contract, but a caller who wrote a
    // track that moves has no way to tell it was reduced to its first value:
    // the render succeeds and the audio is whatever `t=0` asked for, which for a
    // track starting at 0 is no shift at all (#1817). Say it once per clip here,
    // where the model is turned into primitive steps, not per sample.
    let keyframes = track.keyframes();
    if keyframes.len() > 1
        && keyframes
            .iter()
            .any(|k| (k.value - value).abs() > f64::EPSILON)
    {
        log::warn!(
            "pitch track static-evaluated at t=0, per-sample pitch automation is \
             a deferred primitive capability source={source} \
             value={value} keyframes={n}",
            source = clip
                .source_path()
                .unwrap_or(Path::new("<generated>"))
                .display(),
            n = keyframes.len(),
        );
    }
    value
}

/// Derives the export [`AudioTrack`] for one clip.
///
/// `fade_out_eff_dur` is the caller-resolved effective clip duration, used only
/// to compute the fade-out start offset (`None` = could not be determined).
pub(crate) fn audio_track(
    clip: &Clip,
    automation: &TrackAutomation,
    fade_out_eff_dur: Option<Duration>,
) -> AudioTrack {
    let volume = audio_volume(clip, automation);
    // Generated (Text/Solid) clips carry no audio and are skipped by the render's
    // audio loop before reaching here, so a File source is expected; the fallback
    // to an empty path is defensive only.
    let source_path = clip
        .source_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();

    // Timeline trim + placement first, then speed/fade/effect steps, matching
    // the mixer node order (atrim → asetpts=PTS-STARTPTS → adelay).
    let mut effects: Vec<FilterStep> = Vec::new();
    // Routed first, so every later step and the mix see the two chosen channels
    // (#2004). The render has already refused a channel the file does not have.
    if let Some(route) = clip.interpretation.channels {
        effects.push(FilterStep::RouteChannels {
            left: route.left,
            right: route.right,
        });
    }
    if clip.in_point.is_some() || clip.out_point.is_some() {
        effects.push(FilterStep::ATrim {
            start: clip.in_point.map(|d| d.as_secs_f64()),
            end: clip.out_point.map(|d| d.as_secs_f64()),
        });
        effects.push(FilterStep::AResetPts);
    }
    let rate = clip.playback_rate();
    if let Some(track) = tempo_track(clip) {
        effects.push(FilterStep::TempoRamp { track });
    } else if (rate - 1.0).abs() > 1e-9 {
        effects.push(FilterStep::Speed { factor: rate });
    }
    // Placed after the retime for the reason `video_layer` gives: `adelay` prepends
    // silence, and an `atempo` chain ahead of it would compress that silence along
    // with the content, starting the clip at `offset / speed` (#1804). The two domains
    // move together because they were wrong together: A/V stayed in sync only because
    // both were scaled by the same factor.
    if clip.offset > Duration::ZERO {
        // Full precision, as `ATrim` above already uses: `as_millis()` truncated to a
        // whole millisecond, which at 48 kHz pulled every clip up to 47 samples toward
        // the start of the timeline (#1915). The graph builder turns this into a sample
        // index, so what is lost here cannot be recovered later.
        let ms = clip.offset.as_secs_f64() * 1000.0;
        effects.push(FilterStep::AudioDelay { ms });
    }
    // Per-clip pitch shift (semitones), via the shared `audio_pitch` so export and
    // preview cannot diverge on the value.
    let pitch = audio_pitch(clip);
    if pitch.abs() > 1e-9 {
        #[allow(clippy::cast_possible_truncation)]
        effects.push(FilterStep::PitchShift {
            semitones: pitch as f32,
            // The model does not yet select a pitch backend; export uses the
            // always-available signal path.
            algo: PitchAlgo::Signal,
        });
    }
    if clip.fade_in > Duration::ZERO {
        effects.push(FilterStep::AFadeIn {
            start: 0.0,
            duration: clip.fade_in.as_secs_f64(),
        });
    }
    if clip.fade_out > Duration::ZERO {
        match fade_out_eff_dur {
            Some(dur) if dur > clip.fade_out => {
                // saturating_sub is safe: the guard ensures dur > fade_out.
                let start = dur.saturating_sub(clip.fade_out).as_secs_f64();
                effects.push(FilterStep::AFadeOut {
                    start,
                    duration: clip.fade_out.as_secs_f64(),
                });
            }
            Some(_) => {
                log::warn!(
                    "fade_out ({:.3}s) >= clip duration — skipping fade_out for {}",
                    clip.fade_out.as_secs_f64(),
                    source_path.display(),
                );
            }
            None => {
                log::warn!(
                    "cannot determine clip duration — skipping fade_out for {}",
                    source_path.display(),
                );
            }
        }
    }
    // The clip's typed audio effects run last, in list order (#1712).
    effects.extend(clip.audio_effect_chain());

    let mut track = AudioTrack::new(source_path, 48_000, ChannelLayout::Stereo);
    track.volume = volume;
    track.pan = audio_pan(clip, automation);
    track.effects = effects;
    track
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ff_filter::{Easing, Keyframe, XfadeTransition};
    use ff_format::Rational;

    use super::*;

    /// The factors of the layer's `ScaleBy` step, if it has one.
    fn scale_by(effects: &[FilterStep]) -> Option<(f64, f64)> {
        effects.iter().find_map(|s| match s {
            FilterStep::ScaleBy { x, y } => Some((*x, *y)),
            _ => None,
        })
    }

    fn no_anim() -> TrackAutomation {
        TrackAutomation::default()
    }

    /// The placement rule is exact at the broadcast rate, against figures worked out by
    /// hand rather than by running the same float arithmetic the code runs.
    ///
    /// This is #1947's second criterion. The positions are in [`NTSC_POSITIONS`]; each is
    /// `frame * 1001 / 30000` seconds as an exact fraction, truncated to the nanoseconds a
    /// `Duration` holds.
    #[test]
    fn offset_frames_should_be_exact_at_the_broadcast_rate() {
        let rate = ff_format::Rational::new(30000, 1001);
        for &(frame, nanos) in NTSC_POSITIONS {
            let seconds = Duration::from_nanos(nanos).as_secs_f64();
            let got = offset_frames(seconds, rate.as_f64()).expect("a usable rate");
            assert!(
                (got - frame as f64).abs() < f64::EPSILON,
                "frame {frame} is at {nanos} ns, but offset_frames read it as {got}"
            );
        }
    }

    /// And truncating there would not be, which is why the rule rounds. Flooring the same
    /// positions misreads the ones whose nanosecond count was truncated downward.
    #[test]
    fn truncating_instead_of_rounding_should_misread_a_broadcast_position() {
        let rate = ff_format::Rational::new(30000, 1001).as_f64();
        let misread = NTSC_POSITIONS
            .iter()
            .filter(|&&(frame, nanos)| {
                let seconds = Duration::from_nanos(nanos).as_secs_f64();
                (seconds * rate) as u64 != frame
            })
            .count();
        assert!(
            misread > 0,
            "if flooring read every hand-computed position correctly, the rounding in              offset_frames would be arbitrary rather than required"
        );
    }

    #[test]
    fn video_layer_file_clip_should_map_to_file_source() {
        let clip = Clip::new("a.mp4");
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        match layer.source {
            LayerSource::File(path) => assert_eq!(path.to_str(), Some("a.mp4")),
            other => panic!("expected File source, got {other:?}"),
        }
    }

    #[test]
    fn video_layer_text_clip_should_map_to_text_source() {
        use ff_format::TextSpec;
        let clip = Clip::text(TextSpec::new("title"));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        match layer.source {
            LayerSource::Text(spec) => assert_eq!(spec.text, "title"),
            other => panic!("expected Text source, got {other:?}"),
        }
    }

    #[test]
    fn video_layer_solid_clip_should_map_to_solid_source() {
        use ff_format::Color;
        let clip = Clip::solid(Color::rgb(1, 2, 3));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        match layer.source {
            LayerSource::Solid(color) => assert_eq!(color, Color::rgb(1, 2, 3)),
            other => panic!("expected Solid source, got {other:?}"),
        }
    }

    #[test]
    fn picture_head_steps_should_add_nothing_unless_alpha_is_premultiplied() {
        // Mutation: unpremultiplying for any alpha mode that is set divides a clip
        // marked straight.
        for alpha in [
            None,
            Some(ff_format::AlphaMode::Straight),
            Some(ff_format::AlphaMode::Unknown),
        ] {
            let mut clip = Clip::new("a.mov");
            clip.interpretation.alpha_mode = alpha;
            assert!(picture_head_steps(&clip, None).is_empty(), "{alpha:?}");
        }
    }

    #[test]
    fn picture_head_steps_should_unpremultiply_before_squaring_pixels() {
        let mut clip = Clip::new("a.mov");
        clip.interpretation.alpha_mode = Some(ff_format::AlphaMode::Premultiplied);
        let steps = picture_head_steps(&clip, Some((1024, 576)));
        assert!(
            matches!(
                steps.as_slice(),
                [
                    FilterStep::Unpremultiply,
                    FilterStep::Scale { width: 1024, .. }
                ]
            ),
            "{steps:?}"
        );
    }

    #[test]
    fn video_layer_trim_should_lead_with_trim_and_count_from_the_in_point() {
        let clip = Clip::new("a.mp4").trim(Duration::from_secs(1), Duration::from_secs(3));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(
            layer.effects[0],
            FilterStep::Trim {
                start: Some(s),
                end: Some(e)
            } if (s - 1.0).abs() < 1e-9 && (e - 3.0).abs() < 1e-9
        ));
        assert!(matches!(
            layer.effects[1],
            FilterStep::FromInPoint { seconds } if (seconds - 1.0).abs() < 1e-9
        ));
    }

    #[test]
    fn video_layer_offset_should_emit_offsetpts() {
        let clip = Clip::new("a.mp4").offset(Duration::from_secs(2));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(layer.effects.iter().any(
            |s| matches!(s, FilterStep::OffsetPts { seconds } if (seconds - 2.0).abs() < 1e-9)
        ));
    }

    #[test]
    fn video_layer_speed_should_emit_speed() {
        let clip = Clip::new("a.mp4").with_speed(2.0);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(
            layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::Speed { factor } if (factor - 2.0).abs() < 1e-9))
        );
    }

    #[test]
    fn video_layer_transition_with_prev_end_should_emit_xfade() {
        let clip =
            Clip::new("b.mp4").with_transition(XfadeTransition::Fade, Duration::from_millis(500));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement {
                stream_start: Some(4.0),
                transition: Duration::from_millis(500),
                handle: Duration::ZERO,
                display_size: None,
                source_rate: None,
            },
            None,
            false,
        );
        // The offset is this clip's own authored start on the stream, unshifted: the
        // transition preserves the timeline length.
        assert!(layer.effects.iter().any(|s| matches!(
            s,
            FilterStep::XFade { duration, offset, .. }
                if (duration - 0.5).abs() < 1e-9 && (offset - 4.0).abs() < 1e-9
        )));
    }

    #[test]
    fn video_layer_transition_on_first_clip_should_emit_no_xfade() {
        let clip =
            Clip::new("a.mp4").with_transition(XfadeTransition::Fade, Duration::from_millis(500));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(
            !layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::XFade { .. }))
        );
    }

    #[test]
    fn video_layer_animated_scale_should_emit_scale_animated_and_neutralize() {
        let track = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear))
            .push(Keyframe::new(Duration::from_secs(2), 1.5, Easing::Linear));
        let clip = Clip::new("a.mp4").with_scale_track(track);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );

        // The static layer transform is neutralized so the compositor's static scale
        // node is skipped (no double-application).
        assert!(matches!(layer.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        assert!(matches!(layer.scale_y, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));

        // The animation is carried as a self-animating ScaleAnimated with the factor
        // track converted to pixels (factor × canvas).
        let sa = layer
            .effects
            .iter()
            .find(|s| matches!(s, FilterStep::ScaleAnimated { .. }));
        let Some(FilterStep::ScaleAnimated { width, height, .. }) = sa else {
            panic!(
                "animated scale must emit ScaleAnimated, got {:?}",
                layer.effects
            );
        };
        assert!((width.value_at(Duration::ZERO) - 960.0).abs() < 1e-6); // 0.5 × 1920
        assert!((height.value_at(Duration::ZERO) - 540.0).abs() < 1e-6); // 0.5 × 1080
        assert!((width.value_at(Duration::from_secs(2)) - 2880.0).abs() < 1e-6); // 1.5 × 1920
    }

    #[test]
    fn video_layer_animated_rotation_should_emit_rotate_animated_and_neutralize() {
        let track = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 0.0, Easing::Linear))
            .push(Keyframe::new(Duration::from_secs(1), 90.0, Easing::Linear));
        let clip = Clip::new("a.mp4").with_rotation_track(track);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );

        assert!(matches!(layer.rotation, AnimatedValue::Static(v) if v.abs() < 1e-9));
        let ra = layer
            .effects
            .iter()
            .find(|s| matches!(s, FilterStep::RotateAnimated { .. }));
        let Some(FilterStep::RotateAnimated { angle, .. }) = ra else {
            panic!(
                "animated rotation must emit RotateAnimated, got {:?}",
                layer.effects
            );
        };
        // Degrees pass through unchanged (the compositor's rotate node converts).
        assert!((angle.value_at(Duration::from_secs(1)) - 90.0).abs() < 1e-6);
    }

    #[test]
    fn video_layer_static_scale_should_stay_on_the_layer() {
        // AC2: a non-animated scale must NOT be routed through ScaleAnimated and must
        // stay on the layer scalar, so the static render is unchanged.
        let clip = Clip::new("a.mp4").with_scale(0.5);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(
            !layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::ScaleAnimated { .. }))
        );
        assert_eq!(
            scale_by(&layer.effects),
            Some((0.5, 0.5)),
            "the static scale is a step"
        );
        assert!(matches!(layer.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
    }

    #[test]
    fn realtime_descriptor_animated_scale_should_emit_scale_animated() {
        // The preview path emits the same self-animating step as export (parity).
        let track = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear))
            .push(Keyframe::new(Duration::from_secs(2), 1.0, Easing::Linear));
        let clip = Clip::new("a.mp4").with_scale_track(track);
        let desc = realtime_descriptor(&clip, &no_anim(), 1280, 720, None);
        assert!(matches!(desc.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        assert!(
            desc.effects
                .iter()
                .any(|s| matches!(s, FilterStep::ScaleAnimated { .. }))
        );
    }

    #[test]
    fn video_layer_opacity_track_should_win_over_static() {
        let mut clip = Clip::new("a.mp4").with_opacity(0.5);
        clip.opacity_track =
            Some(AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.0, Easing::Linear)));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(layer.opacity, AnimatedValue::Track(_)));
    }

    #[test]
    fn video_layer_static_opacity_should_be_animatedvalue_static() {
        let clip = Clip::new("a.mp4").with_opacity(0.5);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(layer.opacity, AnimatedValue::Static(v) if (v - 0.5).abs() < 1e-9));
    }

    #[test]
    fn video_layer_neutral_opacity_should_fall_back_to_track_animation() {
        let automation = TrackAutomation {
            opacity: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                1.0,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp4"); // opacity defaults to 1.0 (neutral)
        let layer = video_layer(
            &clip,
            0,
            &automation,
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(layer.opacity, AnimatedValue::Track(_)));
    }

    #[test]
    fn video_layer_should_pass_through_blend_and_composite() {
        use ff_filter::{BlendMode, CompositeOp};
        let mut clip = Clip::new("a.mp4");
        clip.blend_mode = BlendMode::Multiply;
        clip.composite_op = CompositeOp::Under;
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(layer.blend_mode, BlendMode::Multiply));
        assert!(matches!(layer.composite_op, CompositeOp::Under));
    }

    #[test]
    fn video_layer_should_extend_the_trim_by_the_handle() {
        // The handle widens the trim so the *next* clip's transition has frames to blend
        // against. Nothing else about the clip moves.
        let clip = Clip::new("a.mp4").trim(Duration::from_secs(1), Duration::from_secs(3));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement {
                stream_start: None,
                transition: Duration::ZERO,
                handle: Duration::from_millis(500),
                display_size: None,
                source_rate: None,
            },
            None,
            false,
        );
        assert!(
            layer.effects.iter().any(|s| matches!(
                s,
                FilterStep::Trim { start: Some(a), end: Some(b) }
                    if (a - 1.0).abs() < 1e-9 && (b - 3.5).abs() < 1e-9
            )),
            "the trim must run 0.5 s past the out-point: {:?}",
            layer.effects.first()
        );
    }

    #[test]
    fn video_layer_should_convert_the_handle_to_source_time_at_a_non_unity_speed() {
        // The trim is emitted *before* `Speed`, so it reads source seconds while the
        // handle is a timeline span. At speed 2.0 a 0.5 s blend needs a second of
        // source; treating the two as the same unit would hand the transition half the
        // frames it asked for, and every other test here runs at speed 1.0 where the
        // mistake is invisible.
        let clip = Clip::new("a.mp4")
            .trim(Duration::from_secs(1), Duration::from_secs(3))
            .with_speed(2.0);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement {
                stream_start: None,
                transition: Duration::ZERO,
                handle: Duration::from_millis(500),
                display_size: None,
                source_rate: None,
            },
            None,
            false,
        );
        assert!(
            layer.effects.iter().any(|s| matches!(
                s,
                FilterStep::Trim { end: Some(b), .. } if (b - 4.0).abs() < 1e-9
            )),
            "0.5 s of blend at speed 2.0 is 1.0 s of source: {:?}",
            layer.effects.first()
        );
    }

    /// The placement sits after the retime, not before it: `setpts=PTS/factor` scales
    /// every timestamp upstream of itself, so an offset emitted first would be scaled
    /// with the content (#1804).
    #[test]
    fn video_layer_should_order_trim_speed_offset_chain_xfade() {
        let mut clip = Clip::new("a.mp4")
            .trim(Duration::from_secs(1), Duration::from_secs(5))
            .offset(Duration::from_secs(2))
            .with_speed(2.0)
            .with_transition(XfadeTransition::Fade, Duration::from_millis(500));
        // A non-neutral color-correct effect makes `video_effect_chain` emit a trailing Eq step.
        clip = clip.with_color_correction(0.5, 1.0, 1.0);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement {
                stream_start: Some(10.0),
                transition: Duration::from_millis(500),
                handle: Duration::ZERO,
                display_size: None,
                source_rate: None,
            },
            None,
            false,
        );
        let e = &layer.effects;
        assert!(matches!(e[0], FilterStep::Trim { .. }));
        assert!(matches!(e[1], FilterStep::FromInPoint { .. }));
        // The last frame is padded before the retime, which would otherwise leave it
        // zero-length at the file's end (#1989).
        assert!(matches!(e[2], FilterStep::PadLastFrame));
        assert!(matches!(e[3], FilterStep::Speed { .. }));
        // The slot cap (#1972) sits between the retime and the placement: after the
        // retime so it counts composited time, before the offset so it counts from 0.
        assert!(matches!(e[4], FilterStep::HoldLastFrame));
        assert!(matches!(
            e[5],
            FilterStep::Trim {
                start: None,
                end: Some(_)
            }
        ));
        assert!(matches!(e[6], FilterStep::OffsetPts { .. }));
        assert!(matches!(e[7], FilterStep::Eq { .. }));
        assert!(matches!(e[8], FilterStep::XFade { .. }));
    }

    #[test]
    fn video_layer_fit_none_should_emit_no_framing_step() {
        let clip = Clip::new("a.mp4"); // fit defaults to None
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(!layer.effects.iter().any(|s| matches!(
            s,
            FilterStep::FillToAspect { .. }
                | FilterStep::FitToAspect { .. }
                | FilterStep::Scale { .. }
        )));
    }

    #[test]
    fn video_layer_fit_fill_should_emit_fill_to_aspect() {
        let clip = Clip::new("a.mp4").with_fit(FitMode::Fill);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(layer.effects.iter().any(|s| matches!(
            s,
            FilterStep::FillToAspect {
                width: 1920,
                height: 1080
            }
        )));
    }

    #[test]
    fn video_layer_fit_fit_should_emit_fit_to_aspect_black() {
        let clip = Clip::new("a.mp4").with_fit(FitMode::Fit);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(layer.effects.iter().any(|s| matches!(
            s,
            FilterStep::FitToAspect { width: 1920, height: 1080, color } if color == "black"
        )));
    }

    #[test]
    fn video_layer_fit_stretch_should_emit_scale_to_canvas() {
        let clip = Clip::new("a.mp4").with_fit(FitMode::Stretch);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(layer.effects.iter().any(|s| matches!(
            s,
            FilterStep::Scale {
                width: 1920,
                height: 1080,
                algorithm: ScaleAlgorithm::Bilinear
            }
        )));
    }

    #[test]
    fn video_layer_fit_should_sit_after_speed_and_before_effect_chain() {
        let clip = Clip::new("a.mp4")
            .with_speed(2.0)
            .with_fit(FitMode::Fill)
            .with_color_correction(0.5, 1.0, 1.0); // trailing Eq via `video_effect_chain`
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        let e = &layer.effects;
        assert!(matches!(e[0], FilterStep::PadLastFrame));
        assert!(matches!(e[1], FilterStep::Speed { .. }));
        assert!(matches!(e[2], FilterStep::FillToAspect { .. }));
        assert!(matches!(e[3], FilterStep::Eq { .. }));
    }

    #[test]
    fn realtime_descriptor_fit_fill_should_share_step_with_export() {
        // export == preview parity: both emit the same framing step.
        let clip = Clip::new("a.mp4").with_fit(FitMode::Fill);
        let d = realtime_descriptor(&clip, &no_anim(), 1920, 1080, None);
        assert!(matches!(
            d.effects.first(),
            Some(FilterStep::FillToAspect {
                width: 1920,
                height: 1080
            })
        ));
    }

    #[test]
    fn realtime_descriptor_fit_none_should_emit_no_framing_step() {
        let clip = Clip::new("a.mp4"); // fit defaults to None
        let d = realtime_descriptor(&clip, &no_anim(), 1920, 1080, None);
        assert!(!d.effects.iter().any(|s| matches!(
            s,
            FilterStep::FillToAspect { .. }
                | FilterStep::FitToAspect { .. }
                | FilterStep::Scale { .. }
        )));
    }

    #[test]
    fn fit_step_should_be_skipped_when_canvas_is_zero() {
        // The canvas-less `Clip::realtime_layer_descriptor` passes 0×0.
        let clip = Clip::new("a.mp4").with_fit(FitMode::Fill);
        let d = realtime_descriptor(&clip, &no_anim(), 0, 0, None);
        assert!(
            !d.effects
                .iter()
                .any(|s| matches!(s, FilterStep::FillToAspect { .. }))
        );
    }

    #[test]
    fn audio_track_volume_track_should_win() {
        let mut clip = Clip::new("a.mp3").volume(-6.0);
        clip.volume_track =
            Some(AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.0, Easing::Linear)));
        let track = audio_track(&clip, &no_anim(), None);
        assert!(matches!(track.volume, AnimatedValue::Track(_)));
    }

    #[test]
    fn audio_track_static_volume_db_should_be_static() {
        let clip = Clip::new("a.mp3").volume(-6.0);
        let track = audio_track(&clip, &no_anim(), None);
        assert!(matches!(track.volume, AnimatedValue::Static(v) if (v + 6.0).abs() < 1e-9));
    }

    /// The audio twin of `video_layer_should_order_trim_speed_offset_chain_xfade`:
    /// `adelay` sits after the `atempo` chain, because an `atempo` ahead of it would
    /// compress the silence it prepends and start the clip at `offset / speed` (#1804).
    #[test]
    fn audio_track_should_order_trim_speed_delay_fades_effects() {
        let clip = Clip::new("a.mp3")
            .trim(Duration::from_secs(1), Duration::from_secs(5))
            .offset(Duration::from_millis(500))
            .with_speed(2.0)
            .with_fade_in(Duration::from_millis(200))
            .with_fade_out(Duration::from_millis(300));
        let track = audio_track(&clip, &no_anim(), Some(Duration::from_secs(4)));
        let kinds: Vec<&FilterStep> = track.effects.iter().collect();
        assert!(matches!(kinds[0], FilterStep::ATrim { .. }));
        assert!(matches!(kinds[1], FilterStep::AResetPts));
        assert!(matches!(kinds[2], FilterStep::Speed { .. }));
        assert!(matches!(kinds[3], FilterStep::AudioDelay { .. }));
        assert!(matches!(kinds[4], FilterStep::AFadeIn { .. }));
        assert!(matches!(kinds[5], FilterStep::AFadeOut { .. }));
    }

    /// The offset is a position on the timeline, so its sub-millisecond part has to
    /// reach the graph builder: `as_millis()` truncated it, which at 48 kHz moved
    /// every clip up to 47 samples toward the start (#1915). The builder converts
    /// this to a sample index, so precision lost here is lost for good.
    #[test]
    fn audio_delay_should_keep_a_sub_millisecond_offset() {
        let clip = Clip::new("a.mp3").offset(Duration::from_nanos(1_234_567));
        let track = audio_track(&clip, &no_anim(), None);
        let delay = track
            .effects
            .iter()
            .find_map(|s| match s {
                FilterStep::AudioDelay { ms } => Some(*ms),
                _ => None,
            })
            .expect("an offset clip carries an AudioDelay");
        assert!(
            (delay - 1.234_567).abs() < 1e-9,
            "the offset must survive as fractional milliseconds, got {delay}"
        );
    }

    #[test]
    fn audio_track_fade_out_should_skip_when_duration_not_greater() {
        let clip = Clip::new("a.mp3").with_fade_out(Duration::from_secs(5));
        // eff_dur (3s) <= fade_out (5s) -> skipped
        let track = audio_track(&clip, &no_anim(), Some(Duration::from_secs(3)));
        assert!(
            !track
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::AFadeOut { .. }))
        );
    }

    #[test]
    fn audio_track_pan_should_come_from_track_animation() {
        let automation = TrackAutomation {
            pan: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                0.5,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp3");
        let track = audio_track(&clip, &automation, None);
        assert!(matches!(track.pan, AnimatedValue::Track(_)));
    }

    #[test]
    fn audio_track_static_pitch_should_emit_pitch_shift() {
        let clip = Clip::new("a.mp3").with_pitch(4.0);
        let track = audio_track(&clip, &no_anim(), None);
        assert!(track.effects.iter().any(|s| matches!(
            s,
            FilterStep::PitchShift { semitones, .. } if (semitones - 4.0).abs() < 1e-6
        )));
    }

    /// A track that moves is still reduced to its `t=0` value. That is the
    /// contract, not an oversight: a primitive may static-evaluate any track it
    /// does not yet animate, and per-sample pitch is deferred follow-up work.
    /// `audio_pitch` warns when it does this so the reduction is visible (#1817),
    /// but the value is unchanged.
    #[test]
    fn audio_track_varying_pitch_track_should_still_static_evaluate_at_t0() {
        let clip = Clip::new("a.mp3").with_pitch_track(
            AnimationTrack::new()
                .push(Keyframe::new(Duration::ZERO, 3.0, Easing::Linear))
                .push(Keyframe::new(Duration::from_secs(2), 12.0, Easing::Linear)),
        );
        let track = audio_track(&clip, &no_anim(), None);
        assert!(
            track.effects.iter().any(|s| matches!(
                s,
                FilterStep::PitchShift { semitones, .. } if (semitones - 3.0).abs() < 1e-6
            )),
            "the step must carry the t=0 value (3.0), not the final or an averaged one"
        );
    }

    #[test]
    fn audio_track_pitch_track_should_emit_pitch_shift_at_t0() {
        // A per-clip pitch track wins over the static pitch and renders at its
        // `t=0` value (per-sample automation is deferred).
        let clip = Clip::new("a.mp3").with_pitch(1.0).with_pitch_track(
            AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 5.0, Easing::Linear)),
        );
        let track = audio_track(&clip, &no_anim(), None);
        assert!(track.effects.iter().any(|s| matches!(
            s,
            FilterStep::PitchShift { semitones, .. } if (semitones - 5.0).abs() < 1e-6
        )));
    }

    #[test]
    fn audio_track_zero_pitch_should_emit_no_pitch_shift() {
        let clip = Clip::new("a.mp3"); // pitch defaults to 0.0
        let track = audio_track(&clip, &no_anim(), None);
        assert!(
            !track
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::PitchShift { .. }))
        );
    }

    #[test]
    fn audio_volume_should_fall_back_to_timeline_animation() {
        let automation = TrackAutomation {
            volume: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                -3.0,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp3"); // neutral volume_db, no volume_track
        assert!(matches!(
            audio_volume(&clip, &automation),
            AnimatedValue::Track(_)
        ));
    }

    #[test]
    fn audio_volume_static_should_win_over_timeline() {
        let automation = TrackAutomation {
            volume: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                -3.0,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp3").volume(-6.0);
        assert!(matches!(
            audio_volume(&clip, &automation),
            AnimatedValue::Static(x) if (x + 6.0).abs() < 1e-9
        ));
    }

    #[test]
    fn audio_pan_should_prefer_static_clip_pan() {
        // A non-zero static clip pan wins over the track-level pan animation.
        let automation = TrackAutomation {
            pan: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                -0.5,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp3").pan(0.8);
        assert!(matches!(
            audio_pan(&clip, &automation),
            AnimatedValue::Static(x) if (x - 0.8).abs() < 1e-9
        ));
    }

    #[test]
    fn audio_pan_should_fall_back_to_track_animation() {
        let automation = TrackAutomation {
            pan: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                0.5,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp3"); // center pan, no clip pan
        assert!(matches!(
            audio_pan(&clip, &automation),
            AnimatedValue::Track(_)
        ));
    }

    #[test]
    fn audio_track_should_apply_clip_pan() {
        // A clip pan reaches the mixer struct's `pan` field (previously discarded).
        let clip = Clip::new("a.mp3").pan(0.8);
        let track = audio_track(&clip, &no_anim(), None);
        assert!(matches!(
            track.pan,
            AnimatedValue::Static(x) if (x - 0.8).abs() < 1e-9
        ));
    }

    #[test]
    fn realtime_descriptor_should_carry_no_temporal_or_xfade_steps() {
        // The preview runner realises trim/offset/speed/xfade from `ScenePlacement`;
        // the descriptor must carry only the per-clip effect chain.
        let clip = Clip::new("a.mp4")
            .trim(Duration::from_secs(1), Duration::from_secs(3))
            .offset(Duration::from_secs(2))
            .with_speed(2.0)
            .with_transition(XfadeTransition::Fade, Duration::from_millis(500));
        let d = realtime_descriptor(&clip, &no_anim(), 1920, 1080, None);
        assert!(!d.effects.iter().any(|s| matches!(
            s,
            FilterStep::Trim { .. }
                | FilterStep::ResetPts
                | FilterStep::OffsetPts { .. }
                | FilterStep::Speed { .. }
                | FilterStep::XFade { .. }
        )));
    }

    #[test]
    fn realtime_descriptor_should_carry_effect_chain() {
        let clip = Clip::new("a.mp4").with_color_correction(0.5, 1.0, 1.0); // forces an Eq step in `video_effect_chain`
        let d = realtime_descriptor(&clip, &no_anim(), 1920, 1080, None);
        assert!(d.effects.iter().any(|s| matches!(s, FilterStep::Eq { .. })));
    }

    #[test]
    fn realtime_descriptor_should_pick_up_timeline_scale_and_rotation() {
        let automation = TrackAutomation {
            scale_x: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                0.5,
                Easing::Linear,
            ))),
            rotation: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                90.0,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp4");
        let d = realtime_descriptor(&clip, &automation, 1920, 1080, None);
        // Timeline scale/rotation animations are carried as self-animating steps and
        // the scalars neutralize, same as the export path.
        assert!(matches!(d.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        assert!(matches!(d.scale_y, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        assert!(matches!(d.rotation, AnimatedValue::Static(v) if v.abs() < 1e-9));
        assert!(
            d.effects
                .iter()
                .any(|s| matches!(s, FilterStep::ScaleAnimated { .. }))
        );
        assert!(
            d.effects
                .iter()
                .any(|s| matches!(s, FilterStep::RotateAnimated { .. }))
        );
    }

    #[test]
    fn realtime_descriptor_opacity_should_fall_back_to_timeline_animation() {
        // A neutral per-clip opacity (1.0) falls through to the track automation.
        let automation = TrackAutomation {
            opacity: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                1.0,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp4");
        let d = realtime_descriptor(&clip, &automation, 1920, 1080, None);
        assert!(matches!(d.opacity, AnimatedValue::Track(_)));
    }

    #[test]
    fn realtime_descriptor_static_opacity_should_win_over_timeline() {
        // A per-clip static non-neutral opacity wins the 3-way merge.
        let automation = TrackAutomation {
            opacity: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                0.2,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp4").with_opacity(0.5);
        let d = realtime_descriptor(&clip, &automation, 1920, 1080, None);
        assert!(matches!(d.opacity, AnimatedValue::Static(v) if (v - 0.5).abs() < 1e-9));
    }

    #[test]
    fn realtime_descriptor_should_carry_composite_op() {
        let mut clip = Clip::new("a.mp4");
        clip.composite_op = CompositeOp::Under;
        let d = realtime_descriptor(&clip, &no_anim(), 1920, 1080, None);
        assert!(matches!(d.composite_op, CompositeOp::Under));
    }

    #[test]
    fn video_layer_static_scale_should_drive_both_axes() {
        let clip = Clip::new("a.mp4").with_scale(0.5);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert_eq!(
            scale_by(&layer.effects),
            Some((0.5, 0.5)),
            "the static scale is a step"
        );
        assert!(matches!(layer.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
    }

    #[test]
    fn video_layer_scale_track_should_win_on_both_axes() {
        // A per-clip scale track drives both axes. The animation is
        // carried as a self-animating ScaleAnimated (factor × canvas) and the layer
        // scalar neutralizes; both width and height reflect the 2.0 factor.
        let mut clip = Clip::new("a.mp4");
        clip.scale_track =
            Some(AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 2.0, Easing::Linear)));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(layer.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        assert!(matches!(layer.scale_y, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        let Some(FilterStep::ScaleAnimated { width, height, .. }) = layer
            .effects
            .iter()
            .find(|s| matches!(s, FilterStep::ScaleAnimated { .. }))
        else {
            panic!("expected ScaleAnimated, got {:?}", layer.effects);
        };
        assert!((width.value_at(Duration::ZERO) - 3840.0).abs() < 1e-6); // 2.0 × 1920
        assert!((height.value_at(Duration::ZERO) - 2160.0).abs() < 1e-6); // 2.0 × 1080
    }

    #[test]
    fn video_layer_neutral_scale_should_fall_back_to_timeline_animation() {
        let automation = TrackAutomation {
            scale_x: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                0.5,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        let clip = Clip::new("a.mp4"); // scale defaults to 1.0 (neutral)
        let layer = video_layer(
            &clip,
            0,
            &automation,
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        // The scale_x timeline animation is carried into ScaleAnimated's width; the
        // un-animated scale_y axis maps to a static height (1.0 × canvas).
        assert!(matches!(layer.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        assert!(matches!(layer.scale_y, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        let Some(FilterStep::ScaleAnimated { width, height, .. }) = layer
            .effects
            .iter()
            .find(|s| matches!(s, FilterStep::ScaleAnimated { .. }))
        else {
            panic!("expected ScaleAnimated, got {:?}", layer.effects);
        };
        assert!((width.value_at(Duration::ZERO) - 960.0).abs() < 1e-6); // 0.5 × 1920
        assert!((height.value_at(Duration::ZERO) - 1080.0).abs() < 1e-6); // 1.0 × 1080
    }

    #[test]
    fn video_layer_static_scale_should_win_over_timeline_animation() {
        let automation = TrackAutomation {
            scale_x: Some(AnimationTrack::new().push(Keyframe::new(
                Duration::ZERO,
                0.25,
                Easing::Linear,
            ))),
            ..Default::default()
        };
        // A per-clip static non-neutral scale wins the 3-way merge over the
        // track-level `scale_x` animation.
        let clip = Clip::new("a.mp4").with_scale(0.5);
        let layer = video_layer(
            &clip,
            0,
            &automation,
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert_eq!(
            scale_by(&layer.effects),
            Some((0.5, 0.5)),
            "the static scale is a step"
        );
        assert!(matches!(layer.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
    }

    #[test]
    fn video_layer_static_rotation_should_be_static() {
        let clip = Clip::new("a.mp4").with_rotation(30.0);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(layer.rotation, AnimatedValue::Static(v) if (v - 30.0).abs() < 1e-9));
    }

    #[test]
    fn video_layer_rotation_track_should_win() {
        // A per-clip rotation track is carried as a self-animating RotateAnimated and
        // the layer scalar neutralizes.
        let mut clip = Clip::new("a.mp4");
        clip.rotation_track =
            Some(AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 90.0, Easing::Linear)));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(matches!(layer.rotation, AnimatedValue::Static(v) if v.abs() < 1e-9));
        assert!(
            layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::RotateAnimated { .. }))
        );
    }

    #[test]
    fn realtime_descriptor_should_share_scale_and_rotation_with_export() {
        // Preview uses the same `video_transform`, so per-clip scale/rotation reach
        // preview identically to export.
        let clip = Clip::new("a.mp4").with_scale(0.5).with_rotation(45.0);
        let d = realtime_descriptor(&clip, &no_anim(), 1920, 1080, None);
        assert_eq!(
            scale_by(&d.effects),
            Some((0.5, 0.5)),
            "the same step as the export"
        );
        assert!(matches!(d.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9));
        assert!(matches!(d.rotation, AnimatedValue::Static(v) if (v - 45.0).abs() < 1e-9));
    }
    #[test]
    fn slots_should_tile_two_clips_meeting_mid_frame_without_counting_it_twice() {
        // Two 34.5-frame pieces at 30 fps meet half way through frame 34.
        let a = slots_for_span(0.0, 1.15, 30.0).unwrap();
        let b = slots_for_span(1.15, 1.15, 30.0).unwrap();
        assert_eq!(a + b, 69, "the programme's 2.3 s, not 70");
        // The cut at 0.75 s that rendered 46: 23 + 22.
        assert_eq!(
            slots_for_span(0.0, 0.75, 30.0).unwrap() + slots_for_span(0.75, 0.75, 30.0).unwrap(),
            45
        );
    }

    #[test]
    fn slots_should_absorb_floating_point_noise_and_keep_a_short_clip() {
        // 0.6 s of source at 0.5x is 1.2 s, computed as a hair over it: still 36.
        assert_eq!(slots_for_span(1.0, 0.6 / 0.5, 30.0), Some(36));
        // A span shorter than a frame still occupies one (#1862).
        assert_eq!(slots_for_span(1.0, 0.001, 30.0), Some(1));
        // A single clip ending half way through a frame keeps that frame.
        assert_eq!(slots_for_span(0.0, 0.75, 30.0), Some(23));
        // An empty span occupies nothing.
        assert_eq!(slots_for_span(1.0, 0.0, 30.0), Some(0));
    }

    /// A razor exactly half way through a frame leaves two pieces whose shared boundary is
    /// computed two ways: the left piece's end from its trimmed source span over its speed,
    /// the right piece's start from the cut. They differ by a nanosecond, and before
    /// `frame_at_seconds` snapped ties the two rounded apart in 70 of these 1904 cuts,
    /// leaving a frame empty (background) or covered twice (#1972).
    #[test]
    fn a_razor_at_a_half_frame_should_leave_pieces_that_tile() {
        use crate::{Command, Timeline, apply};
        let mut apart = Vec::new();
        for speed in [1.0_f64, 2.0, 0.5, 1.5] {
            for k in 1..120u32 {
                let at = Duration::from_secs_f64((f64::from(k) + 0.5) / 30.0);
                for off_ms in [0u64, 333, 450, 1001] {
                    let off = Duration::from_millis(off_ms);
                    let t = Timeline::builder()
                        .canvas(16, 16)
                        .frame_rate(30.into())
                        .video_track(vec![
                            Clip::new("a.mp4")
                                .trim(Duration::ZERO, Duration::from_secs(10))
                                .offset(off)
                                .with_speed(speed),
                        ])
                        .build()
                        .unwrap();
                    let id = t.video_tracks()[0].clips[0].id;
                    let Ok(t) = apply(
                        &t,
                        &Command::SplitClip {
                            clip: id,
                            at: off + at,
                        },
                    ) else {
                        continue;
                    };
                    let (left, right) =
                        (&t.video_tracks()[0].clips[0], &t.video_tracks()[0].clips[1]);
                    #[allow(clippy::cast_precision_loss)]
                    let left_end = offset_frames(left.offset.as_secs_f64(), 30.0).unwrap()
                        + clip_slots(left, 30.0).unwrap() as f64;
                    let right_start = offset_frames(right.offset.as_secs_f64(), 30.0).unwrap();
                    if (left_end - right_start).abs() > 0.5 {
                        apart.push((speed, k, off_ms, left_end, right_start));
                    }
                }
            }
        }
        assert!(
            apart.is_empty(),
            "{} cuts left the pieces apart: {apart:?}",
            apart.len()
        );
    }

    /// A 60 fps file read at 30 fps plays at half rate on every derived path (#1980).
    fn reinterpreted(clip: Clip) -> Clip {
        let mut clip = clip;
        clip.interpretation.frame_rate = Some(
            crate::FrameRateOverride::new(Rational::new(60, 1), Rational::new(30, 1)).unwrap(),
        );
        clip
    }

    #[test]
    fn a_reinterpreted_clip_should_be_retimed_like_a_speed_change() {
        // Mutation: reading `clip.speed` instead of `playback_rate()` in the video or the
        // audio derivation emits no `Speed` step, and this fails.
        let clip = reinterpreted(Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1)));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(
            layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::Speed { factor } if (factor - 0.5).abs() < 1e-9)),
            "video: {:?}",
            layer.effects
        );
        let track = audio_track(&clip, &no_anim(), None);
        assert!(
            track
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::Speed { factor } if (factor - 0.5).abs() < 1e-9)),
            "audio: {:?}",
            track.effects
        );
        // A speed that undoes the reinterpretation leaves the clip at its recorded pace.
        let undone = reinterpreted(Clip::new("a.mp4").with_speed(2.0));
        let layer = video_layer(
            &undone,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(
            !layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::Speed { .. }))
        );
    }

    #[test]
    fn a_reinterpreted_clip_should_occupy_its_reinterpreted_length() {
        // One second of a 60 fps file read at 30 fps is two seconds: 60 slots at 30 fps,
        // where the same clip unread would take 30.
        let plain = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1));
        assert_eq!(clip_slots(&plain, 30.0), Some(30));
        assert_eq!(clip_slots(&reinterpreted(plain), 30.0), Some(60));
    }

    #[test]
    fn clip_slots_should_need_a_known_length() {
        assert_eq!(clip_slots(&Clip::new("open.mp4"), 30.0), None);
        let retimed = Clip::new("a.mp4")
            .trim(Duration::ZERO, Duration::from_secs(2))
            .offset(Duration::from_secs(1))
            .with_speed(2.0);
        assert_eq!(clip_slots(&retimed, 30.0), Some(30), "2 s at 2x is 1 s");
    }

    fn layer_for(clip: &Clip, handle: Duration, still: bool) -> VideoLayer {
        video_layer(
            clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement {
                stream_start: None,
                transition: Duration::ZERO,
                handle,
                display_size: None,
                source_rate: None,
            },
            None,
            still,
        )
    }

    fn cap_end(layer: &VideoLayer) -> Option<f64> {
        let hold = layer
            .effects
            .iter()
            .position(|s| matches!(s, FilterStep::HoldLastFrame))?;
        match layer.effects.get(hold + 1) {
            Some(FilterStep::Trim { start: None, end }) => *end,
            other => panic!("the hold must be followed by its trim, got {other:?}"),
        }
    }

    #[test]
    fn video_layer_should_hold_and_cut_a_file_clip_to_its_slots() {
        // 0.75 s at offset 0.75 is 22 slots: frames 23..45.
        let clip = Clip::new("b.mp4")
            .trim(Duration::from_millis(250), Duration::from_secs(1))
            .offset(Duration::from_millis(750));
        let end = cap_end(&layer_for(&clip, Duration::ZERO, false)).unwrap();
        assert!((end - 22.0 / 30.0).abs() < 1e-9, "{end}");
    }

    #[test]
    fn video_layer_cap_should_let_the_transition_handle_through() {
        let clip = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1));
        let end = cap_end(&layer_for(&clip, Duration::from_millis(500), false)).unwrap();
        assert!(
            (end - 1.5).abs() < 1e-9,
            "30 slots plus the 0.5 s handle: {end}"
        );
    }

    #[test]
    fn video_layer_should_not_cap_a_still_a_generated_source_or_an_open_clip() {
        let still = Clip::new("a.png").trim(Duration::ZERO, Duration::from_secs(1));
        assert_eq!(cap_end(&layer_for(&still, Duration::ZERO, true)), None);
        let solid = Clip::solid(ff_format::Color::rgb(1, 2, 3))
            .trim(Duration::ZERO, Duration::from_secs(1));
        assert_eq!(cap_end(&layer_for(&solid, Duration::ZERO, false)), None);
        assert_eq!(
            cap_end(&layer_for(&Clip::new("open.mp4"), Duration::ZERO, false)),
            None
        );
    }
    #[test]
    fn video_layer_should_square_an_anamorphic_clip_after_timing_and_before_placement() {
        let clip = Clip::new("sd.mp4")
            .trim(Duration::ZERO, Duration::from_secs(1))
            .offset(Duration::from_secs(1))
            .with_fit(FitMode::Fit);
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement {
                display_size: Some((1024, 576)),
                ..Placement::default()
            },
            None,
            false,
        );
        let e = &layer.effects;
        let square = e
            .iter()
            .position(|s| {
                matches!(
                    s,
                    FilterStep::Scale {
                        width: 1024,
                        height: 576,
                        ..
                    }
                )
            })
            .expect("an anamorphic clip is squared");
        let offset = e
            .iter()
            .position(|s| matches!(s, FilterStep::OffsetPts { .. }))
            .unwrap();
        let fit = e
            .iter()
            .position(|s| matches!(s, FilterStep::FitToAspect { .. }))
            .unwrap();
        assert!(
            offset < square && square < fit,
            "timing, then square pixels, then the fit: {e:?}"
        );
    }

    #[test]
    fn video_layer_should_add_nothing_for_a_square_or_unprobed_clip() {
        let clip = Clip::new("hd.mp4").trim(Duration::ZERO, Duration::from_secs(1));
        let layer = video_layer(
            &clip,
            0,
            &no_anim(),
            1920,
            1080,
            30.0,
            &Placement::default(),
            None,
            false,
        );
        assert!(
            !layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::Scale { .. }))
        );
    }

    #[test]
    fn realtime_descriptor_should_square_an_anamorphic_clip_first() {
        let clip = Clip::new("sd.mp4");
        let d = realtime_descriptor(&clip, &no_anim(), 1920, 1080, Some((1024, 576)));
        assert!(matches!(
            d.effects.first(),
            Some(FilterStep::Scale {
                width: 1024,
                height: 576,
                ..
            })
        ));
        let plain = realtime_descriptor(&clip, &no_anim(), 1920, 1080, None);
        assert!(
            !plain
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::Scale { .. }))
        );
    }
}
