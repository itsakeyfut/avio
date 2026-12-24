//! Model-agnostic description of a timeline for the real-time preview runner.
//!
//! A [`Scene`] is the primitive seam between an editing engine and
//! [`SceneRunner`](super::runner::SceneRunner): it carries only the
//! model's primitivised fields (paths, durations, opacity, blend, animation
//! tracks), never the editing model itself. Resolving a `Scene` against the
//! media — probing for duration, audio presence, and frame size — happens in
//! [`ScenePlayer::open`](super::ScenePlayer::open), so a `Scene` re-derived on
//! every edit needs no re-probe and behaviour is preserved. An engine derives a
//! `Scene` from its own editing model; `Scene` is the only input the runner accepts.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ff_filter::{AnimatedValue, RealtimeLayerDescriptor, XfadeTransition};
use ff_format::{Color, TextSpec};

/// The video source backing a [`ScenePlacement`]: a decoded media file, or a
/// generated (solid-colour / text) source rendered without a file — the preview
/// counterpart of the engine's `ClipSource`. Generated sources are produced by
/// `ff-filter`'s `SolidSource` / `TextSource` (the same `color` / `drawtext`
/// filters the export path uses), so preview matches export.
// PartialEq only: a shape's coordinates are floats.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SceneSource {
    /// A decoded media file at this path.
    File(PathBuf),
    /// A solid-colour fill for the whole canvas.
    Solid(Color),
    /// A text/title overlay rendered by `drawtext`.
    Text(TextSpec),
    /// A vector shape, drawn by [`ShapeSpec::rasterize`](ff_format::ShapeSpec::rasterize) at canvas size: the raster
    /// the export composites, so the two agree (#1906).
    Shape(ff_format::ShapeSpec),
}

impl SceneSource {
    /// The file path when this is a [`File`](Self::File) source, else `None`
    /// (a generated source has no path). Used by the file-only open path.
    #[must_use]
    pub fn as_file(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path.as_path()),
            Self::Solid(_) | Self::Text(_) | Self::Shape(_) => None,
        }
    }
}

/// A whole timeline's worth of playback work, described without the editing model.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Scene {
    /// Presentation frame rate. Clamped to at least `1.0` by the runner.
    pub fps: f64,
    /// Explicit output canvas `(width, height)`, or `None` to size from the base track.
    pub canvas: Option<(u32, u32)>,
    /// Optional timeline-global `lavfi` filtergraph string (e.g.
    /// `color=s=1920x1080:c=black@0.0,drawtext=text='Title'`) generated and composited
    /// as the **topmost** video layer, matching the export path. `None` = no overlay.
    pub lavfi_overlay: Option<String>,
    /// Video tracks, composited bottom-up: index `0` is the V1 base, `1..` are overlays.
    pub video_tracks: Vec<SceneVideoTrack>,
    /// Dedicated audio-only tracks (A1, A2, …).
    pub audio_tracks: Vec<SceneAudioTrack>,
}

/// One video track: an ordered list of clip placements along the timeline. The
/// track's index in [`Scene::video_tracks`] is its compositing order (`0` = base).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SceneVideoTrack {
    /// Placements in timeline order.
    pub placements: Vec<ScenePlacement>,
}

/// One video clip placed on the timeline.
///
/// Fields are pre-resolved model projections (e.g. `in_point` defaulted, `speed`
/// clamped, `xfade_dur` computed); media-dependent resolution (the effective
/// clip duration when `out_point` is `None`) is done by the runner at open time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ScenePlacement {
    /// Video source: a media file, or a generated (solid/text) source.
    pub source: SceneSource,
    /// Global timeline position where this placement starts.
    pub offset: Duration,
    /// Where playback starts in the source (`Clip::in_point`, defaulted to zero),
    /// measured from the file's first frame: the runner adds the file's start time
    /// before comparing it with frame timestamps.
    pub in_point: Duration,
    /// Where playback ends in the source (`None` = play to EOF), measured as
    /// `in_point` is.
    pub out_point: Option<Duration>,
    /// Playback speed multiplier (`1.0` = normal), clamped to at least `0.01`.
    pub speed: f64,
    /// Crossfade duration from the previous placement into this one. Meaningful on
    /// the V1 base track only; `Duration::ZERO` = hard cut.
    pub xfade_dur: Duration,
    /// The `xfade` transition kind for this crossfade (V1 base track only). `None`
    /// when there is no transition; the runner defaults to `Fade` if a duration is
    /// set without a kind.
    pub xfade_kind: Option<XfadeTransition>,
    /// How far past `out_point` this placement may keep producing **video**, to feed
    /// the crossfade into the *next* placement. `Duration::ZERO` = not at all.
    ///
    /// A transition occupies the incoming placement head and blends it against these
    /// frames, so the outgoing placement has to survive that window without being
    /// lengthened: `out_point` stays where it is (it bounds this placement audio and
    /// its timeline extent), and only the video decode runs on.
    ///
    /// **Timeline time**, like `xfade_dur` — the runner converts to source time with
    /// `speed` where it compares against a source PTS.
    pub video_handle: Duration,
    /// Per-clip opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// The dimension-free compositing description (effects, blend, position, and the
    /// opacity/position animation tracks). The runner realises it per frame via
    /// [`RealtimeLayer::with_dimensions`](ff_filter::RealtimeLayer::with_dimensions).
    pub layer: RealtimeLayerDescriptor,
    /// Audio fade-in duration (`Duration::ZERO` = none).
    pub fade_in: Duration,
    /// Audio fade-out duration (`Duration::ZERO` = none).
    pub fade_out: Duration,
    /// Resolved audio gain (dB), static or animated. A static value is applied once at
    /// open; an animated one is evaluated per tick.
    pub volume: AnimatedValue<f64>,
    /// Per-clip audio pitch shift in semitones (`0.0` = none). A set `pitch_track`
    /// is evaluated at its `t=0` value (static); the preview applies
    /// it duration-preserving, matching the export shift at the model level.
    pub pitch: f64,
    /// Resolved stereo pan (`-1.0` left .. `+1.0` right, `0.0` center), static or
    /// animated. Applied once at open at its `t=0` value; per-sample pan automation
    /// is a deferred capability, so an animated pan uses its initial value (matching
    /// the export mixer).
    pub pan: AnimatedValue<f64>,
    /// The colour range to read the source as, in place of what its file records;
    /// `None` reads the file's own.
    pub source_range: Option<ff_format::ColorRange>,
    /// The YCbCr matrix to read the source with, in place of what its file records;
    /// `None` reads the file's own, and an untagged file by its height (#1986).
    pub source_matrix: Option<ff_format::ColorSpace>,
    /// Set to place the file's frames by index, frame `n` at `n / rate`, whatever
    /// its own timestamps; `in_point` and `out_point` are then on that clock and the
    /// sound is stretched to start and end with the picture (#1988).
    pub frame_index_rate: Option<f64>,
    /// The source channels, counted from zero, fed to the clip sound's left and
    /// right, each at full level; `None` plays the file's channels mixed to stereo.
    /// The track is then stereo, and its pan a balance, as the export mixes it
    /// (#2004).
    pub channel_route: Option<(u16, u16)>,
}

/// One dedicated audio-only track (A1, A2, …).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SceneAudioTrack {
    /// Placements in timeline order.
    pub placements: Vec<SceneAudioPlacement>,
}

/// One audio-only clip placed on the timeline.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SceneAudioPlacement {
    /// Source media path.
    pub source: PathBuf,
    /// Global timeline position where this placement starts.
    pub offset: Duration,
    /// Where playback starts in the source (defaulted to zero), measured from the
    /// file's first frame.
    pub in_point: Duration,
    /// Where playback ends in the source (`None` = play to EOF), measured as
    /// `in_point` is.
    pub out_point: Option<Duration>,
    /// Playback speed multiplier (`1.0` = normal), clamped to at least `0.01`,
    /// applied by resampling.
    pub speed: f64,
    /// Audio fade-in duration (`Duration::ZERO` = none).
    pub fade_in: Duration,
    /// Audio fade-out duration (`Duration::ZERO` = none).
    pub fade_out: Duration,
    /// Resolved audio gain (dB), static or animated. A static value is applied once at
    /// open; an animated one is evaluated per tick.
    pub volume: AnimatedValue<f64>,
    /// Per-clip audio pitch shift in semitones (`0.0` = none). A set `pitch_track`
    /// is evaluated at its `t=0` value (static); the preview applies
    /// it duration-preserving, matching the export shift at the model level.
    pub pitch: f64,
    /// Resolved stereo pan (`-1.0` left .. `+1.0` right, `0.0` center), static or
    /// animated. Applied once at open at its `t=0` value; per-sample pan automation
    /// is a deferred capability, so an animated pan uses its initial value (matching
    /// the export mixer).
    pub pan: AnimatedValue<f64>,
    /// As [`ScenePlacement::frame_index_rate`]: the file's sound is stretched as the
    /// picture of a clip placed by frame index would be.
    pub frame_index_rate: Option<f64>,
    /// The source channels, counted from zero, fed to the clip sound's left and
    /// right, each at full level; `None` plays the file's channels mixed to stereo.
    /// The track is then stereo, and its pan a balance, as the export mixes it
    /// (#2004).
    pub channel_route: Option<(u16, u16)>,
}

impl Scene {
    /// Creates an empty scene presented at `fps` frames per second.
    ///
    /// The other fields start empty: `canvas` and `lavfi_overlay` `None`, and no
    /// video or audio tracks. Assign or push to change them.
    ///
    /// # Examples
    ///
    /// ```
    /// use ff_preview::Scene;
    ///
    /// let mut scene = Scene::new(30.0);
    /// scene.canvas = Some((1920, 1080));
    /// assert!(scene.video_tracks.is_empty());
    /// ```
    #[must_use]
    pub fn new(fps: f64) -> Self {
        Self {
            fps,
            canvas: None,
            lavfi_overlay: None,
            video_tracks: Vec::new(),
            audio_tracks: Vec::new(),
        }
    }
}

impl SceneVideoTrack {
    /// Creates a video track from its placements, in timeline order.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ff_preview::{ScenePlacement, SceneSource, SceneVideoTrack};
    ///
    /// let clip = ScenePlacement::new(SceneSource::File("a.mp4".into()), Duration::ZERO);
    /// let track = SceneVideoTrack::new(vec![clip]);
    /// assert_eq!(track.placements.len(), 1);
    /// ```
    #[must_use]
    pub fn new(placements: Vec<ScenePlacement>) -> Self {
        Self { placements }
    }
}

impl ScenePlacement {
    /// Creates a placement that plays `source` from its start, at normal speed,
    /// beginning at `offset` on the timeline.
    ///
    /// The other fields start neutral: `in_point` zero, `out_point` `None` (play to
    /// the end), `speed` `1.0`, no crossfade (`xfade_dur` zero, `xfade_kind` `None`,
    /// `video_handle` zero), `opacity` `1.0`, a [`RealtimeLayerDescriptor::default`]
    /// layer, no fades, `volume` `0.0` dB, `pitch` `0.0`, `pan` `0.0`, and
    /// `source_range`, `source_matrix`, `frame_index_rate` and `channel_route` `None`.
    /// Assign a field to change it.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ff_preview::{ScenePlacement, SceneSource};
    ///
    /// let mut clip =
    ///     ScenePlacement::new(SceneSource::File("a.mp4".into()), Duration::from_secs(2));
    /// clip.out_point = Some(Duration::from_secs(5));
    /// assert_eq!(clip.speed, 1.0);
    /// ```
    #[must_use]
    pub fn new(source: SceneSource, offset: Duration) -> Self {
        Self {
            source,
            offset,
            in_point: Duration::ZERO,
            out_point: None,
            speed: 1.0,
            xfade_dur: Duration::ZERO,
            xfade_kind: None,
            video_handle: Duration::ZERO,
            opacity: 1.0,
            layer: RealtimeLayerDescriptor::default(),
            fade_in: Duration::ZERO,
            fade_out: Duration::ZERO,
            volume: AnimatedValue::Static(0.0),
            pitch: 0.0,
            pan: AnimatedValue::Static(0.0),
            source_range: None,
            source_matrix: None,
            frame_index_rate: None,
            channel_route: None,
        }
    }
}

impl SceneAudioTrack {
    /// Creates an audio-only track from its placements, in timeline order.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ff_preview::{SceneAudioPlacement, SceneAudioTrack};
    ///
    /// let clip = SceneAudioPlacement::new("music.wav".into(), Duration::ZERO);
    /// let track = SceneAudioTrack::new(vec![clip]);
    /// assert_eq!(track.placements.len(), 1);
    /// ```
    #[must_use]
    pub fn new(placements: Vec<SceneAudioPlacement>) -> Self {
        Self { placements }
    }
}

impl SceneAudioPlacement {
    /// Creates a placement that plays `source` from its start, at normal speed,
    /// beginning at `offset` on the timeline.
    ///
    /// The other fields start neutral: `in_point` zero, `out_point` `None` (play to
    /// the end), `speed` `1.0`, no fades, `volume` `0.0` dB, `pitch` `0.0`, `pan`
    /// `0.0`, and `frame_index_rate` and `channel_route` `None`. Assign a field to
    /// change it.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use ff_filter::AnimatedValue;
    /// use ff_preview::SceneAudioPlacement;
    ///
    /// let mut clip = SceneAudioPlacement::new("music.wav".into(), Duration::from_secs(1));
    /// clip.volume = AnimatedValue::Static(-3.0);
    /// assert!(clip.out_point.is_none());
    /// ```
    #[must_use]
    pub fn new(source: PathBuf, offset: Duration) -> Self {
        Self {
            source,
            offset,
            in_point: Duration::ZERO,
            out_point: None,
            speed: 1.0,
            fade_in: Duration::ZERO,
            fade_out: Duration::ZERO,
            volume: AnimatedValue::Static(0.0),
            pitch: 0.0,
            pan: AnimatedValue::Static(0.0),
            frame_index_rate: None,
            channel_route: None,
        }
    }
}
