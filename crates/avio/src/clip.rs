//! Timeline clip data type.
//!
//! This module provides [`Clip`], a plain Rust value type representing a single
//! media clip on a timeline. `Clip` holds no `FFmpeg` context; it is interpreted
//! by `Timeline::render()` at call time to build filter graphs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ff_filter::{
    AnimationTrack, BlendMode, CompositeOp, FilterGraph, FilterStep, RealtimeLayer,
    RealtimeLayerDescriptor, XfadeTransition,
};
use ff_format::{Color, FieldOrder, PixelFormat, Rational, TextSpec, Timestamp, VideoFrame};

use crate::effect::{ClipEffect, EffectDomain, EffectKind, Param};
use crate::error::TimelineError;
use crate::interpretation::Interpretation;

/// The slowest playback speed the model will carry.
///
/// A clip'''s footprint is `duration / speed`, so zero or a negative value has no
/// interpretation. The derivation already floors by this value in several places; the
/// edit path clamps to it, and [`Timeline::validate`](crate::Timeline::validate)
/// reports anything below it that a builder hands in (#1816).
pub const MIN_SPEED: f64 = 0.01;

/// Whether `value` is a quantity the model can divide by: positive and finite.
///
/// A clip's speed and a timeline's frame rate both divide something, and both used to
/// state this for themselves. They disagreed, which is what #1932 was: `speed` asked
/// `is_finite() && > 0.0` while `SetFrameRate` asked `<= 0.0`, and `NaN` fails every
/// comparison, so it passed the second and not the first. One predicate, so the next
/// quantity of this shape cannot disagree with them again.
#[must_use]
pub(crate) fn is_positive_finite(value: f64) -> bool {
    value.is_finite() && value > 0.0
}
use crate::ids::{ClipId, GroupId, TrackKind};

/// The origin of a clip's frames.
///
/// A clip is either backed by a media file on disk or **generated** from a pure
/// specification. Generated sources (`Text`/`Solid`) synthesize their frames at
/// render time and carry no file, so they are infinite and require the clip's
/// [`out_point`](Clip::out_point) to bound their duration.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum ClipSource {
    /// A media file on disk (video, audio, or image), decoded at render time.
    File(PathBuf),
    /// A generated text/title layer rendered from a [`TextSpec`].
    Text(TextSpec),
    /// A generated solid-color fill.
    Solid(Color),
    /// A vector shape, drawn at canvas resolution (#1906). Like `Text` and `Solid`
    /// it has no end of its own and needs an out-point.
    Shape(ff_format::ShapeSpec),
}

impl ClipSource {
    /// Whether a clip from this source can serve a track of `kind`.
    ///
    /// A generated (`Text`/`Solid`) source synthesizes video and carries no audio,
    /// which the derivation already relies on, so it cannot serve an audio track.
    /// Everything else is accepted here.
    ///
    /// [`File`](Self::File) is accepted for **both** kinds, which is not the whole
    /// rule: an MP3 cannot serve a video track either, but deciding that means
    /// reading the file, and the edit path is pure by design. The
    /// file-backed half is checked where I/O is allowed (#1850).
    #[must_use]
    pub const fn serves_track_kind(&self, kind: TrackKind) -> bool {
        !matches!(
            (self, kind),
            (
                Self::Text(_) | Self::Solid(_) | Self::Shape(_),
                TrackKind::Audio
            )
        )
    }
}

/// How a clip's source frame is framed against the project canvas.
///
/// The derive maps the mode to canvas-relative framing filters (crop / scale /
/// pad) using only the canvas dimensions — the source size is resolved at render
/// time by `FFmpeg` expressions, so the model stays pure.
///
/// # Interaction with per-clip transforms
///
/// A non-[`None`](Self::None) `fit` is the clip's sizing control against the
/// canvas. The compositor applies the per-clip [`scale`](Clip::scale) /
/// [`x`](Clip::x) / [`y`](Clip::y) transforms *before* the framing step, so
/// combining a non-default `scale` with a non-`None` `fit` double-transforms —
/// leave `scale` at `1.0` when `fit` is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum FitMode {
    /// Scale to *cover* the canvas (preserving aspect), cropping the overflow.
    Fill,
    /// Scale to *contain* within the canvas (preserving aspect), letterboxing or
    /// pillarboxing the remainder with black bars.
    Fit,
    /// Stretch to exactly fill the canvas, ignoring the source aspect ratio.
    Stretch,
    /// Leave the source at its native size (no framing step); the existing
    /// per-clip transforms and position apply unchanged. The default.
    #[default]
    None,
}

/// A single media clip on a timeline.
///
/// `Clip` is a plain Rust value type — it holds no `FFmpeg` context. All fields
/// are public so callers can inspect them directly. `Timeline::render()` interprets
/// the clip's fields to build filter graphs at call time.
///
/// # Examples
///
/// ```
/// use avio::Clip;
/// use std::time::Duration;
///
/// let clip = Clip::new("intro.mp4")
///     .trim(Duration::from_secs(2), Duration::from_secs(10))
///     .offset(Duration::from_secs(5));
///
/// assert_eq!(clip.duration(), Some(Duration::from_secs(8)));
/// ```
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Clip {
    /// Stable identity within a [`Timeline`](crate::Timeline).
    ///
    /// [`ClipId::UNSET`] until the clip is placed in a document; the timeline
    /// stamps a real id when the clip is added (via the builder or
    /// [`Command::AddClip`](crate::Command::AddClip)).
    pub id: ClipId,
    /// The clip **group** this clip belongs to, or `None` when it is not linked.
    ///
    /// Clips sharing a [`GroupId`](crate::GroupId) are linked (an A/V pair, or a
    /// multi-clip selection): a move / track-change / ripple-delete on one member
    /// propagates to the whole group as one undo step. Assigned/cleared through the
    /// undoable [`Command::GroupClips`](crate::Command::GroupClips) /
    /// [`Command::UngroupClips`](crate::Command::UngroupClips) path; a fresh clip is
    /// ungrouped. Round-trips through the `serde` feature.
    pub group: Option<GroupId>,
    /// Where this clip's frames come from: a media file or a generated source.
    pub source: ClipSource,
    /// Start point within the source file. `None` = beginning of file.
    pub in_point: Option<Duration>,
    /// End point within the source file. `None` = end of file.
    pub out_point: Option<Duration>,
    /// Start offset on the timeline (`Duration::ZERO` = beginning of composition).
    pub offset: Duration,
    /// Arbitrary key/value metadata attached to this clip.
    pub metadata: HashMap<String, String>,
    /// Transition applied at the start of this clip (from the previous clip on the same track).
    /// `None` = hard cut. Ignored for the first clip on a track.
    pub transition: Option<XfadeTransition>,
    /// Duration of the transition overlap. Ignored when `transition` is `None`.
    pub transition_duration: Duration,
    /// Per-clip volume adjustment in dB applied during audio mixing (`0.0` = unity gain).
    ///
    /// This value is independent of any track-level volume animation. When non-zero
    /// the clip's own gain overrides the track-level value; set to `0.0` to defer
    /// to the track level.
    ///
    /// Defaults to `0.0`.
    pub volume_db: f64,
    /// Per-clip **volume automation** track (dB), evaluated in **timeline-global**
    /// time (the mix graph's output PTS). Takes precedence over the static
    /// [`volume_db`](Self::volume_db) when set. Defaults to `None`.
    pub volume_track: Option<AnimationTrack<f64>>,
    /// Per-clip audio **pitch** shift in **semitones** (`0.0` = no shift).
    ///
    /// Effective render range is `[-24.0, 24.0]` (the `ff-filter` `PitchShift`
    /// capability). Superseded by [`pitch_track`](Self::pitch_track) when a track is
    /// set. Defaults to `0.0`.
    ///
    /// A set [`pitch_track`](Self::pitch_track) renders at its `t=0` value:
    /// per-sample pitch automation is a deferred primitive capability,
    /// so the track is stored (undoable, model-animatable) but the mixer applies a
    /// static shift.
    pub pitch: f64,
    /// Per-clip **pitch automation** track (semitones), evaluated in
    /// **timeline-global** time. Takes precedence over the static
    /// [`pitch`](Self::pitch) when set. Defaults to `None`.
    pub pitch_track: Option<AnimationTrack<f64>>,
    /// Per-clip stereo **pan** position applied during audio mixing: `-1.0` is full
    /// left, `+1.0` is full right, `0.0` is center.
    ///
    /// This value is independent of any track-level pan automation. When non-zero
    /// the clip's own pan overrides the track-level value; set to `0.0` to defer to
    /// the track level. Values outside `[-1.0, 1.0]` are clamped by [`pan`](Self::pan).
    ///
    /// Defaults to `0.0` (center).
    pub pan: f64,
    /// Audio fade-in duration at the start of the clip (`Duration::ZERO` = no fade).
    ///
    /// When non-zero, a linear ramp from silence to the clip's volume level is
    /// applied over this duration, starting at the clip's in-point.
    ///
    /// Defaults to `Duration::ZERO`.
    pub fade_in: Duration,
    /// Audio fade-out duration at the end of the clip (`Duration::ZERO` = no fade).
    ///
    /// When non-zero, a linear ramp from the clip's volume level to silence is
    /// applied over this duration, ending at the clip's out-point.
    /// Requires `out_point` to be set or the source file to be probeable so the
    /// `afade` start offset can be computed. Omitted with `log::warn!` at render
    /// time if the clip duration cannot be determined.
    ///
    /// Defaults to `Duration::ZERO`.
    pub fade_out: Duration,
    /// Per-clip overlay opacity applied when this clip is composited over a lower layer.
    /// Range: `0.0` (fully transparent) to `1.0` (fully opaque). Default: `1.0`.
    ///
    /// For [`BlendMode::Normal`], opacity is applied via a `colorchannelmixer` filter before
    /// the overlay. For photographic blend modes, it is forwarded to the `blend` filter's
    /// `all_opacity` parameter.
    ///
    /// Neutral value (`1.0`) produces bit-identical output to the no-opacity path.
    pub opacity: f32,
    /// Optional keyframe track animating this clip's opacity over time.
    ///
    /// When `Some`, `Timeline::render()` maps it to the clip's
    /// [`VideoLayer::opacity`](ff_filter::VideoLayer) as an
    /// [`AnimatedValue::Track`](ff_filter::AnimatedValue), driving the
    /// `colorchannelmixer` alpha via per-frame `send_command`. Keyframe timestamps
    /// are interpreted in **timeline-global** time (the composition graph's output
    /// PTS), so a caller animating a clip placed at `offset` must author the track
    /// at those absolute timeline positions.
    ///
    /// Takes precedence over the static [`opacity`](Self::opacity) when set.
    /// Defaults to `None` (use the static `opacity`).
    pub opacity_track: Option<AnimationTrack<f64>>,
    /// Static position (pixels) of this clip's top-left on the canvas.
    ///
    /// Maps to the `overlay` filter's `x`/`y`. Default `(0.0, 0.0)`. Applies to every
    /// clip, the bottom track's included: a lone clip placed at `(320, 180)`
    /// renders there on every route, with the canvas background around it.
    pub x: f64,
    /// See [`x`](Self::x).
    pub y: f64,
    /// Optional keyframe tracks animating the overlay X / Y position over time.
    ///
    /// When `Some`, `Timeline::render()` maps them to the clip's
    /// [`VideoLayer::x`/`y`](ff_filter::VideoLayer) as
    /// [`AnimatedValue::Track`](ff_filter::AnimatedValue), driving the `overlay`
    /// filter's `x`/`y` per frame (`:eval=frame` + `send_command`). Keyframe
    /// timestamps are **timeline-global** (the composition graph's output PTS).
    ///
    /// Take precedence over the static [`x`](Self::x)/[`y`](Self::y). Default `None`.
    pub x_track: Option<AnimationTrack<f64>>,
    /// See [`x_track`](Self::x_track).
    pub y_track: Option<AnimationTrack<f64>>,
    /// Uniform scale factor applied to this clip's layer (`1.0` = original size).
    ///
    /// Drives both the horizontal and vertical scale of the clip's
    /// [`VideoLayer`](ff_filter::VideoLayer). Default `1.0`. Superseded by
    /// [`scale_track`](Self::scale_track) when a track is set. Relative to the source
    /// frame on every route: `0.5` is half the frame's width and height, whatever the
    /// canvas. An animated [`scale_track`](Self::scale_track) is still relative to
    /// the canvas (#2029).
    pub scale: f64,
    /// Optional keyframe track animating this clip's [`scale`](Self::scale) over time
    /// (timeline-global time). Drives both scale axes; takes precedence over the
    /// static [`scale`](Self::scale). Default `None`.
    pub scale_track: Option<AnimationTrack<f64>>,
    /// Rotation of this clip's layer in **degrees**, clockwise (`0.0` = none).
    ///
    /// Default `0.0`. Superseded by [`rotation_track`](Self::rotation_track) when a
    /// track is set.
    pub rotation: f64,
    /// Optional keyframe track animating this clip's [`rotation`](Self::rotation)
    /// (degrees) over time (timeline-global time). Takes precedence over the static
    /// [`rotation`](Self::rotation). Default `None`.
    pub rotation_track: Option<AnimationTrack<f64>>,
    /// How this clip's source frame is framed against the project canvas.
    /// Default: [`FitMode::None`] (native size, existing transforms apply).
    pub fit: FitMode,
    /// Blend mode for compositing this clip over the layer(s) below it.
    /// Default: [`BlendMode::Normal`] (standard alpha-over composite).
    ///
    /// [`BlendMode::Normal`] uses `FFmpeg`'s `overlay` filter. All other variants use `FFmpeg`'s
    /// `blend` filter with the corresponding `all_mode`.
    ///
    /// Colour blend only — applies when [`composite_op`](Self::composite_op) is
    /// [`CompositeOp::Over`] (the default).
    pub blend_mode: BlendMode,
    /// Porter-Duff alpha-compositing operator for placing this clip over the layer(s) below.
    /// Default: [`CompositeOp::Over`] (standard alpha-over).
    ///
    /// Independent of [`blend_mode`](Self::blend_mode): `Over` keeps the colour-blend
    /// compositing, while `Under`/`In`/`Out`/`Atop`/`Xor` composite the clip via the
    /// corresponding Porter-Duff operator (the colour `blend_mode` is not applied then).
    pub composite_op: CompositeOp,
    /// Per-clip playback speed multiplier. Range: 0.1..=100.0. Default: 1.0 (normal speed).
    ///
    /// Applied via `setpts=PTS/{speed}` on the video stream and a chain of `atempo` filters
    /// on the audio stream during `Timeline::render()`.
    /// Neutral value (`1.0`) produces bit-identical output to the no-speed path.
    ///
    /// # Examples
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("scene.mp4").with_speed(2.0);
    /// assert_eq!(clip.speed, 2.0);
    /// ```
    ///
    /// A value that is not positive and finite has no meaning: the clip's footprint
    /// is `duration / speed`. Such a value is reported by
    /// [`Timeline::validate`](crate::Timeline::validate) as
    /// [`DegenerateSpeed`](crate::TimelineIssue::DegenerateSpeed), clamped to
    /// [`MIN_SPEED`] on the edit path, and floored by the derivation, so it cannot
    /// reach a filter (#1816).
    pub speed: f64,
    /// Optional keyframe track of the speed multiplier, a speed ramp (#1874).
    ///
    /// Unlike the other automation tracks its keyframes are in the clip's own
    /// timeline time, zero at the clip's start: the clip's length is the time the
    /// curve takes to consume the source between the in- and out-points, so a curve
    /// read at absolute positions would change that length whenever the clip moved.
    /// The in- and out-points stay where they are and the length follows the curve.
    ///
    /// Takes the place of [`speed`](Self::speed) when set. A ramp's sound keeps its
    /// pitch (`atempo`), where a constant speed moves it, and its rate must stay
    /// within 0.5 to 2.0 on a clip with sound. The GPU export takes the CPU path, and
    /// the preview plays the clip at its mean rate, so its frames inside the ramp are
    /// not the export's (#2055).
    pub speed_track: Option<AnimationTrack<f64>>,
    /// Optional low-resolution proxy file to decode from instead of `source`.
    ///
    /// When `Some`, `Timeline::render()` decodes video frames from this proxy and
    /// scales them up to the original `source` resolution, producing full-resolution
    /// output while rendering from a smaller, faster-to-decode file. The original
    /// `source` must still be probeable so its resolution can be determined; if the
    /// probe fails, the proxy is ignored and `source` is used directly.
    ///
    /// Defaults to `None`.
    ///
    /// # Examples
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("scene.mp4").proxy("scene_proxy_quarter.mp4");
    /// assert!(clip.proxy.is_some());
    /// ```
    pub proxy: Option<PathBuf>,
    /// Ordered per-clip video filter steps applied to the clip's video layer.
    ///
    /// Ordered, typed, re-editable per-clip effects (#1458) — the single effect
    /// surface for both media domains (#1622 video, #1712 audio).
    ///
    /// Each [`ClipEffect`] is an id-addressed [`EffectKind`] with individually
    /// keyframable [`Param`](crate::Param)s, edited via the `*Effect` commands. Each
    /// kind declares its [`EffectDomain`](crate::EffectDomain), and during derivation
    /// the video and audio paths each compile the enabled effects of their own domain,
    /// in list order (see [`video_effect_chain`](Self::video_effect_chain) and
    /// [`audio_effect_chain`](Self::audio_effect_chain)). A step the typed model has no
    /// variant for is attached through the [`EffectKind::Raw`](crate::EffectKind) /
    /// [`EffectKind::AudioRaw`](crate::EffectKind) escape hatches (see
    /// [`with_video_effect`](Self::with_video_effect) /
    /// [`with_audio_effect`](Self::with_audio_effect)). An empty vec (the default) is a
    /// no-op.
    ///
    /// Persisted by the `serde` feature (#1452). Compositor-internal steps
    /// (`Blend` / `Composite` / `AlphaMatte`) are not serialized.
    pub effects: Vec<ClipEffect>,
    /// Overrides for what the source file records, such as its pixel aspect ratio
    /// (#1978). The default reads the file as it is. A project saved before this field
    /// existed loads with the default, so the format did not have to move.
    #[cfg_attr(feature = "serde", serde(default))]
    pub interpretation: Interpretation,
    /// Whether the clip plays (#1878). A disabled clip contributes no picture and no
    /// sound, but keeps its place: it still counts toward the programme's length and
    /// still occupies its slot, so turning it off moves nothing else. A project saved
    /// before this field existed loads with every clip enabled.
    #[cfg_attr(feature = "serde", serde(default = "enabled_by_default"))]
    pub enabled: bool,
}

/// The gain a disabled clip's sound is mixed at.
const SILENT_DB: f64 = -200.0;

#[cfg(feature = "serde")]
fn enabled_by_default() -> bool {
    true
}

impl Clip {
    /// This clip as it contributes nothing, for a disabled clip (#1878): fully
    /// transparent, blended normally so no operator can clear what lies beneath, and
    /// silent. Everything that places it (trim, offset, speed, transition) is kept,
    /// so it occupies exactly the slot it has when enabled.
    pub(crate) fn contributing_nothing(&self) -> Clip {
        let mut clip = self.clone();
        clip.opacity = 0.0;
        clip.opacity_track = None;
        clip.blend_mode = BlendMode::Normal;
        clip.composite_op = CompositeOp::Over;
        // Below what any sample format can carry, so the mix holds digital silence.
        clip.volume_db = SILENT_DB;
        clip.volume_track = None;
        clip
    }

    /// This clip as a render uses it: itself, or contributing nothing when disabled.
    pub(crate) fn as_rendered(&self) -> std::borrow::Cow<'_, Clip> {
        if self.enabled {
            std::borrow::Cow::Borrowed(self)
        } else {
            std::borrow::Cow::Owned(self.contributing_nothing())
        }
    }

    /// Creates a new clip from a source path with no trim points and zero timeline offset.
    pub fn new(source: impl AsRef<Path>) -> Self {
        Self::from_source(ClipSource::File(source.as_ref().to_path_buf()))
    }

    /// Creates a new **text/title** clip from a [`TextSpec`], with no trim points
    /// and zero timeline offset.
    ///
    /// A text clip is a generated source: it synthesizes frames at render time and
    /// has no intrinsic duration, so an [`out_point`](Self::out_point) (e.g. via
    /// [`trim`](Self::trim)) must bound it before the timeline is rendered.
    pub fn text(spec: TextSpec) -> Self {
        Self::from_source(ClipSource::Text(spec))
    }

    /// Creates a new **solid-color** clip from a [`Color`], with no trim points and
    /// zero timeline offset.
    ///
    /// A solid clip is a generated source: it synthesizes frames at render time and
    /// has no intrinsic duration, so an [`out_point`](Self::out_point) (e.g. via
    /// [`trim`](Self::trim)) must bound it before the timeline is rendered.
    pub fn solid(color: Color) -> Self {
        Self::from_source(ClipSource::Solid(color))
    }

    /// A clip that draws `shape`, in canvas pixels (#1906). Give it an out-point, as
    /// for any generated source.
    #[must_use]
    pub fn shape(shape: ff_format::ShapeSpec) -> Self {
        Self::from_source(ClipSource::Shape(shape))
    }

    /// Returns the source file path when this clip is backed by a file, or `None`
    /// for a generated ([`Text`](ClipSource::Text)/[`Solid`](ClipSource::Solid))
    /// source.
    #[must_use]
    pub fn source_path(&self) -> Option<&Path> {
        match &self.source {
            ClipSource::File(path) => Some(path.as_path()),
            ClipSource::Text(_) | ClipSource::Solid(_) | ClipSource::Shape(_) => None,
        }
    }

    /// Shared constructor: builds a clip with the given source and every other
    /// field at its default.
    fn from_source(source: ClipSource) -> Self {
        Self {
            id: ClipId::UNSET,
            group: None,
            source,
            in_point: None,
            out_point: None,
            offset: Duration::ZERO,
            metadata: HashMap::new(),
            transition: None,
            transition_duration: Duration::ZERO,
            volume_db: 0.0,
            volume_track: None,
            pitch: 0.0,
            pitch_track: None,
            pan: 0.0,
            fade_in: Duration::ZERO,
            fade_out: Duration::ZERO,
            opacity: 1.0,
            opacity_track: None,
            x: 0.0,
            y: 0.0,
            x_track: None,
            y_track: None,
            scale: 1.0,
            scale_track: None,
            rotation: 0.0,
            rotation_track: None,
            speed_track: None,
            fit: FitMode::None,
            blend_mode: BlendMode::Normal,
            composite_op: CompositeOp::Over,
            speed: 1.0,
            proxy: None,
            effects: Vec::new(),
            interpretation: Interpretation::default(),
            enabled: true,
        }
    }

    /// Appends a raw video [`FilterStep`] to this clip's [`effects`](Self::effects) as
    /// an [`EffectKind::Raw`](crate::EffectKind) effect, and returns the updated clip.
    ///
    /// This is the escape hatch for steps the typed model has no variant for; it is a
    /// normal typed effect, so it renders in its position in `effects` and can be
    /// enabled/disabled, reordered and removed through the `*Effect` commands. Prefer a
    /// typed builder (e.g. [`with_color_grade`](Self::with_color_grade)) when one exists.
    ///
    /// # Examples
    ///
    /// ```
    /// use avio::{Clip, EffectKind};
    /// use ff_filter::FilterStep;
    ///
    /// let clip = Clip::new("scene.mp4")
    ///     .with_video_effect(FilterStep::Lut3d { path: "look.cube".into() });
    /// assert!(matches!(clip.effects[0].kind, EffectKind::Raw { .. }));
    /// ```
    #[must_use]
    pub fn with_video_effect(mut self, step: FilterStep) -> Self {
        self.effects.push(ClipEffect::new(EffectKind::Raw { step }));
        self
    }

    /// Returns the pixel-domain video effect chain that `Timeline::render()`
    /// applies to this clip's layer: each enabled typed [`effect`](Self::effects)
    /// compiled to its [`FilterStep`], in list order (a neutral `ColorCorrect`
    /// compiles to nothing, and an [`EffectKind::Raw`](crate::EffectKind) effect
    /// contributes its step verbatim).
    ///
    /// Temporal steps such as `Speed` are intentionally excluded — they affect
    /// timing, not a single frame's pixels. This is the exact list
    /// [`apply_video_effects`](Self::apply_video_effects) runs, and the same one
    /// `Timeline::render()` builds for the clip's layer, so a preview built from
    /// it matches the rendered output.
    ///
    /// # Examples
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::FilterStep;
    ///
    /// let clip = Clip::new("scene.mp4")
    ///     .with_color_correction(0.1, 1.2, 1.0)
    ///     .with_video_effect(FilterStep::Hue { degrees: 30.0 });
    /// let chain = clip.video_effect_chain();
    /// assert!(matches!(
    ///     chain.as_slice(),
    ///     [FilterStep::Eq { .. }, FilterStep::Hue { .. }]
    /// ));
    /// ```
    #[must_use]
    pub fn video_effect_chain(&self) -> Vec<FilterStep> {
        self.effect_chain(EffectDomain::Video)
    }

    /// Returns the audio effect chain the audio mix applies to this clip: each enabled
    /// [`EffectDomain::Audio`](crate::EffectDomain) effect compiled to its
    /// [`FilterStep`], in list order (a neutral `Volume` compiles to nothing, and an
    /// [`EffectKind::AudioRaw`](crate::EffectKind) effect contributes its step
    /// verbatim). The audio counterpart of
    /// [`video_effect_chain`](Self::video_effect_chain) (#1712).
    ///
    /// # Examples
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::FilterStep;
    ///
    /// let clip = Clip::new("scene.mp4").with_audio_effect(FilterStep::Volume(-6.0));
    /// assert!(matches!(
    ///     clip.audio_effect_chain().as_slice(),
    ///     [FilterStep::Volume(_)]
    /// ));
    /// // Audio effects never leak into the video chain.
    /// assert!(clip.video_effect_chain().is_empty());
    /// ```
    #[must_use]
    pub fn audio_effect_chain(&self) -> Vec<FilterStep> {
        self.effect_chain(EffectDomain::Audio)
    }

    /// The enabled effects of one domain, compiled to their steps in list order. One
    /// clip list holds both domains, so each derive path selects its own (#1712); the
    /// relative order within a domain is preserved.
    fn effect_chain(&self, domain: EffectDomain) -> Vec<FilterStep> {
        let mut steps = Vec::new();
        for effect in &self.effects {
            if effect.enabled
                && effect.kind.domain() == domain
                && let Some(step) = effect.kind.to_filter_step()
            {
                if matches!(step, FilterStep::Yadif { .. })
                    && let Some(order) = self.interpretation.field_order
                {
                    // `yadif` deinterlaces every frame whatever its tag says, so for a
                    // source the caller says is progressive the effect is dropped
                    // rather than retagged. Otherwise the retag goes immediately before
                    // it, because `yadif` reads the field order from each frame.
                    // Nothing else reads the order, so a clip without `yadif` gets no
                    // step and stays eligible for the GPU route (#1978).
                    if order == FieldOrder::Progressive {
                        continue;
                    }
                    steps.push(FilterStep::SetField { order });
                }
                steps.push(step);
            }
        }
        steps
    }

    /// Applies this clip's video effect chain to a single frame using the same
    /// steps and `yuv420p` working space as `Timeline::render()`, so a host can
    /// show a preview that matches the exported result (within 4:2:0 chroma
    /// rounding) without reimplementing any filter.
    ///
    /// The chain is [`video_effect_chain`](Self::video_effect_chain). The input
    /// frame is converted to `yuv420p` before the chain runs — matching the
    /// composition colour space, so YUV-domain filters such as `hue` and `eq`
    /// behave identically to the export — then back to its original pixel format,
    /// so the returned frame has the same format as `frame`.
    ///
    /// This is a one-shot convenience that builds a fresh [`VideoEffectRenderer`]
    /// per call. For real-time preview, build a [`video_effect_renderer`] once and
    /// reuse it across frames to avoid rebuilding the filter graph (and re-loading
    /// any `lut3d` file) every frame.
    ///
    /// [`video_effect_renderer`]: Self::video_effect_renderer
    ///
    /// # Errors
    ///
    /// Returns [`TimelineError::Filter`] if the filter graph cannot be built or
    /// the frame cannot be processed.
    pub fn apply_video_effects(&self, frame: &VideoFrame) -> Result<VideoFrame, TimelineError> {
        self.video_effect_renderer(frame.format())?.render(frame)
    }

    /// Builds a reusable [`VideoEffectRenderer`] for this clip's effect chain.
    ///
    /// Hold the returned renderer and call [`VideoEffectRenderer::render`] per
    /// frame to avoid rebuilding the filter graph (and re-loading any `lut3d`
    /// file) on every frame — the right choice for real-time preview. Frames
    /// passed to `render` must be in `input_format`. For a one-shot apply, use
    /// [`apply_video_effects`](Self::apply_video_effects).
    ///
    /// # Errors
    ///
    /// Returns [`TimelineError::Filter`] if the filter graph cannot be built.
    pub fn video_effect_renderer(
        &self,
        input_format: PixelFormat,
    ) -> Result<VideoEffectRenderer, TimelineError> {
        VideoEffectRenderer::new(self, input_format)
    }

    /// Builds a [`RealtimeLayer`] for compositing this clip in a
    /// [`RealtimeComposer`](ff_filter::RealtimeComposer), at the given
    /// decoded-frame dimensions and pixel format.
    ///
    /// The layer's effect chain is [`video_effect_chain`](Self::video_effect_chain)
    /// — the same per-clip steps `Timeline::render()` applies — and its `opacity`
    /// and `blend_mode` come straight from this clip, so a preview composited from
    /// these layers matches the exported result. This is the single source of the
    /// clip-to-layer mapping for the real-time preview path.
    ///
    /// Temporal `Speed` is intentionally excluded (the caller selects frames by
    /// presentation time); see [`video_effect_chain`](Self::video_effect_chain).
    #[must_use]
    pub fn realtime_layer(
        &self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    ) -> RealtimeLayer {
        RealtimeLayer::with_dimensions(
            self.realtime_layer_descriptor(),
            width,
            height,
            pixel_format,
        )
    }

    /// Builds the dimension-free [`RealtimeLayerDescriptor`] for this clip — the
    /// [`realtime_layer`](Self::realtime_layer) fields except `width`/`height`/
    /// `pixel_format`, which are known only once a frame has been decoded.
    ///
    /// An engine derives this from the model ahead of decode; the real-time
    /// preview runner completes it per frame via
    /// [`RealtimeLayer::with_dimensions`].
    #[must_use]
    pub fn realtime_layer_descriptor(&self) -> RealtimeLayerDescriptor {
        // One code path: the per-clip descriptor is the shared derive with no
        // track-level automation (an empty `TrackAutomation`) — so a per-clip
        // keyframe or static value still applies, and the shape matches the export
        // `VideoLayer`.
        // No timeline canvas here, so `fit` is not applied (the derive skips the
        // framing step for a zero canvas); a canvas-aware descriptor comes from
        // `Timeline::to_scene`.
        crate::derive::realtime_descriptor(
            self,
            &crate::track::TrackAutomation::default(),
            0,
            0,
            crate::timeline::clip_display_size(self),
        )
    }

    /// Appends a raw audio [`FilterStep`] to this clip's [`effects`](Self::effects) as
    /// an [`EffectKind::AudioRaw`](crate::EffectKind) effect, and returns the updated
    /// clip.
    ///
    /// The audio escape hatch (#1712), mirroring
    /// [`with_video_effect`](Self::with_video_effect): it is a normal typed effect, so
    /// it renders in its position in the audio chain and can be enabled/disabled,
    /// reordered and removed through the `*Effect` commands. Prefer a typed audio kind
    /// (e.g. [`EffectKind::Volume`](crate::EffectKind)) when one exists.
    ///
    /// # Examples
    ///
    /// ```
    /// use avio::{Clip, EffectKind};
    /// use ff_filter::FilterStep;
    ///
    /// let clip = Clip::new("scene.mp4").with_audio_effect(FilterStep::Volume(-6.0));
    /// assert!(matches!(clip.effects[0].kind, EffectKind::AudioRaw { .. }));
    /// ```
    #[must_use]
    pub fn with_audio_effect(mut self, step: FilterStep) -> Self {
        self.effects
            .push(ClipEffect::new(EffectKind::AudioRaw { step }));
        self
    }

    /// Sets a low-resolution proxy file to decode from and returns the updated clip.
    ///
    /// During `Timeline::render()` frames are decoded from `proxy` and scaled up to
    /// the original `source` resolution. See [`Clip::proxy`](Self::proxy).
    #[must_use]
    pub fn proxy(self, proxy: impl AsRef<Path>) -> Self {
        Self {
            proxy: Some(proxy.as_ref().to_path_buf()),
            ..self
        }
    }

    /// Sets the in/out trim points and returns the updated clip.
    #[must_use]
    pub fn trim(self, in_point: Duration, out_point: Duration) -> Self {
        Self {
            in_point: Some(in_point),
            out_point: Some(out_point),
            ..self
        }
    }

    /// Sets the timeline start offset and returns the updated clip.
    #[must_use]
    pub fn offset(self, offset: Duration) -> Self {
        Self { offset, ..self }
    }

    /// Sets the visual transition from the previous clip into this one and returns
    /// the updated clip.
    ///
    /// The transition is applied at the boundary where the preceding clip ends and
    /// this clip begins. For the first clip on a track `transition` is ignored.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::XfadeTransition;
    /// use std::time::Duration;
    ///
    /// let clip = Clip::new("b.mp4")
    ///     .with_transition(XfadeTransition::Fade, Duration::from_millis(500));
    ///
    /// assert_eq!(clip.transition, Some(XfadeTransition::Fade));
    /// assert_eq!(clip.transition_duration, Duration::from_millis(500));
    /// ```
    #[must_use]
    pub fn with_transition(self, kind: XfadeTransition, duration: Duration) -> Self {
        Self {
            transition: Some(kind),
            transition_duration: duration,
            ..self
        }
    }

    /// Sets the per-clip volume adjustment in dB and returns the updated clip.
    ///
    /// `0.0` is unity gain (no change). Positive values increase volume; negative
    /// values reduce it. When set to a non-zero value this overrides the track-level
    /// volume animation for this clip during rendering.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("narration.wav").volume(-6.0);
    /// assert_eq!(clip.volume_db, -6.0);
    /// ```
    #[must_use]
    pub fn volume(self, db: f64) -> Self {
        Self {
            volume_db: db,
            ..self
        }
    }

    /// Sets a per-clip **volume automation** track (dB) and returns the updated clip.
    ///
    /// The track is evaluated in **timeline-global** time and takes precedence over
    /// the static [`volume`](Self::volume) / [`volume_db`](Self::volume_db) when set.
    #[must_use]
    pub fn with_volume_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            volume_track: Some(track),
            ..self
        }
    }

    /// Sets the per-clip stereo **pan** and returns the updated clip.
    ///
    /// `-1.0` is full left, `+1.0` is full right, `0.0` is center. The value is
    /// clamped to `[-1.0, 1.0]`. When non-zero this overrides the track-level pan
    /// automation for this clip during mixing.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("narration.wav").pan(0.5);
    /// assert_eq!(clip.pan, 0.5);
    /// ```
    #[must_use]
    pub fn pan(self, pan: f64) -> Self {
        Self {
            pan: pan.clamp(-1.0, 1.0),
            ..self
        }
    }

    /// Sets the per-clip audio pitch shift in **semitones** (`0.0` = no shift) and
    /// returns the updated clip. Effective render range is `[-24.0, 24.0]`.
    #[must_use]
    pub fn with_pitch(self, semitones: f64) -> Self {
        Self {
            pitch: semitones,
            ..self
        }
    }

    /// Sets a per-clip **pitch automation** track (semitones) and returns the updated
    /// clip.
    ///
    /// The track is evaluated in **timeline-global** time and takes precedence over
    /// the static [`with_pitch`](Self::with_pitch) / [`pitch`](Self::pitch) when set.
    #[must_use]
    pub fn with_pitch_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            pitch_track: Some(track),
            ..self
        }
    }

    /// Sets the audio fade-in duration and returns the updated clip.
    ///
    /// The fade starts at the beginning of the clip and ramps from silence to the
    /// clip's volume level over `duration`. `Duration::ZERO` disables the fade.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    /// use std::time::Duration;
    ///
    /// let clip = Clip::new("narration.wav").with_fade_in(Duration::from_secs(2));
    /// assert_eq!(clip.fade_in, Duration::from_secs(2));
    /// ```
    #[must_use]
    pub fn with_fade_in(self, duration: Duration) -> Self {
        Self {
            fade_in: duration,
            ..self
        }
    }

    /// Sets the audio fade-out duration and returns the updated clip.
    ///
    /// The fade starts `duration` before the end of the clip and ramps to silence.
    /// Requires `out_point` to be set or the source file to be probeable; omitted
    /// with `log::warn!` at render time if the clip duration cannot be determined.
    /// `Duration::ZERO` disables the fade.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    /// use std::time::Duration;
    ///
    /// let clip = Clip::new("narration.wav")
    ///     .trim(Duration::from_secs(0), Duration::from_secs(10))
    ///     .with_fade_out(Duration::from_secs(1));
    /// assert_eq!(clip.fade_out, Duration::from_secs(1));
    /// ```
    #[must_use]
    pub fn with_fade_out(self, duration: Duration) -> Self {
        Self {
            fade_out: duration,
            ..self
        }
    }

    /// Sets per-clip color correction and returns the updated clip.
    ///
    /// This is a builder convenience over the typed effect model: it sets (or
    /// replaces) the clip's single [`EffectKind::ColorCorrect`](crate::EffectKind)
    /// effect with constant parameters. To keyframe a channel or manage several
    /// effects, use the `*Effect` edit commands instead.
    ///
    /// The three parameters map directly to the `FFmpeg` `eq` filter:
    /// - `brightness`: −1.0..=1.0, where `0.0` is no change.
    /// - `contrast`:    0.0..=3.0, where `1.0` is no change.
    /// - `saturation`:  0.0..=3.0, where `1.0` is no change.
    ///
    /// Neutral values (`brightness = 0.0`, `contrast = 1.0`, `saturation = 1.0`)
    /// produce bit-identical output to the no-eq render path — the `eq` filter is
    /// only inserted when at least one value differs from its neutral default.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::FilterStep;
    ///
    /// let clip = Clip::new("scene.mp4").with_color_correction(0.1, 1.2, 0.9);
    /// assert!(matches!(
    ///     clip.video_effect_chain().as_slice(),
    ///     [FilterStep::Eq { .. }]
    /// ));
    /// ```
    #[must_use]
    pub fn with_color_correction(self, brightness: f32, contrast: f32, saturation: f32) -> Self {
        // Neutral temperature/tint: the plain colour-correction path is unchanged.
        self.with_color_grade(brightness, contrast, saturation, 0.0, 0.0)
    }

    /// Sets a colour-correction effect with the full grade, including `temperature`
    /// and `tint`, and returns the updated clip.
    ///
    /// Extends [`with_color_correction`](Self::with_color_correction) with:
    /// - `temperature`: −1.0..=1.0, where `0.0` is no change (−1.0 cool/blue, +1.0 warm).
    /// - `tint`:        −1.0..=1.0, where `0.0` is no change (−1.0 magenta, +1.0 green).
    ///
    /// `temperature`/`tint` are a GPU-only enrichment: they apply on the GPU-default
    /// path (`ff_render::ColorGradeNode`); the CPU `eq` fallback applies
    /// brightness/contrast/saturation only. Like the plain path, an all-neutral grade
    /// produces bit-identical output to the no-eq render path.
    #[must_use]
    pub fn with_color_grade(
        mut self,
        brightness: f32,
        contrast: f32,
        saturation: f32,
        temperature: f32,
        tint: f32,
    ) -> Self {
        let kind = EffectKind::ColorCorrect {
            brightness: Param::Const(f64::from(brightness)),
            contrast: Param::Const(f64::from(contrast)),
            saturation: Param::Const(f64::from(saturation)),
            temperature: Param::Const(f64::from(temperature)),
            tint: Param::Const(f64::from(tint)),
        };
        // A single color-correct effect is the builder's contract; replace an
        // existing one in place (preserving its id/position) rather than stacking.
        if let Some(existing) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::ColorCorrect { .. }))
        {
            existing.kind = kind;
            existing.enabled = true;
        } else {
            self.effects.push(ClipEffect::new(kind));
        }
        self
    }

    /// Sets the overlay opacity and returns the updated clip.
    ///
    /// `opacity` is clamped to `[0.0, 1.0]`.  The neutral value (`1.0`) produces
    /// bit-identical output to the no-opacity path.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("overlay.mp4").with_opacity(0.5);
    /// assert_eq!(clip.opacity, 0.5);
    /// ```
    #[must_use]
    pub fn with_opacity(self, opacity: f32) -> Self {
        Self {
            opacity: opacity.clamp(0.0, 1.0),
            ..self
        }
    }

    /// Animates this clip's opacity with a keyframe track and returns the updated clip.
    ///
    /// The track drives the clip's `VideoLayer::opacity` as an
    /// [`AnimatedValue::Track`](ff_filter::AnimatedValue), updating the
    /// `colorchannelmixer` alpha per frame via `send_command`. Keyframe timestamps are
    /// **timeline-global** (the composition graph's output PTS): animate a clip placed
    /// at `offset(t0)` by authoring keyframes at absolute timeline positions.
    ///
    /// Takes precedence over the static [`with_opacity`](Self::with_opacity) value.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::{AnimationTrack, Easing};
    /// use std::time::Duration;
    ///
    /// // Fade in over the first second the clip is on the timeline.
    /// let track = AnimationTrack::fade(
    ///     0.0,
    ///     1.0,
    ///     Duration::ZERO,
    ///     Duration::from_secs(1),
    ///     Easing::Linear,
    /// );
    /// let clip = Clip::new("overlay.mp4").with_opacity_track(track);
    /// assert!(clip.opacity_track.is_some());
    /// ```
    #[must_use]
    pub fn with_opacity_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            opacity_track: Some(track),
            ..self
        }
    }

    /// Sets the static overlay position (pixels) of this clip on the canvas.
    ///
    /// Maps to the `overlay` filter's `x`/`y` — a Picture-in-Picture placement for an
    /// overlay layer. Superseded by [`with_x_track`](Self::with_x_track) /
    /// [`with_y_track`](Self::with_y_track) when a track is set.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("pip.mp4").with_position(320.0, 180.0);
    /// assert_eq!((clip.x, clip.y), (320.0, 180.0));
    /// ```
    #[must_use]
    pub fn with_position(self, x: f64, y: f64) -> Self {
        Self { x, y, ..self }
    }

    /// Animates the overlay X position with a keyframe track (timeline-global time).
    ///
    /// Drives the `overlay` filter's `x` per frame (`:eval=frame` + `send_command`).
    /// Takes precedence over the static [`x`](Self::x).
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::{AnimationTrack, Easing};
    /// use std::time::Duration;
    ///
    /// let sweep = AnimationTrack::fade(
    ///     0.0,
    ///     640.0,
    ///     Duration::ZERO,
    ///     Duration::from_secs(2),
    ///     Easing::Linear,
    /// );
    /// let clip = Clip::new("pip.mp4").with_x_track(sweep);
    /// assert!(clip.x_track.is_some());
    /// ```
    #[must_use]
    pub fn with_x_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            x_track: Some(track),
            ..self
        }
    }

    /// Animates the overlay Y position with a keyframe track (timeline-global time).
    ///
    /// Drives the `overlay` filter's `y` per frame (`:eval=frame` + `send_command`).
    /// Takes precedence over the static [`y`](Self::y).
    #[must_use]
    pub fn with_y_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            y_track: Some(track),
            ..self
        }
    }

    /// Sets the uniform [`scale`](Self::scale) factor (`1.0` = original size).
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("pip.mp4").with_scale(0.5);
    /// assert_eq!(clip.scale, 0.5);
    /// ```
    #[must_use]
    pub fn with_scale(self, scale: f64) -> Self {
        Self { scale, ..self }
    }

    /// Animates this clip's [`scale`](Self::scale) with a keyframe track
    /// (timeline-global time). Drives both scale axes; takes precedence over the
    /// static [`with_scale`](Self::with_scale) value.
    #[must_use]
    pub fn with_scale_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            scale_track: Some(track),
            ..self
        }
    }

    /// Sets the static [`rotation`](Self::rotation) in degrees (clockwise).
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("pip.mp4").with_rotation(45.0);
    /// assert_eq!(clip.rotation, 45.0);
    /// ```
    #[must_use]
    pub fn with_rotation(self, rotation: f64) -> Self {
        Self { rotation, ..self }
    }

    /// Animates this clip's [`rotation`](Self::rotation) (degrees) with a keyframe
    /// track (timeline-global time). Takes precedence over the static
    /// [`with_rotation`](Self::with_rotation) value.
    #[must_use]
    pub fn with_rotation_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            rotation_track: Some(track),
            ..self
        }
    }

    /// Ramps this clip's speed with a keyframe track in the clip's own timeline time
    /// (#1874); see [`speed_track`](Self::speed_track).
    #[must_use]
    pub fn with_speed_track(self, track: AnimationTrack<f64>) -> Self {
        Self {
            speed_track: Some(track),
            ..self
        }
    }

    /// Sets how this clip's source frame is framed against the project canvas
    /// (cover, contain, stretch, or native) and returns the updated clip.
    #[must_use]
    pub fn with_fit(self, fit: FitMode) -> Self {
        Self { fit, ..self }
    }

    /// Sets the blend mode for compositing this clip over the layer below and returns
    /// the updated clip.
    ///
    /// [`BlendMode::Normal`] (the default) uses `FFmpeg`'s `overlay` filter.  All other
    /// variants use `FFmpeg`'s `blend` filter with the corresponding `all_mode`.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::BlendMode;
    ///
    /// let clip = Clip::new("overlay.mp4").with_blend_mode(BlendMode::Multiply);
    /// assert_eq!(clip.blend_mode, BlendMode::Multiply);
    /// ```
    #[must_use]
    pub fn with_blend_mode(self, mode: BlendMode) -> Self {
        Self {
            blend_mode: mode,
            ..self
        }
    }

    /// Sets the Porter-Duff [`CompositeOp`] for this clip and returns the updated clip.
    ///
    /// Independent of [`with_blend_mode`](Self::with_blend_mode); the default is
    /// [`CompositeOp::Over`] (standard alpha-over).
    ///
    /// # Examples
    ///
    /// ```
    /// use avio::Clip;
    /// use ff_filter::CompositeOp;
    ///
    /// let clip = Clip::new("overlay.mp4").with_composite_op(CompositeOp::Atop);
    /// assert_eq!(clip.composite_op, CompositeOp::Atop);
    /// ```
    #[must_use]
    pub fn with_composite_op(self, op: CompositeOp) -> Self {
        Self {
            composite_op: op,
            ..self
        }
    }

    /// Sets the per-clip playback speed multiplier and returns the updated clip.
    ///
    /// Values greater than `1.0` produce fast motion; values less than `1.0` produce slow
    /// motion. The speed is applied via `setpts=PTS/{speed}` on the video stream and a chain
    /// of `atempo` filters on the audio stream during `Timeline::render()`.
    ///
    /// The neutral value (`1.0`) produces bit-identical output to the no-speed path.
    ///
    /// # Example
    ///
    /// ```
    /// use avio::Clip;
    ///
    /// let clip = Clip::new("scene.mp4").with_speed(2.0);
    /// assert_eq!(clip.speed, 2.0);
    /// ```
    #[must_use]
    pub fn with_speed(self, speed: f64) -> Self {
        Self { speed, ..self }
    }

    /// How fast the clip plays its source: [`speed`](Self::speed) times the frame-rate
    /// reinterpretation's factor, if any (#1980).
    ///
    /// Every place that turns source time into timeline time reads this rather than
    /// `speed`, so a reinterpreted clip is placed, trimmed, rendered and previewed at
    /// the rate its frames are read at. `speed` stays the value the user set.
    ///
    /// Floored at [`MIN_SPEED`] here, once: the counts (`clip_slots`, the canvas
    /// length, the preview) floor the rate they divide by, so a product below the floor
    /// that reached the filter graph raw would render a length they do not count. A NaN
    /// from a degenerate override also lands on the floor.
    ///
    /// A clip with a [`speed_track`](Self::speed_track) reports its mean rate, its
    /// source span over the time the curve takes to consume it, so a count of its
    /// length reads the curve's length; without a span, the curve's rate at its start.
    #[must_use]
    pub fn playback_rate(&self) -> f64 {
        let factor = self.interpretation.frame_rate.map_or(1.0, |o| o.factor());
        if let Some(map) = self.rate_map() {
            // An unset in-point is the start of the file, as everywhere else.
            let source = self
                .out_point
                .and_then(|o| o.checked_sub(self.in_point.unwrap_or(Duration::ZERO)))
                .map(|d| d.as_secs_f64());
            let mean = match source {
                Some(s) if s > 0.0 => s / map.timeline_at(s),
                _ => map.source_at(1e-6) / 1e-6,
            };
            return if mean.is_finite() {
                mean.max(MIN_SPEED)
            } else {
                MIN_SPEED
            };
        }
        (self.speed * factor).max(MIN_SPEED)
    }

    /// The integral of the speed curve, when the clip has one (#1874).
    pub(crate) fn rate_map(&self) -> Option<crate::time_remap::RateMap> {
        let track = self.speed_track.as_ref().filter(|t| !t.is_empty())?;
        let factor = self.interpretation.frame_rate.map_or(1.0, |o| o.factor());
        Some(crate::time_remap::RateMap::new(track, factor))
    }

    /// Source seconds the clip consumes in its first `timeline` seconds: through the
    /// speed curve when it has one, else at its constant rate.
    pub(crate) fn source_elapsed(&self, timeline: f64) -> f64 {
        match self.rate_map() {
            Some(map) => map.source_at(timeline),
            None => timeline * self.playback_rate(),
        }
    }

    /// Timeline seconds the clip takes to consume its first `source` seconds, the
    /// inverse of [`source_elapsed`](Self::source_elapsed).
    pub(crate) fn timeline_elapsed(&self, source: f64) -> f64 {
        match self.rate_map() {
            Some(map) => map.timeline_at(source),
            None => source / self.playback_rate(),
        }
    }

    /// Returns `out_point - in_point` when both are `Some`, otherwise `None`.
    ///
    /// Does not open the source file.
    pub fn duration(&self) -> Option<Duration> {
        match (self.in_point, self.out_point) {
            (Some(in_pt), Some(out_pt)) => out_pt.checked_sub(in_pt),
            _ => None,
        }
    }

    /// Which frame **of the source** the in-point falls on, at `source_rate`.
    ///
    /// Zero when no in-point is set, which is where the source starts.
    ///
    /// # Why the rate is a parameter
    ///
    /// An in-point is a position in the source, so it has to be counted at the source's
    /// own rate: a 23.976 clip in a 29.97 timeline has its in-point on the frame the user
    /// picked in the source, not on whatever frame the timeline's rate would compute. The
    /// model does not store the source's rate, because a probe already knows it and
    /// holding a second copy is how the two come to disagree; and this is a getter, so it
    /// must not open the file to find out (I/O stays in `TimelineBuilder::build`).
    ///
    /// Use [`Timeline::frame_at`](crate::Timeline::frame_at) for a position on the
    /// timeline, which is counted at the timeline's rate.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use avio::Clip;
    /// use ff_format::Rational;
    ///
    /// let clip = Clip::new("a.mp4").trim(Duration::from_secs(1), Duration::from_secs(2));
    /// assert_eq!(clip.in_point_frame(Rational::new(24_000, 1001)), 24);
    /// assert_eq!(clip.in_point_frame(Rational::new(30_000, 1001)), 30);
    /// ```
    #[must_use]
    pub fn in_point_frame(&self, source_rate: Rational) -> u64 {
        Timestamp::from_duration(
            self.in_point.unwrap_or(Duration::ZERO),
            source_rate.invert(),
        )
        .as_frame_number_rational(source_rate)
    }

    /// Which frame of the source the out-point falls on, at `source_rate`.
    ///
    /// `None` when no out-point is set, which is the clip running to the end of its
    /// source: there is no frame to name without opening the file. See
    /// [`in_point_frame`](Self::in_point_frame) for why the rate is a parameter.
    #[must_use]
    pub fn out_point_frame(&self, source_rate: Rational) -> Option<u64> {
        self.out_point.map(|out| {
            Timestamp::from_duration(out, source_rate.invert())
                .as_frame_number_rational(source_rate)
        })
    }
}

/// Reusable single-frame renderer for a [`Clip`]'s video effect chain.
///
/// Built once via [`Clip::video_effect_renderer`]; holds one [`FilterGraph`]
/// configured with the same `yuv420p` working space and [`Clip::video_effect_chain`]
/// that `Timeline::render()` uses, so a host preview matches the exported result.
/// Feed frames through [`render`](Self::render) repeatedly — the graph (and any
/// `lut3d` `.cube` file it loads) is built once, not per frame, which is the right
/// choice for real-time preview.
///
/// All frames passed to `render` must share the pixel format (the `input_format`
/// given at construction) and the dimensions of the first rendered frame. Build a
/// new renderer if the grade, format, or frame size changes.
pub struct VideoEffectRenderer {
    graph: FilterGraph,
}

impl VideoEffectRenderer {
    /// Builds a renderer for `clip`'s current effect chain. Frames passed to
    /// [`render`](Self::render) must be in `input_format`; the output is returned
    /// in the same format.
    ///
    /// The graph itself is configured lazily from the first frame's dimensions on
    /// the initial [`render`](Self::render) call.
    ///
    /// # Errors
    ///
    /// Returns [`TimelineError::Filter`] if the filter graph cannot be built.
    pub fn new(clip: &Clip, input_format: PixelFormat) -> Result<Self, TimelineError> {
        let mut builder = FilterGraph::builder().format(vec![PixelFormat::Yuv420p], vec![], vec![]);
        for step in clip.video_effect_chain() {
            builder = builder.add_step(step);
        }
        let graph = builder.format(vec![input_format], vec![], vec![]).build()?;
        Ok(Self { graph })
    }

    /// Applies the effect chain to one frame, reusing the built graph.
    ///
    /// `frame` must match the `input_format` and dimensions established by the
    /// first rendered frame. The returned frame has the same pixel format as the
    /// input. The frame's own timestamp is forwarded to the graph (as
    /// `Timeline::render()` does); the effect chain is pixel-domain and does not
    /// depend on PTS ordering.
    ///
    /// # Errors
    ///
    /// Returns [`TimelineError::Filter`] if the frame cannot be processed.
    pub fn render(&mut self, frame: &VideoFrame) -> Result<VideoFrame, TimelineError> {
        self.graph.push_video(0, frame)?;
        self.graph
            .pull_video()?
            .ok_or(TimelineError::Filter(ff_filter::FilterError::ProcessFailed))
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[cfg(feature = "serde")]
    #[test]
    fn a_clip_saved_before_enabled_existed_should_load_enabled() {
        // Mutation: a plain `serde(default)` loads every old clip disabled.
        let mut value = serde_json::to_value(Clip::new("a.mp4")).unwrap();
        value.as_object_mut().unwrap().remove("enabled");
        let clip: Clip = serde_json::from_value(value).unwrap();
        assert!(clip.enabled);
    }

    #[test]
    fn a_field_order_should_retag_before_yadif_and_add_nothing_without_it() {
        let yadif = FilterStep::Yadif {
            mode: ff_filter::YadifMode::Frame,
        };
        let mut clip = Clip::new("i.mkv").with_video_effect(yadif.clone());
        clip.interpretation.field_order = Some(FieldOrder::BottomFieldFirst);
        assert!(matches!(
            clip.video_effect_chain().as_slice(),
            [
                FilterStep::SetField {
                    order: FieldOrder::BottomFieldFirst
                },
                FilterStep::Yadif { .. }
            ]
        ));

        let mut plain = Clip::new("i.mkv").with_video_effect(FilterStep::Hue { degrees: 30.0 });
        plain.interpretation.field_order = Some(FieldOrder::TopFieldFirst);
        assert!(
            matches!(
                plain.video_effect_chain().as_slice(),
                [FilterStep::Hue { .. }]
            ),
            "nothing reads the order without yadif, and a step would cost the GPU route"
        );

        clip.interpretation.field_order = Some(FieldOrder::Progressive);
        assert!(
            clip.video_effect_chain().is_empty(),
            "progressive drops yadif"
        );
    }

    /// An in-point is a position in the **source**, so it is counted at the source's rate.
    ///
    /// The case that separates this from using the timeline's rate: a 23.976 clip whose
    /// in-point is one second is on frame 24 of its source, not on the frame 29.97 would
    /// compute for the same position.
    #[test]
    fn in_point_frame_should_count_in_the_sources_own_rate() {
        let clip = Clip::new("a.mp4").trim(Duration::from_secs(1), Duration::from_secs(2));

        assert_eq!(clip.in_point_frame(Rational::new(24_000, 1001)), 24);
        assert_eq!(clip.out_point_frame(Rational::new(24_000, 1001)), Some(48));

        assert_eq!(
            clip.in_point_frame(Rational::new(30_000, 1001)),
            30,
            "the same position is a different frame at a different rate, which is why the \
             rate is a parameter"
        );
    }

    #[test]
    fn in_point_frame_should_read_zero_when_no_in_point_is_set() {
        let clip = Clip::new("a.mp4");
        assert_eq!(clip.in_point_frame(Rational::new(30, 1)), 0);
        assert_eq!(clip.out_point_frame(Rational::new(30, 1)), None);
    }

    /// Only the generated sources are refused, and only on an audio track. A `File`
    /// source is accepted for both kinds here on purpose: deciding it needs to read
    /// the file, which the pure edit path cannot do (#1927).
    #[test]
    fn serves_track_kind_should_reject_only_generated_sources_on_audio() {
        use crate::ids::TrackKind;
        use ff_format::TextSpec;

        let file = ClipSource::File("a.mp4".into());
        let text = ClipSource::Text(TextSpec::new("t"));
        let solid = ClipSource::Solid(Color::WHITE);

        for source in [&file, &text, &solid] {
            assert!(
                source.serves_track_kind(TrackKind::Video),
                "every source serves a video track: {source:?}"
            );
        }
        assert!(file.serves_track_kind(TrackKind::Audio));
        assert!(!text.serves_track_kind(TrackKind::Audio));
        assert!(!solid.serves_track_kind(TrackKind::Audio));
    }

    #[test]
    fn clip_new_should_have_zero_offset() {
        let clip = Clip::new("video.mp4");
        assert_eq!(clip.offset, Duration::ZERO);
        assert!(clip.in_point.is_none());
        assert!(clip.out_point.is_none());
        assert!(clip.metadata.is_empty());
    }

    #[test]
    fn clip_new_should_default_transition_to_none() {
        let clip = Clip::new("video.mp4");
        assert!(clip.transition.is_none());
        assert_eq!(clip.transition_duration, Duration::ZERO);
    }

    #[test]
    fn clip_with_transition_should_set_fields() {
        use ff_filter::XfadeTransition;
        let clip = Clip::new("video.mp4")
            .with_transition(XfadeTransition::Fade, Duration::from_millis(500));
        assert_eq!(clip.transition, Some(XfadeTransition::Fade));
        assert_eq!(clip.transition_duration, Duration::from_millis(500));
    }

    #[test]
    fn clip_trim_should_set_in_out_points() {
        let clip = Clip::new("video.mp4").trim(Duration::from_secs(3), Duration::from_secs(9));
        assert_eq!(clip.in_point, Some(Duration::from_secs(3)));
        assert_eq!(clip.out_point, Some(Duration::from_secs(9)));
    }

    #[test]
    fn clip_duration_should_return_none_when_out_point_unset() {
        let clip = Clip::new("video.mp4");
        assert!(clip.duration().is_none());
    }

    #[test]
    fn clip_duration_should_return_difference_when_both_points_set() {
        let clip = Clip::new("video.mp4").trim(Duration::from_secs(2), Duration::from_secs(10));
        assert_eq!(clip.duration(), Some(Duration::from_secs(8)));
    }

    #[test]
    fn clip_new_should_default_volume_db_to_zero() {
        let clip = Clip::new("audio.wav");
        assert_eq!(clip.volume_db, 0.0);
    }

    #[test]
    fn clip_volume_should_set_volume_db() {
        let clip = Clip::new("audio.wav").volume(-6.0);
        assert_eq!(clip.volume_db, -6.0);
    }

    #[test]
    fn clip_volume_positive_should_set_volume_db() {
        let clip = Clip::new("audio.wav").volume(3.0);
        assert_eq!(clip.volume_db, 3.0);
    }

    #[test]
    fn clip_new_should_default_pan_to_center() {
        let clip = Clip::new("audio.wav");
        assert_eq!(clip.pan, 0.0);
    }

    #[test]
    fn clip_pan_setter_should_clamp() {
        assert_eq!(Clip::new("audio.wav").pan(2.0).pan, 1.0);
        assert_eq!(Clip::new("audio.wav").pan(-3.0).pan, -1.0);
        assert_eq!(Clip::new("audio.wav").pan(0.5).pan, 0.5);
    }

    #[test]
    fn clip_new_should_default_fade_fields_to_zero() {
        let clip = Clip::new("audio.wav");
        assert_eq!(clip.fade_in, Duration::ZERO);
        assert_eq!(clip.fade_out, Duration::ZERO);
    }

    #[test]
    fn clip_with_fade_in_should_set_fade_in() {
        let clip = Clip::new("audio.wav").with_fade_in(Duration::from_secs(2));
        assert_eq!(clip.fade_in, Duration::from_secs(2));
        assert_eq!(clip.fade_out, Duration::ZERO);
    }

    #[test]
    fn clip_with_fade_out_should_set_fade_out() {
        let clip = Clip::new("audio.wav")
            .trim(Duration::ZERO, Duration::from_secs(10))
            .with_fade_out(Duration::from_secs(1));
        assert_eq!(clip.fade_out, Duration::from_secs(1));
        assert_eq!(clip.fade_in, Duration::ZERO);
    }

    #[test]
    fn clip_fade_in_and_fade_out_can_be_chained() {
        let clip = Clip::new("audio.wav")
            .trim(Duration::ZERO, Duration::from_secs(10))
            .with_fade_in(Duration::from_millis(500))
            .with_fade_out(Duration::from_millis(500));
        assert_eq!(clip.fade_in, Duration::from_millis(500));
        assert_eq!(clip.fade_out, Duration::from_millis(500));
    }

    #[test]
    fn clip_new_should_default_color_correction_to_neutral() {
        // A fresh clip carries no effects, so its chain is empty (neutral).
        let clip = Clip::new("video.mp4");
        assert!(clip.effects.is_empty());
        assert!(clip.video_effect_chain().is_empty());
    }

    #[test]
    fn clip_with_color_correction_should_set_a_color_correct_effect() {
        use crate::effect::{EffectKind, Param};
        let clip = Clip::new("scene.mp4").with_color_correction(0.1, 1.2, 0.9);
        let [effect] = clip.effects.as_slice() else {
            panic!("expected exactly one color-correct effect");
        };
        assert!(effect.enabled);
        let EffectKind::ColorCorrect {
            brightness,
            contrast,
            saturation,
            temperature,
            tint,
        } = &effect.kind
        else {
            panic!("expected a ColorCorrect effect");
        };
        assert_eq!(brightness.as_const(), Some(0.1_f32.into()));
        assert_eq!(contrast.as_const(), Some(1.2_f32.into()));
        assert_eq!(saturation.as_const(), Some(0.9_f32.into()));
        // with_color_correction leaves temperature/tint neutral.
        assert_eq!(temperature.as_const(), Some(0.0_f32.into()));
        assert_eq!(tint.as_const(), Some(0.0_f32.into()));
        assert!(matches!(brightness, Param::Const(_)));
    }

    #[test]
    fn clip_with_color_correction_should_replace_existing_effect() {
        let clip = Clip::new("scene.mp4")
            .with_color_correction(0.1, 1.2, 0.9)
            .with_color_correction(0.2, 1.0, 1.0);
        assert_eq!(
            clip.effects.len(),
            1,
            "the color-correct effect is replaced"
        );
        assert!(matches!(
            clip.video_effect_chain().as_slice(),
            [FilterStep::Eq { .. }]
        ));
    }

    #[test]
    fn video_effect_chain_should_surface_blur_and_animated_effects() {
        use std::time::Duration;

        use ff_filter::{Easing, Keyframe};

        use crate::effect::{ClipEffect, EffectKind, Param};

        // An animated parameter must reach the chain as the *Animated FilterStep
        // variant, and Blur must map to GBlur — end-to-end through video_effect_chain
        // (not just the isolated to_filter_step unit tests), in effects order.
        let track = AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear));
        let mut clip = Clip::new("v.mp4");
        clip.effects.push(ClipEffect::new(EffectKind::Blur {
            radius: Param::Const(2.0),
        }));
        clip.effects.push(ClipEffect::new(EffectKind::ColorCorrect {
            brightness: Param::Animated(track),
            contrast: Param::Const(1.0),
            saturation: Param::Const(1.0),
            temperature: Param::Const(0.0),
            tint: Param::Const(0.0),
        }));
        assert!(matches!(
            clip.video_effect_chain().as_slice(),
            [FilterStep::GBlur { .. }, FilterStep::EqAnimated { .. }]
        ));
    }

    #[test]
    fn clip_new_should_default_speed_to_one() {
        let clip = Clip::new("video.mp4");
        assert_eq!(clip.speed, 1.0);
    }

    #[test]
    fn clip_with_speed_should_set_speed() {
        let clip = Clip::new("video.mp4").with_speed(2.0);
        assert_eq!(clip.speed, 2.0);
    }

    #[test]
    fn clip_with_speed_slow_motion_should_set_speed() {
        let clip = Clip::new("video.mp4").with_speed(0.5);
        assert_eq!(clip.speed, 0.5);
    }

    #[test]
    fn clip_new_should_default_opacity_to_one() {
        let clip = Clip::new("video.mp4");
        assert_eq!(clip.opacity, 1.0);
    }

    #[test]
    fn clip_with_opacity_should_set_opacity() {
        let clip = Clip::new("overlay.mp4").with_opacity(0.5);
        assert_eq!(clip.opacity, 0.5);
    }

    #[test]
    fn clip_with_opacity_should_clamp_above_one() {
        let clip = Clip::new("overlay.mp4").with_opacity(1.5);
        assert_eq!(clip.opacity, 1.0);
    }

    #[test]
    fn clip_with_opacity_should_clamp_below_zero() {
        let clip = Clip::new("overlay.mp4").with_opacity(-0.5);
        assert_eq!(clip.opacity, 0.0);
    }

    #[test]
    fn clip_new_should_default_opacity_track_to_none() {
        let clip = Clip::new("video.mp4");
        assert!(clip.opacity_track.is_none());
    }

    #[test]
    fn clip_with_opacity_track_should_store_track() {
        use ff_filter::{AnimationTrack, Easing};
        let track = AnimationTrack::fade(
            0.0,
            1.0,
            Duration::ZERO,
            Duration::from_secs(1),
            Easing::Linear,
        );
        let clip = Clip::new("overlay.mp4").with_opacity_track(track);
        let stored = clip.opacity_track.expect("track stored");
        // Midpoint of a 0→1 linear ramp is 0.5.
        assert!((stored.value_at(Duration::from_millis(500)) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn clip_new_should_default_position_to_zero() {
        let clip = Clip::new("video.mp4");
        assert_eq!((clip.x, clip.y), (0.0, 0.0));
        assert!(clip.x_track.is_none() && clip.y_track.is_none());
    }

    #[test]
    fn clip_with_position_should_set_x_y() {
        let clip = Clip::new("pip.mp4").with_position(100.0, 50.0);
        assert_eq!((clip.x, clip.y), (100.0, 50.0));
    }

    #[test]
    fn clip_with_x_track_should_store_track() {
        use ff_filter::{AnimationTrack, Easing};
        let track = AnimationTrack::fade(
            0.0,
            640.0,
            Duration::ZERO,
            Duration::from_secs(2),
            Easing::Linear,
        );
        let clip = Clip::new("pip.mp4").with_x_track(track);
        let stored = clip.x_track.expect("x track stored");
        // Midpoint of a 0→640 linear sweep is 320.
        assert!((stored.value_at(Duration::from_secs(1)) - 320.0).abs() < 1e-9);
    }

    #[test]
    fn clip_new_should_default_scale_and_rotation() {
        let clip = Clip::new("video.mp4");
        assert!((clip.scale - 1.0).abs() < f64::EPSILON);
        assert!((clip.rotation - 0.0).abs() < f64::EPSILON);
        assert!(clip.scale_track.is_none() && clip.rotation_track.is_none());
    }

    #[test]
    fn clip_with_scale_should_set_scale() {
        let clip = Clip::new("pip.mp4").with_scale(0.5);
        assert!((clip.scale - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn clip_with_rotation_should_set_rotation() {
        let clip = Clip::new("pip.mp4").with_rotation(45.0);
        assert!((clip.rotation - 45.0).abs() < f64::EPSILON);
    }

    #[test]
    fn clip_with_scale_track_should_store_track() {
        use ff_filter::{AnimationTrack, Easing};
        let track = AnimationTrack::fade(
            1.0,
            2.0,
            Duration::ZERO,
            Duration::from_secs(2),
            Easing::Linear,
        );
        let clip = Clip::new("pip.mp4").with_scale_track(track);
        let stored = clip.scale_track.expect("scale track stored");
        // Midpoint of a 1→2 linear ramp is 1.5.
        assert!((stored.value_at(Duration::from_secs(1)) - 1.5).abs() < 1e-9);
    }

    #[test]
    fn clip_with_rotation_track_should_store_track() {
        use ff_filter::{AnimationTrack, Easing};
        let track = AnimationTrack::fade(
            0.0,
            90.0,
            Duration::ZERO,
            Duration::from_secs(2),
            Easing::Linear,
        );
        let clip = Clip::new("pip.mp4").with_rotation_track(track);
        let stored = clip.rotation_track.expect("rotation track stored");
        assert!((stored.value_at(Duration::from_secs(1)) - 45.0).abs() < 1e-9);
    }

    #[test]
    fn clip_new_should_default_fit_none() {
        let clip = Clip::new("a.mp4");
        assert_eq!(clip.fit, FitMode::None);
    }

    #[test]
    fn clip_with_fit_should_set_fit() {
        let clip = Clip::new("a.mp4").with_fit(FitMode::Fill);
        assert_eq!(clip.fit, FitMode::Fill);
    }

    #[test]
    fn clip_with_volume_track_should_store_track() {
        use ff_filter::{AnimationTrack, Easing};
        let track = AnimationTrack::fade(
            0.0,
            -12.0,
            Duration::ZERO,
            Duration::from_secs(2),
            Easing::Linear,
        );
        let clip = Clip::new("narration.wav").with_volume_track(track);
        let stored = clip.volume_track.expect("volume track stored");
        // Midpoint of a 0→-12 dB linear sweep is -6 dB.
        assert!((stored.value_at(Duration::from_secs(1)) - (-6.0)).abs() < 1e-9);
    }

    #[test]
    fn clip_new_should_default_pitch_to_zero() {
        let clip = Clip::new("a.wav");
        assert_eq!(clip.pitch, 0.0);
        assert!(clip.pitch_track.is_none());
    }

    #[test]
    fn clip_with_pitch_should_set_pitch() {
        let clip = Clip::new("a.wav").with_pitch(7.0);
        assert_eq!(clip.pitch, 7.0);
    }

    #[test]
    fn clip_with_pitch_track_should_store_track() {
        use ff_filter::{AnimationTrack, Easing};
        let track = AnimationTrack::fade(
            2.0,
            12.0,
            Duration::ZERO,
            Duration::from_secs(2),
            Easing::Linear,
        );
        let clip = Clip::new("a.wav").with_pitch_track(track);
        let stored = clip.pitch_track.expect("pitch track stored");
        // Midpoint of a 2→12 semitone linear sweep is 7.
        assert!((stored.value_at(Duration::from_secs(1)) - 7.0).abs() < 1e-9);
    }

    #[test]
    fn clip_new_should_default_composite_op_to_over() {
        use ff_filter::CompositeOp;
        let clip = Clip::new("video.mp4");
        assert_eq!(clip.composite_op, CompositeOp::Over);
    }

    #[test]
    fn clip_with_composite_op_should_set_composite_op() {
        use ff_filter::CompositeOp;
        let clip = Clip::new("overlay.mp4").with_composite_op(CompositeOp::Atop);
        assert_eq!(clip.composite_op, CompositeOp::Atop);
    }

    #[test]
    fn clip_blend_mode_and_composite_op_are_independent() {
        use ff_filter::{BlendMode, CompositeOp};
        let clip = Clip::new("overlay.mp4")
            .with_blend_mode(BlendMode::Multiply)
            .with_composite_op(CompositeOp::Atop);
        assert_eq!(clip.blend_mode, BlendMode::Multiply);
        assert_eq!(clip.composite_op, CompositeOp::Atop);
    }

    #[test]
    fn clip_new_should_default_blend_mode_to_normal() {
        use ff_filter::BlendMode;
        let clip = Clip::new("video.mp4");
        assert_eq!(clip.blend_mode, BlendMode::Normal);
    }

    #[test]
    fn clip_with_blend_mode_should_set_blend_mode() {
        use ff_filter::BlendMode;
        let clip = Clip::new("overlay.mp4").with_blend_mode(BlendMode::Multiply);
        assert_eq!(clip.blend_mode, BlendMode::Multiply);
    }

    #[test]
    fn clip_with_blend_mode_screen_should_set_blend_mode() {
        use ff_filter::BlendMode;
        let clip = Clip::new("overlay.mp4").with_blend_mode(BlendMode::Screen);
        assert_eq!(clip.blend_mode, BlendMode::Screen);
    }

    #[test]
    fn clip_new_source_should_be_a_file() {
        let clip = Clip::new("video.mp4");
        assert!(matches!(clip.source, ClipSource::File(_)));
        assert_eq!(clip.source_path().and_then(Path::to_str), Some("video.mp4"));
    }

    #[test]
    fn clip_text_source_should_be_a_text_variant() {
        let clip = Clip::text(TextSpec::new("hello"));
        match &clip.source {
            ClipSource::Text(spec) => assert_eq!(spec.text, "hello"),
            other => panic!("expected Text source, got {other:?}"),
        }
        assert_eq!(
            clip.source_path(),
            None,
            "generated source has no file path"
        );
    }

    #[test]
    fn clip_solid_source_should_be_a_solid_variant() {
        let clip = Clip::solid(Color::rgb(10, 20, 30));
        match &clip.source {
            ClipSource::Solid(color) => assert_eq!(*color, Color::rgb(10, 20, 30)),
            other => panic!("expected Solid source, got {other:?}"),
        }
        assert_eq!(
            clip.source_path(),
            None,
            "generated source has no file path"
        );
    }

    #[test]
    fn video_effect_chain_neutral_with_no_effects_should_be_empty() {
        let clip = Clip::new("v.mp4");
        assert!(clip.video_effect_chain().is_empty());
    }

    #[test]
    fn video_effect_chain_should_insert_eq_when_colour_corrected() {
        let clip = Clip::new("v.mp4").with_color_correction(0.1, 1.2, 0.9);
        assert!(matches!(
            clip.video_effect_chain().as_slice(),
            [FilterStep::Eq { .. }]
        ));
    }

    #[test]
    fn video_effect_chain_should_compile_raw_step_after_typed_effect() {
        // #1622 AC2: for the natural authoring order (typed effect, then a raw step)
        // the derived chain is unchanged from the pre-migration surface.
        let clip = Clip::new("v.mp4")
            .with_color_correction(0.1, 1.0, 1.0)
            .with_video_effect(FilterStep::Hue { degrees: 30.0 });
        assert!(matches!(
            clip.video_effect_chain().as_slice(),
            [FilterStep::Eq { .. }, FilterStep::Hue { .. }]
        ));
    }

    #[test]
    fn video_effect_chain_should_follow_effects_order() {
        // #1622: a raw step now renders in its position in `effects`. Authoring it
        // first puts it first — previously raw steps were forced after every typed
        // effect regardless of authoring order.
        let clip = Clip::new("v.mp4")
            .with_video_effect(FilterStep::Hue { degrees: 30.0 })
            .with_color_correction(0.1, 1.0, 1.0);
        assert!(matches!(
            clip.video_effect_chain().as_slice(),
            [FilterStep::Hue { .. }, FilterStep::Eq { .. }]
        ));
    }

    #[test]
    fn with_video_effect_should_append_a_raw_typed_effect() {
        // #1622: the escape hatch is a normal typed effect, so it is id-addressed and
        // can be toggled/reordered/removed through the `*Effect` commands.
        let clip = Clip::new("v.mp4").with_video_effect(FilterStep::HFlip);
        let [effect] = clip.effects.as_slice() else {
            panic!("expected exactly one effect");
        };
        assert!(effect.enabled);
        assert!(matches!(
            effect.kind,
            EffectKind::Raw {
                step: FilterStep::HFlip
            }
        ));
        // A disabled raw effect drops out of the chain like any other typed effect.
        let mut disabled = clip.clone();
        disabled.effects[0].enabled = false;
        assert!(disabled.video_effect_chain().is_empty());
    }

    #[test]
    fn video_effect_chain_should_exclude_audio_effects() {
        // #1712: one list holds both domains, so each chain must select its own.
        let clip = Clip::new("v.mp4")
            .with_color_correction(0.1, 1.0, 1.0)
            .with_audio_effect(FilterStep::Volume(-6.0));
        assert!(matches!(
            clip.video_effect_chain().as_slice(),
            [FilterStep::Eq { .. }]
        ));
        assert!(matches!(
            clip.audio_effect_chain().as_slice(),
            [FilterStep::Volume(_)]
        ));
    }

    #[test]
    fn audio_effect_chain_should_compile_audio_effects_in_order() {
        // Relative order within the audio domain is preserved even when video effects
        // are interleaved in the shared list.
        use crate::effect::{ClipEffect, EffectKind, Param};
        let mut clip = Clip::new("v.mp4").with_audio_effect(FilterStep::Volume(-6.0));
        clip.effects.push(ClipEffect::new(EffectKind::Blur {
            radius: Param::Const(2.0),
        }));
        clip.effects.push(ClipEffect::new(EffectKind::Volume {
            gain_db: Param::Const(3.0),
        }));
        let chain = clip.audio_effect_chain();
        assert_eq!(chain.len(), 2, "only the audio effects, in order");
        assert!(matches!(chain[0], FilterStep::Volume(db) if (db - (-6.0)).abs() < 1e-6));
        assert!(matches!(chain[1], FilterStep::Volume(db) if (db - 3.0).abs() < 1e-6));
    }

    #[test]
    fn with_audio_effect_should_append_an_audio_raw_typed_effect() {
        // #1712: the audio escape hatch is a normal typed effect (id-addressed,
        // toggleable) like the video one.
        let clip = Clip::new("v.mp4").with_audio_effect(FilterStep::Volume(-6.0));
        let [effect] = clip.effects.as_slice() else {
            panic!("expected exactly one effect");
        };
        assert!(effect.enabled);
        assert!(matches!(effect.kind, EffectKind::AudioRaw { .. }));
        let mut disabled = clip.clone();
        disabled.effects[0].enabled = false;
        assert!(disabled.audio_effect_chain().is_empty());
    }

    #[test]
    fn video_effect_chain_should_exclude_speed() {
        // Speed is a temporal step and is not part of the pixel-domain chain.
        let clip = Clip::new("v.mp4").with_speed(2.0);
        assert!(clip.video_effect_chain().is_empty());
    }

    #[test]
    fn apply_video_effects_should_return_frame_in_input_format() {
        // 4×4 RGBA (even dims for yuv420p); skip-guard on FFmpeg availability.
        let frame = VideoFrame::from_rgba(4, 4, vec![128u8; 4 * 4 * 4]).unwrap();
        let clip = Clip::new("v.mp4").with_color_correction(0.1, 1.1, 1.0);
        match clip.apply_video_effects(&frame) {
            Ok(out) => {
                assert_eq!(out.format(), PixelFormat::Rgba);
                assert_eq!(out.width(), 4);
                assert_eq!(out.height(), 4);
            }
            Err(e) => println!("Skipping: {e}"),
        }
    }

    #[test]
    fn video_effect_renderer_should_reuse_graph_across_frames() {
        // One renderer built once, fed several frames — exercises graph reuse
        // without rebuilding. Skip-guard on FFmpeg availability.
        let clip = Clip::new("v.mp4").with_color_correction(0.1, 1.1, 1.0);
        let mut renderer = match clip.video_effect_renderer(PixelFormat::Rgba) {
            Ok(r) => r,
            Err(e) => {
                println!("Skipping: {e}");
                return;
            }
        };
        for _ in 0..3 {
            let frame = VideoFrame::from_rgba(4, 4, vec![128u8; 4 * 4 * 4]).unwrap();
            match renderer.render(&frame) {
                Ok(out) => {
                    assert_eq!(out.format(), PixelFormat::Rgba);
                    assert_eq!(out.width(), 4);
                    assert_eq!(out.height(), 4);
                }
                Err(e) => {
                    println!("Skipping: {e}");
                    return;
                }
            }
        }
    }

    #[test]
    fn realtime_layer_should_map_clip_fields() {
        use ff_filter::BlendMode;
        let clip = Clip::new("v.mp4")
            .with_color_correction(0.1, 1.0, 1.0)
            .with_video_effect(FilterStep::Hue { degrees: 30.0 })
            .with_opacity(0.5)
            .with_blend_mode(BlendMode::Screen);
        let layer = clip.realtime_layer(640, 480, PixelFormat::Yuv420p);
        assert_eq!(layer.width, 640);
        assert_eq!(layer.height, 480);
        assert_eq!(layer.pixel_format, PixelFormat::Yuv420p);
        assert!(
            matches!(layer.opacity, ff_filter::AnimatedValue::Static(v) if (v - 0.5).abs() < 1e-6)
        );
        assert_eq!(layer.blend_mode, BlendMode::Screen);
        // The layer's effects are exactly `video_effect_chain()` (Eq + Hue).
        assert!(matches!(
            layer.effects.as_slice(),
            [FilterStep::Eq { .. }, FilterStep::Hue { .. }]
        ));
    }
}
