//! Timeline data type for multi-track composition.
//!
//! This module provides [`Timeline`] and [`TimelineBuilder`], which represent
//! an ordered layout of [`Clip`] instances across video and audio tracks.
//! `Timeline` holds no `FFmpeg` context; all rendering is done in
//! [`Timeline::render()`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ff_decode::VideoDecoder;
use ff_encode::VideoEncoder;
use ff_filter::{
    AnimationTrack, FilterGraph, FilterStep, MultiTrackAudioMixer, MultiTrackComposer, ProxySource,
    VideoLayer,
};
use ff_format::{
    AudioFrame, Beats, ChannelLayout, Color, Rational, Tempo, Timecode, TimecodeError, Timestamp,
};

use crate::clip::Clip;
use crate::derive;
use crate::edit::Command;
use crate::error::TimelineError;
use crate::ids::{ClipId, EffectId, TrackId, TrackKind};
use crate::interpretation::Interpretation;
use crate::marker::Marker;
use crate::source_use::{SourceRole, SourceUse};
use crate::track::{AudioProperty, Track, VideoProperty};
use ff_pipeline::EncoderConfig;
use ff_pipeline::Progress;

/// The frame rate a timeline falls back to when nothing sets one and there is no file to
/// probe. Thirty exactly rather than 29.97: a default should be the simple rate, not a
/// broadcast one nobody asked for.
const DEFAULT_FRAME_RATE: Rational = Rational::new(30, 1);
use ff_pipeline::pipeline::hwaccel_to_hardware_encoder;

/// An ordered layout of [`Clip`] instances across video and audio tracks.
///
/// `Timeline` is a plain Rust value type — it holds no `FFmpeg` context.
/// All rendering happens in [`Timeline::render()`].
///
/// # Construction
///
/// Use [`Timeline::builder()`] to obtain a [`TimelineBuilder`].
///
/// # Examples
///
/// ```
/// use avio::{Clip, Timeline};
/// use std::time::Duration;
///
/// let clip = Clip::new("intro.mp4")
///     .trim(Duration::from_secs(0), Duration::from_secs(5));
///
/// let result = Timeline::builder()
///     .canvas(1920, 1080)
///     .frame_rate(30.into())
///     .video_track(vec![clip])
///     .build();
///
/// assert!(result.is_ok());
/// ```
///
/// # Saving a timeline
///
/// Under the `serde` feature this type serialises, and that output is the **payload** of
/// a project file rather than a project file itself: it carries no format version, so
/// nothing reading it later can know which release wrote it.
/// [`Project`](crate::Project) is what writes and reads a project, and it puts the
/// version in an envelope around this model. A bare serialised `Timeline` still loads,
/// as format version 0, because that is what every document written before the envelope
/// existed looks like (#1905).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Timeline {
    pub(crate) canvas_width: u32,
    pub(crate) canvas_height: u32,
    /// `true` when the caller set the canvas via [`TimelineBuilder::canvas`] (as
    /// opposed to it being auto-probed from the first clip). Lets consumers such
    /// as the real-time preview know a deliberate output aspect was requested.
    pub(crate) canvas_explicit: bool,
    pub(crate) frame_rate: Rational,
    /// The tempo musical positions are counted against, when the project has one.
    ///
    /// `None` for an edit that is not music-driven, which is most of them. Optional rather
    /// than defaulted: a beat-addressed command on a timeline with no tempo is refused,
    /// because guessing one would place a clip somewhere the caller did not ask for.
    ///
    /// **The `Option` is also why the project format did not have to move for this field.**
    /// `serde` treats a missing field for an `Option` as `None` on its own, so a document
    /// written before the field existed deserialises unchanged; a required field would be
    /// a missing-field error and need a migration step. No `serde(default)` attribute is
    /// involved, and adding one would be inert: the fixture test
    /// `a_document_written_before_the_tempo_existed_should_load_without_one` passes with
    /// and without it, which is how this was established (#1914).
    pub(crate) tempo: Option<Tempo>,
    /// The colour behind every track, where nothing is drawn; `None` is black.
    ///
    /// It is also what a blend mode reads where nothing lies beneath its layer: a
    /// `Multiply` layer over an empty region renders as the layer times this colour on
    /// both export routes (#1783). An `Option` for the reason `tempo` is one: a project
    /// written before the field existed loads as `None`, which renders as it always did.
    pub(crate) background: Option<Color>,
    /// `video_tracks[track_idx].clips[clip_idx]`; track 0 = bottom layer.
    pub(crate) video_tracks: Vec<Track>,
    pub(crate) audio_tracks: Vec<Track>,
    /// Next [`ClipId`](crate::ClipId) value to hand out. Monotonic, never reused;
    /// stamped onto clips as they are added. `1` for a fresh document (`0` = unset).
    pub(crate) next_clip_id: u64,
    /// Next [`TrackId`](crate::TrackId) value to hand out (see `next_clip_id`).
    pub(crate) next_track_id: u64,
    /// Next [`MarkerId`](crate::MarkerId) value to hand out (see `next_clip_id`).
    pub(crate) next_marker_id: u64,
    /// Next [`GroupId`](crate::GroupId) value to hand out (see `next_clip_id`).
    pub(crate) next_group_id: u64,
    /// Next [`EffectId`](crate::EffectId) value to hand out (see `next_clip_id`).
    /// Document-wide: effect ids are unique across all clips.
    pub(crate) next_effect_id: u64,
    /// Editorial markers on the timeline. Metadata only — they do not affect
    /// derivation, render, or preview. Addressed by [`MarkerId`](crate::MarkerId).
    pub(crate) markers: Vec<Marker>,
    /// Optional `lavfi` filtergraph string composited as the topmost video layer.
    ///
    /// When set, a [`VideoLayer`] whose source is
    /// [`LayerSource::Lavfi`](ff_filter::LayerSource) is added above all regular
    /// video tracks. Use `FFmpeg` `drawtext` syntax to render text titles:
    ///
    /// ```text
    /// color=s=1920x1080:c=black@0.0,drawtext=text='Hello':fontsize=48:fontcolor=white
    /// ```
    pub(crate) lavfi_overlay: Option<String>,
    /// Timeline-level (master bus) audio effect chain applied to the final mix on
    /// render. Empty by default (no processing).
    ///
    /// Applied after the multi-track mix, so it operates on the whole program's
    /// audio — the natural place for loudness normalization
    /// ([`FilterStep::LoudnessNormalize`]). Per-track (pre-mix) effects are a
    /// separate feature (see issue #1446).
    ///
    /// Persisted by the `serde` feature (#1452). Compositor-internal steps
    /// (`Blend` / `Composite` / `AlphaMatte`) are not serialized.
    pub(crate) audio_filter: Vec<FilterStep>,
}

impl Timeline {
    /// Returns a new [`TimelineBuilder`].
    pub fn builder() -> TimelineBuilder {
        TimelineBuilder::new()
    }

    /// Returns the canvas width in pixels.
    pub fn canvas_width(&self) -> u32 {
        self.canvas_width
    }

    /// Returns the canvas height in pixels.
    pub fn canvas_height(&self) -> u32 {
        self.canvas_height
    }

    /// Returns the canvas dimensions **only when explicitly set** via
    /// [`TimelineBuilder::canvas`], or `None` when they were auto-probed from the
    /// first clip. Rendering does not consult this: every route places layers on
    /// [`canvas_width`](Self::canvas_width) x [`canvas_height`](Self::canvas_height)
    /// whichever way it was chosen. It tells an application whether the
    /// size was the author's decision or a default it may want to confirm.
    pub fn explicit_canvas(&self) -> Option<(u32, u32)> {
        if self.canvas_explicit {
            Some((self.canvas_width, self.canvas_height))
        } else {
            None
        }
    }

    /// Returns the output frame rate, as the ratio it was authored as.
    ///
    /// A ratio rather than a decimal because the broadcast rates are not decimals:
    /// `30000/1001` is not any `f64` spelled `29.97`, and a model that cannot tell them
    /// apart cannot say which frame a position falls on (#1947).
    ///
    /// # Converting to a decimal
    ///
    /// `as_f64()` is the right thing to do at a boundary, and `avio` does it at every
    /// one: the encoder, the filter graph and the GPU route all take an `f64`. **That
    /// loses nothing for frame arithmetic**, which is worth stating because the opposite
    /// looks true. An `f64` carries 52 bits of mantissa, and both a nanosecond count and
    /// a frame index sit far inside exact-integer range, so the product is nowhere near
    /// half a frame out. `tests/frame_rate_round_trip.rs` holds this: a frame survives the
    /// trip to a `Duration` and back through the decimal, at every rate, including ten
    /// million frames in.
    ///
    /// What the ratio buys is knowing *which* rate this is, not arithmetic the decimal
    /// gets wrong. The one rule the decimal does depend on is **rounding** the reverse
    /// conversion rather than truncating it, which the same test pins: flooring loses
    /// frames at every rate, 25 and 50 included, because converting a position into a
    /// `Duration` is itself inexact.
    pub fn frame_rate(&self) -> Rational {
        self.frame_rate
    }

    /// Which output frame `position` falls on.
    ///
    /// The same rule the export places a clip by, so a host and the render agree about
    /// where a frame is. Rounds to the nearest frame rather than truncating, and that is
    /// load-bearing: converting a position into a `Duration` is inexact at every rate, so
    /// truncating loses frames even at 25 and 50 fps where one frame is a whole number of
    /// nanoseconds. `ff_format`'s `time` module documents the measurement.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use avio::{Clip, Timeline};
    /// use ff_format::Rational;
    ///
    /// let timeline = Timeline::builder()
    ///     .canvas(640, 360)
    ///     .frame_rate(Rational::new(30_000, 1001))
    ///     .video_track(vec![Clip::new("a.mp4")])
    ///     .build()
    ///     .unwrap();
    ///
    /// assert_eq!(timeline.frame_at(Duration::from_secs(1)), 30);
    /// assert_eq!(timeline.position_of_frame(30), Duration::from_nanos(1_001_000_000));
    /// ```
    #[must_use]
    pub fn frame_at(&self, position: Duration) -> u64 {
        Timestamp::from_duration(position, self.frame_rate.invert())
            .as_frame_number_rational(self.frame_rate)
    }

    /// Where frame `frame` starts.
    ///
    /// The inverse of [`frame_at`](Self::frame_at): every frame this returns a position
    /// for reads back as itself.
    #[must_use]
    pub fn position_of_frame(&self, frame: u64) -> Duration {
        Timestamp::from_frame_number(frame, self.frame_rate).as_duration()
    }

    /// The tempo musical positions are counted against, if this project has one.
    #[must_use]
    pub const fn tempo(&self) -> Option<Tempo> {
        self.tempo
    }

    /// The colour behind every track, or `None` for black. See
    /// [`TimelineBuilder::background`].
    #[must_use]
    pub const fn background(&self) -> Option<Color> {
        self.background
    }

    /// Where `beat` falls on the timeline, or `None` when there is no tempo.
    ///
    /// # The picture is on the frame and the sound is on the beat
    ///
    /// Worth reading before measuring an export, because the split looks like a defect the
    /// first time it is seen. A beat almost never lands on a frame boundary. At 174 BPM and
    /// 29.97 fps:
    ///
    /// | beat | position | nearest frame | picture lands at | offset |
    /// |---|---|---|---|---|
    /// | 1 | 344.828 ms | 10 | 333.667 ms | -11.161 ms |
    /// | 2 | 689.655 ms | 21 | 700.700 ms | +11.045 ms |
    /// | 16 | 5517.241 ms | 165 | 5505.500 ms | -11.741 ms |
    ///
    /// A clip's **picture** is quantised to the output frame grid, so it can be up to half
    /// a frame from the beat: **16.68 ms** at 29.97 fps. Its **sound** is placed within one
    /// sample, **0.0208 ms** at 48 kHz. That is a factor of 800, and both halves are
    /// correct: a frame cannot be shown between frames, and there is no reason to move the
    /// audio off the beat to match the picture.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use avio::{Beats, Clip, Rational, Tempo, Timeline};
    ///
    /// let timeline = Timeline::builder()
    ///     .canvas(640, 360)
    ///     .frame_rate(Rational::new(30, 1))
    ///     .tempo(Tempo::new(Rational::new(174, 1)).unwrap())
    ///     .video_track(vec![Clip::new("a.mp4")])
    ///     .build()
    ///     .unwrap();
    ///
    /// let beat_one = timeline.position_of_beat(Beats::new(Rational::new(1, 1))).unwrap();
    /// assert_eq!(beat_one, Duration::from_nanos(344_827_586));
    /// ```
    #[must_use]
    pub fn position_of_beat(&self, beat: Beats) -> Option<Duration> {
        self.tempo.map(|t| t.position_of(beat))
    }

    /// Which beat `position` falls on, rounded to the nearest `1/subdivision`.
    ///
    /// `None` without a tempo, and `None` where the count is not representable or
    /// `subdivision` is zero; [`Tempo::beat_at`] documents why the grid is a parameter.
    #[must_use]
    pub fn beat_at(&self, position: Duration, subdivision: u32) -> Option<Beats> {
        self.tempo.and_then(|t| t.beat_at(position, subdivision))
    }

    /// The timecode of `position`, written against this timeline's rate.
    ///
    /// Drop-frame wherever the rate defines it, which is what a delivery specification
    /// means by a timecode at 29.97. [`Timecode`] carries the rules.
    ///
    /// # Errors
    ///
    /// [`TimecodeError::UnusableRate`](ff_format::TimecodeError::UnusableRate) when the
    /// timeline's rate cannot name a frame. `build` refuses such a rate, so this is
    /// unreachable through the builder and is returned rather than panicking because
    /// `Timeline`'s fields are also reachable by deserialising a document.
    pub fn timecode_at(&self, position: Duration) -> Result<Timecode, TimecodeError> {
        Timecode::at(self.frame_at(position), self.frame_rate)
    }

    /// Returns a slice of all video tracks.
    pub fn video_tracks(&self) -> &[Track] {
        &self.video_tracks
    }

    /// Returns a slice of all audio tracks.
    pub fn audio_tracks(&self) -> &[Track] {
        &self.audio_tracks
    }

    /// Which kind of media the track with `id` carries, or `None` if there is no
    /// such track.
    ///
    /// The kind is which list holds the track, not a field on it, so this is the way
    /// to ask. A host needs the answer for the same reason the edit path does: to
    /// know whether a drop target can serve a clip before offering it
    /// ([`ClipSource::serves_track_kind`](crate::ClipSource::serves_track_kind)).
    #[must_use]
    pub fn track_kind(&self, id: TrackId) -> Option<TrackKind> {
        if self.video_tracks.iter().any(|tr| tr.id == id) {
            return Some(TrackKind::Video);
        }
        if self.audio_tracks.iter().any(|tr| tr.id == id) {
            return Some(TrackKind::Audio);
        }
        None
    }

    /// Builds the edit that replaces `old` with `new` in every clip that plays `old`,
    /// as one [`Command::Batch`] of [`Command::ReplaceSource`], so a file is swapped
    /// once and undone once (#1894).
    ///
    /// A clip that uses `old` as its proxy keeps its source and is left alone. A
    /// clip on a locked track fails the whole batch, as any edit to it would.
    /// Performs no I/O; whether `new` covers each clip's trim is checked when the
    /// timeline renders.
    #[must_use]
    pub fn replace_source(&self, old: &Path, new: impl Into<PathBuf>) -> Command {
        let new = crate::clip::ClipSource::File(new.into());
        Command::Batch(
            self.find_source_uses(old)
                .into_iter()
                .filter(|u| u.role == SourceRole::ActiveSource)
                .map(|u| Command::ReplaceSource {
                    clip: u.clip,
                    source: new.clone(),
                })
                .collect(),
        )
    }

    /// Builds the edit that sets `interpretation` on every clip whose source is
    /// `path`, as one [`Command::Batch`], so a file is corrected once and undone once
    /// (#1978).
    ///
    /// Only clips that decode `path` as their source change: one that uses it as a
    /// proxy reads its own source. A clip on a locked track fails the whole batch, as
    /// any edit to it would. Performs no I/O.
    #[must_use]
    pub fn interpret_source(&self, path: &Path, interpretation: Interpretation) -> Command {
        Command::Batch(
            self.find_source_uses(path)
                .into_iter()
                .filter(|u| u.role == SourceRole::ActiveSource)
                .map(|u| Command::SetInterpretation {
                    clip: u.clip,
                    interpretation,
                })
                .collect(),
        )
    }

    /// Returns every clip that references `path` as its active source or proxy.
    ///
    /// Includes clips on disabled or muted tracks: a clip on an inactive track is still
    /// a reference — relinking it without knowing it exists is the damage this API
    /// exists to prevent.
    ///
    /// The walk is in track order (video tracks, then audio tracks) and within each
    /// track in clip order. Performs no I/O; `path` need not exist on disk.
    pub fn find_source_uses(&self, path: &Path) -> Vec<SourceUse> {
        let mut uses = Vec::new();
        for (tracks, kind) in [
            (self.video_tracks.as_slice(), TrackKind::Video),
            (self.audio_tracks.as_slice(), TrackKind::Audio),
        ] {
            for track in tracks {
                for clip in &track.clips {
                    if clip.source_path() == Some(path) {
                        uses.push(SourceUse {
                            clip: clip.id,
                            track: track.id,
                            track_kind: kind,
                            role: SourceRole::ActiveSource,
                        });
                    }
                    if clip.proxy.as_deref() == Some(path) {
                        uses.push(SourceUse {
                            clip: clip.id,
                            track: track.id,
                            track_kind: kind,
                            role: SourceRole::Proxy,
                        });
                    }
                }
            }
        }
        uses
    }

    /// Returns every distinct file-backed path this timeline references — active
    /// sources and proxies — each exactly once, in walk order (video tracks first,
    /// then audio; clips in track order).
    ///
    /// Performs no I/O; non-existent paths are included.
    pub fn distinct_sources(&self) -> Vec<PathBuf> {
        let mut seen = std::collections::HashSet::new();
        let mut order = Vec::new();
        for (tracks, _kind) in [
            (self.video_tracks.as_slice(), TrackKind::Video),
            (self.audio_tracks.as_slice(), TrackKind::Audio),
        ] {
            for track in tracks {
                for clip in &track.clips {
                    for path in clip.source_path().into_iter().chain(clip.proxy.as_deref()) {
                        if seen.insert(path.to_path_buf()) {
                            order.push(path.to_path_buf());
                        }
                    }
                }
            }
        }
        order
    }

    /// Returns the timeline's editorial markers.
    pub fn markers(&self) -> &[Marker] {
        &self.markers
    }

    /// Renders the timeline to an output file.
    ///
    /// Convenience wrapper around [`render_with_progress`](Self::render_with_progress)
    /// that discards progress notifications.
    ///
    /// # Output settings
    ///
    /// Where the [`EncoderConfig`] leaves a setting unset, the render chooses it:
    ///
    /// - audio at 48 kHz, in stereo (#1823); a layout other than the sources' is a
    ///   mix to it, so a downmix or upmix happens only when one is asked for;
    /// - the video tagged BT.709 primaries, transfer and matrix, and limited range
    ///   for YUV output (#1888), since every source is converted to BT.709 limited
    ///   range on the way in.
    ///
    /// A colour tag other than BT.709 is refused, because the pixels are BT.709.
    ///
    /// # Errors
    ///
    /// - [`TimelineError::ClipNotFound`] — a clip's source file is missing
    /// - [`TimelineError::TrimOutBeforeIn`]: a clip on an active track has its
    ///   out-point before its in-point
    /// - [`TimelineError::Encode`] — encoder failure
    /// - [`TimelineError::Filter`] — filter graph construction failure
    /// - [`TimelineError::EmptyOutput`]: the render wrote nothing usable, which
    ///   includes a timeline whose tracks hold no clips: it is refused rather than
    ///   written as an empty file
    /// - [`TimelineError::TimelineRenderFailed`] — other structural failure
    pub fn render(
        self,
        output: impl AsRef<Path>,
        config: EncoderConfig,
    ) -> Result<(), TimelineError> {
        self.render_inner(output, config, |_| true, false)
    }

    /// Like [`render`](Self::render) but forces the CPU `MultiTrackComposer` export
    /// path, bypassing the GPU export even when an adapter is available.
    ///
    /// This is the force-CPU override of the GPU-default export; the output is
    /// identical in shape to [`render`](Self::render). Without the `gpu` feature it
    /// is behaviourally identical to [`render`](Self::render).
    ///
    /// # Errors
    ///
    /// Same as [`render`](Self::render).
    pub fn render_forcing_cpu(
        self,
        output: impl AsRef<Path>,
        config: EncoderConfig,
    ) -> Result<(), TimelineError> {
        self.render_inner(output, config, |_| true, true)
    }

    /// Renders the timeline to an output file, invoking `on_progress` after
    /// each encoded video frame.
    ///
    /// Track-level automation (see [`Track::automation`](crate::Track::automation),
    /// set via [`TimelineBuilder::video_animation`] / [`TimelineBuilder::audio_animation`])
    /// is forwarded to the corresponding
    /// [`VideoLayer`] / [`AudioTrack`](ff_filter::AudioTrack) fields before the filter graphs are built.
    ///
    /// `on_progress` receives a [`Progress`] reference after every video frame.
    /// Returning `false` cancels the render and returns
    /// [`TimelineError::Cancelled`]. Audio-only timelines do not invoke the
    /// callback (there are no video frames to report).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let timeline = Timeline::builder()
    ///     .canvas(1920, 1080)
    ///     .frame_rate(30.into())
    ///     .video_track(vec![Clip::new("input.mp4")])
    ///     .build()?;
    ///
    /// timeline.render_with_progress("output.mp4", EncoderConfig::default(), |p| {
    ///     println!("frame {} / {:?}", p.frames_processed, p.total_frames);
    ///     true // return false to cancel
    /// })?;
    /// ```
    ///
    /// # Errors
    ///
    /// - [`TimelineError::ClipNotFound`] — a clip's source file is missing
    /// - [`TimelineError::GeneratedSourceNeedsDuration`] — a generated (Text/Solid)
    ///   clip on an active track has no `out_point` to bound its duration
    /// - [`TimelineError::TextRendererUnavailable`] — a text clip on an active track
    ///   and an `FFmpeg` build with no `drawtext` filter
    /// - [`TimelineError::TrimOutBeforeIn`]: a clip on an active track has its
    ///   out-point before its in-point
    /// - [`TimelineError::Cancelled`] — `on_progress` returned `false`
    /// - [`TimelineError::Encode`] — encoder failure
    /// - [`TimelineError::Filter`] — filter graph construction failure
    /// - [`TimelineError::TimelineRenderFailed`] — other structural failure
    pub fn render_with_progress(
        self,
        output: impl AsRef<Path>,
        config: EncoderConfig,
        on_progress: impl Fn(&Progress) -> bool + Send,
    ) -> Result<(), TimelineError> {
        self.render_inner(output, config, on_progress, false)
    }

    /// Like [`render_with_progress`](Self::render_with_progress) but forces the CPU
    /// `MultiTrackComposer` export path (the force-CPU override of the GPU-default
    /// export). Without the `gpu` feature it is identical to
    /// [`render_with_progress`](Self::render_with_progress).
    ///
    /// # Errors
    ///
    /// Same as [`render_with_progress`](Self::render_with_progress).
    pub fn render_with_progress_forcing_cpu(
        self,
        output: impl AsRef<Path>,
        config: EncoderConfig,
        on_progress: impl Fn(&Progress) -> bool + Send,
    ) -> Result<(), TimelineError> {
        self.render_inner(output, config, on_progress, true)
    }

    /// The shared export driver behind the four public `render*` entry points:
    /// builds the video composition, audio mix, and encoder, then drains them.
    /// `force_cpu` bypasses the GPU export path (see
    /// [`render_forcing_cpu`](Self::render_forcing_cpu)); it is a no-op difference
    /// without the `gpu` feature.
    fn render_inner(
        self,
        output: impl AsRef<Path>,
        config: EncoderConfig,
        on_progress: impl Fn(&Progress) -> bool + Send,
        force_cpu: bool,
    ) -> Result<(), TimelineError> {
        let output = output.as_ref();
        // `build` refuses this, but a project file is read without the builder.
        if let Some(color) = self.background
            && color.a != u8::MAX
        {
            return Err(TimelineError::TranslucentBackground { color });
        }

        // Compute total expected video frame count from clips with known durations.
        // `None` when any clip runs to end-of-file (out_point not set).
        // Sum clip durations; short-circuits to None if any clip has no out_point.
        // frame_rate and total_dur are always non-negative; max(0.0) + round()
        // guarantees the value fits in u64 for any realistic frame count.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let total_frames: Option<u64> = self
            .video_tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(Clip::duration)
            .try_fold(Duration::ZERO, |acc, dur| dur.map(|d| acc + d))
            .map(|total_dur| {
                (total_dur.as_secs_f64() * self.frame_rate.as_f64())
                    .round()
                    .max(0.0) as u64
            });

        // A shape is composited as a still at canvas size, written here before the
        // derivation names it (#1906).
        crate::shape::write_stills(&self)?;
        let Timeline {
            canvas_width,
            canvas_height,
            canvas_explicit: _,
            frame_rate,
            tempo: _,
            background,
            mut video_tracks,
            mut audio_tracks,
            next_clip_id: _,
            next_track_id: _,
            next_marker_id: _,
            next_group_id: _,
            next_effect_id: _,
            markers: _,
            lavfi_overlay,
            audio_filter,
        } = self;

        // Every consumer below takes a decimal: the composer, the encoder, the GPU
        // route and the derive. Converting once here rather than at each call keeps them
        // reading one number, and `Timeline::frame_rate`'s documentation records the
        // measurement that says the decimal loses nothing for frame arithmetic.
        let fps = frame_rate.as_f64();

        let nv = video_tracks.len();
        let na = audio_tracks.len();

        // Solo is scoped per media list; a track is active unless disabled, muted,
        // or shadowed by a solo elsewhere in its list. Computed once here and
        // reused by the pre-check and both derivation loops.
        let any_video_solo = video_tracks.iter().any(|t| t.solo);
        let any_audio_solo = audio_tracks.iter().any(|t| t.solo);

        // A trim that runs backwards is refused. No edit makes one, so it is a
        // hand-built clip, and the two routes read it differently (#1995).
        let mut tracks = [
            (
                &mut video_tracks,
                any_video_solo,
                crate::ids::TrackKind::Video,
            ),
            (
                &mut audio_tracks,
                any_audio_solo,
                crate::ids::TrackKind::Audio,
            ),
        ];
        for (list, any_solo, kind) in &mut tracks {
            for track in list.iter_mut() {
                if !track.is_active(*any_solo) {
                    continue;
                }
                if let Some(clip_index) = track
                    .clips
                    .iter()
                    .position(|c| matches!((c.in_point, c.out_point), (Some(i), Some(o)) if o < i))
                {
                    return Err(TimelineError::TrimOutBeforeIn {
                        track: track.name.clone(),
                        kind: *kind,
                        clip_index,
                    });
                }
            }
        }

        // Pre-check: sources of active tracks must exist on disk. Inactive
        //    tracks contribute nothing to the render, so an offline source on a
        //    disabled/muted/soloed-out track must not fail the whole export.
        for (track, any_solo, kind) in video_tracks
            .iter()
            .map(|t| (t, any_video_solo, TrackKind::Video))
            .chain(
                audio_tracks
                    .iter()
                    .map(|t| (t, any_audio_solo, TrackKind::Audio)),
            )
        {
            if !track.is_active(any_solo) {
                continue;
            }
            for (clip_index, clip) in track.clips.iter().enumerate() {
                if kind == TrackKind::Audio {
                    check_speed_ramp(&track.name, clip_index, clip)?;
                }
                if let Some(path) = clip.source_path() {
                    if !path.exists() {
                        return Err(TimelineError::ClipNotFound {
                            path: path.to_string_lossy().into_owned(),
                        });
                    }
                    if let Some(o) = clip.interpretation.frame_rate {
                        check_reinterpreted_rate(path, o)?;
                    }
                    check_out_point(track, kind, clip, self.frame_rate)?;
                    if let Some(route) = clip.interpretation.channels {
                        check_channel_route(path, route)?;
                    }
                    if let Some(space) = clip.interpretation.color_space {
                        check_color_space(path, space)?;
                    }
                    // Only a picture is converted; a file used for its sound is not.
                    if kind == TrackKind::Video {
                        check_gamut(path, clip)?;
                    }
                    continue;
                }
                // Generated (Text/Solid) source: infinite, so an out_point is
                // required to bound its duration. Only out_point matters — the
                // derive emits `Trim { end }` from it (in_point may be unset).
                if clip.out_point.is_none() {
                    return Err(TimelineError::GeneratedSourceNeedsDuration);
                }
                // A text clip on a build without `drawtext` fails when its layer is
                // built, as `failed to build text drawtext layer=N`. Refuse it here
                // instead, where the message can say what is missing and what to
                // install (#1809).
                if matches!(clip.source, crate::clip::ClipSource::Text(_))
                    && !ff_filter::text_rendering_available()
                {
                    return Err(TimelineError::TextRendererUnavailable);
                }
            }
        }

        // Both routes read a clip's length to fill exactly its slots: the CPU route's
        // frame-slot cap and the GPU route's budget. A clip with no out-point has none
        // in the model, and its last frame then covers only the first of the slots it
        // should (#1991), so its end is read from the file here, once, for both routes.
        let mut video_tracks: Vec<Track> = video_tracks
            .into_iter()
            .map(|mut track| {
                for clip in &mut track.clips {
                    bound_to_file_end(clip);
                    resolve_matrix(clip);
                }
                track
            })
            .collect();

        // A zero-length clip plays nothing and is left out. `apply` makes one itself
        // when a linked member's trim is clamped to its source, so refusing it would
        // leave such a timeline unable to render; left in, a lone one never ended the
        // CPU export's graph and wrote an empty file on the GPU route (#1995). After
        // `bound_to_file_end`, which can make a clip zero-length, and with an unset
        // in-point read as zero, as the trim reads it.
        for track in video_tracks.iter_mut().chain(audio_tracks.iter_mut()) {
            track
                .clips
                .retain(|c| c.out_point != Some(c.in_point.unwrap_or_default()));
        }

        // A timeline whose tracks hold no clips renders nothing, which is refused
        // here, before a composition is built with no layers (#1918).
        if video_tracks
            .iter()
            .chain(audio_tracks.iter())
            .all(|t| t.clips.is_empty())
        {
            return Err(TimelineError::EmptyOutput {
                video_frames: 0,
                audio_samples: 0,
                expected: "no clips".to_string(),
            });
        }

        // A base-track clip joined to a neighbour by a transition is composited
        // inside one chain, where its opacity does not apply, so it cannot be turned
        // off by rendering it transparent. Refused until the chain can hold an empty
        // slot (#2024), rather than showing the clip or moving its neighbours.
        if let Some(base) = video_tracks.first() {
            for (clip_index, clip) in base.clips.iter().enumerate() {
                let joined_before = clip_index > 0 && clip.transition.is_some();
                let joined_after = base
                    .clips
                    .get(clip_index + 1)
                    .is_some_and(|next| next.transition.is_some());
                if !clip.enabled && (joined_before || joined_after) {
                    return Err(TimelineError::DisabledClipInTransition {
                        track: base.name.clone(),
                        clip_index,
                    });
                }
            }
        }
        // A disabled clip is rendered as contributing nothing rather than removed
        // (#1878). Both routes place clips and transitions from the clips around
        // them, so removing one moved the clips after it and left a track with no
        // layers to fail; kept, every position, transition and length is the one the
        // enabled render has.
        for track in video_tracks.iter_mut().chain(audio_tracks.iter_mut()) {
            for clip in &mut track.clips {
                if !clip.enabled {
                    *clip = clip.contributing_nothing();
                }
            }
        }

        // How long the composition is, resolved once because both export routes need
        // the same answer: the CPU graph ends its canvas here and the GPU drain stops
        // here, so the two cannot disagree about where the programme ends.
        let composition_end = composition_end(&video_tracks, any_video_solo, fps);

        // GPU export decision (Br4, #1627): an eligible single-track timeline with an
        // available adapter composites on the GPU; otherwise the CPU
        // MultiTrackComposer path below runs unchanged. Decided here so the CPU
        // composition graph is not built when the GPU export path will run. No
        // adapter, force-CPU, or an ineligible timeline all fall back to CPU.
        #[cfg(feature = "gpu")]
        let gpu_export: Option<(Vec<usize>, crate::gpu_compositor::GpuCompositor)> = if force_cpu {
            None
        } else {
            crate::gpu_export::eligible_tracks(
                &video_tracks,
                lavfi_overlay.as_deref(),
                any_video_solo,
                (canvas_width, canvas_height),
                fps,
            )
            .and_then(|idx| crate::gpu_compositor::GpuCompositor::new().map(|core| (idx, core)))
        };

        // The CPU composition graph is skipped when the GPU export path will run.
        let build_cpu_video = {
            #[cfg(feature = "gpu")]
            {
                gpu_export.is_none()
            }
            #[cfg(not(feature = "gpu"))]
            {
                let _ = force_cpu;
                true
            }
        };

        let mut video_graph = None;
        if build_cpu_video && !video_tracks.is_empty() {
            // Per-track running length (seconds) of the composited stream, used as
            // the xfade `offset` arg when the next clip has a transition. It
            // accumulates the *authored* durations: a transition preserves the
            // timeline length, so the stream is as long as a hard cut would be,
            // and each clip's offset is its own authored start.

            // Generate the canvas/conform at the timeline rate — the same rate
            // the encoder uses below. A hardcoded mismatch stretches the video
            // relative to the audio for non-30fps timelines.
            let mut composer = MultiTrackComposer::new(canvas_width, canvas_height).frame_rate(fps);
            if let Some(c) = background {
                composer = composer.background(ff_filter::Rgb {
                    r: f32::from(c.r) / 255.0,
                    g: f32::from(c.g) / 255.0,
                    b: f32::from(c.b) / 255.0,
                });
            }
            // Inactive tracks (disabled, muted, or shadowed by a solo elsewhere in
            // this list) contribute no layers. The enumerate index is preserved so
            // the per-track cross-fade offset bookkeeping (`prev_end_by_track`)
            // stays aligned; track-level automation now lives on the track itself.
            for (track_idx, track) in video_tracks.iter().enumerate() {
                if !track.is_active(any_video_solo) {
                    continue;
                }
                // The shared placement rule, resolved once for the whole track: each
                // boundary is both one clip's own transition and its predecessor's
                // handle, and resolving it per clip probes the same source twice.
                let boundaries = crate::transition::effective_durations(&track.clips);
                // `xfade` places a transition at its `offset` from the first frame on
                // its first input, and that input is the chain the transition joins,
                // which starts where its first clip starts (that clip's `OffsetPts`).
                // So the offset is this clip's start relative to the chain's, both
                // snapped as `OffsetPts` snaps them. Accumulating clip lengths from the
                // track's start instead placed a chain that began after 0 s too late by
                // its own start, and the incoming clip was lost (#2020).
                let snapped = |c: &Clip| {
                    let secs = c.offset.as_secs_f64();
                    crate::derive::offset_frames(secs, fps).map_or(secs, |f| f / fps)
                };
                let mut chain_start = 0.0_f64;
                for (clip_idx, clip) in track.clips.iter().enumerate() {
                    let transition_dur = boundaries[clip_idx];
                    if clip_idx == 0 || clip.transition.is_none() || transition_dur.is_zero() {
                        chain_start = snapped(clip);
                    }
                    let stream_start = (clip_idx > 0).then(|| snapped(clip) - chain_start);
                    let handle = boundaries
                        .get(clip_idx + 1)
                        .copied()
                        .unwrap_or(Duration::ZERO);

                    // When a proxy is set, probe the original source resolution so
                    // the decoded proxy frames can be scaled back up to full size.
                    // If the probe fails the proxy is ignored (original used directly).
                    // A proxy is meaningful only for a file source (generated
                    // sources are rendered at canvas size, nothing to probe).
                    let proxy = clip.proxy.as_ref().zip(clip.source_path()).and_then(
                        |(proxy_path, src)| match VideoDecoder::open(src).build() {
                            Ok(dec) => Some(ProxySource::new(
                                proxy_path.clone(),
                                dec.width(),
                                dec.height(),
                            )),
                            Err(e) => {
                                log::warn!(
                                    "proxy ignored: cannot probe source {} resolution: {e}",
                                    src.display()
                                );
                                None
                            }
                        },
                    );

                    // The file decoded for the picture: the proxy when there is one,
                    // which has its own clock and rate.
                    let (start, source_rate) = proxy
                        .as_ref()
                        .map(|p| p.path.as_path())
                        .or_else(|| clip.source_path())
                        .map_or((Duration::ZERO, None), file_timing);

                    // Per-clip editorial interpretation → layer lives in `derive`.
                    // A clip placed by frame index is on the index clock, which starts
                    // at the file's first frame by construction.
                    let start = if index_override(clip).is_some() {
                        Duration::ZERO
                    } else {
                        start
                    };
                    composer = composer.add_layer(derive::video_layer(
                        &on_source_clock(clip, start),
                        track_idx,
                        &track.automation,
                        canvas_width,
                        canvas_height,
                        fps,
                        &derive::Placement {
                            stream_start,
                            transition: transition_dur,
                            handle,
                            display_size: clip_display_size(clip),
                            source_rate,
                        },
                        proxy,
                        clip_is_still(clip),
                    ));

                    // Accumulate how many seconds this clip contributes, so the next
                    // transition on the same track can compute the correct offset.
                }
            }
            if let Some(end) = composition_end {
                composer = composer.duration(end);
            }
            // Lavfi overlay sits above all regular tracks.
            if let Some(ref lavfi_str) = lavfi_overlay {
                use ff_filter::LayerSource;
                composer =
                    composer.add_layer(VideoLayer::new(LayerSource::Lavfi(lavfi_str.clone())));
            }

            video_graph = Some(composer.build().map_err(TimelineError::Filter)?);
        }

        // Audio mix graph. Two paths share the audio drain below:
        //    * Fast path (no active audio track carries a pre-mix effect chain):
        //      a single source-only mixer over every active clip, streamed to the
        //      encoder (low memory) — the historical behaviour.
        //    * Per-track path (some active track has `audio_effects`): each track
        //      is sub-mixed and run through its own push/pull graph before the
        //      master mix, so a two-pass step (loudness normalization) there
        //      actually fires. Built in the audio drain from `audio_tracks`.
        // A track whose clips were all left out above has nothing to mix: counted, it
        // handed the mixer no input and failed the export.
        let has_audio = audio_tracks
            .iter()
            .any(|t| t.is_active(any_audio_solo) && !t.clips.is_empty());
        let has_track_effects = audio_tracks
            .iter()
            .any(|t| t.is_active(any_audio_solo) && !t.audio_effects.is_empty());
        // The sound is mixed, and delivered, at the rate and layout asked for (#1823).
        let sound = (
            config.audio_sample_rate.unwrap_or(48_000),
            config.audio_channel_layout.unwrap_or(ChannelLayout::Stereo),
        );
        if has_audio {
            config.check_audio_layout().map_err(TimelineError::Encode)?;
        }
        if has_audio && sound.1 != ChannelLayout::Stereo {
            check_stereo_only_processing(&audio_tracks, any_audio_solo, sound.1)?;
        }
        let mut audio_graph = None;
        if has_audio && !has_track_effects {
            let mut mixer = MultiTrackAudioMixer::new(sound.0, sound.1);
            // Honor mute/solo/enabled: an inactive audio track is silent.
            for track in &audio_tracks {
                if !track.is_active(any_audio_solo) {
                    continue;
                }
                for clip in &track.clips {
                    // Generated (Text/Solid) clips carry no audio; skip them so a
                    // non-File clip never yields an empty-path audio source.
                    if clip.source_path().is_none() {
                        continue;
                    }
                    mixer = mixer.add_track(at_rate(
                        derive::audio_track(
                            &sound_clock(clip),
                            &track.automation,
                            audio_fade_out_eff_dur(clip),
                        ),
                        sound,
                    ));
                }
            }
            audio_graph = Some(mixer.build().map_err(TimelineError::Filter)?);
        }

        // Timeline-level (master bus) audio effect chain, applied post-mix. Built
        // whenever there is audio to process (both paths route their mixed output
        // through it). A two-pass step (`LoudnessNormalize`) works here because a
        // builder-made `FilterGraph` carries the `steps` its push/pull path keys
        // off — unlike the source-only mixer graph, where it would be inert.
        let master_audio = if has_audio && !audio_filter.is_empty() {
            let mut builder = FilterGraph::builder();
            for step in &audio_filter {
                builder = builder.add_step(step.clone());
            }
            Some(builder.build().map_err(TimelineError::Filter)?)
        } else {
            None
        };

        config
            .check_codec_options()
            .map_err(TimelineError::Encode)?;
        // Every route writes BT.709 values (#1986). Another matrix tag would label
        // the CPU route's values wrongly while the encoder converted the GPU route's
        // to it, so the two exports would disagree.
        if let Some(space) = config.color_space
            && space != ff_format::ColorSpace::Bt709
        {
            return Err(TimelineError::Encode(
                ff_encode::EncodeError::InvalidConfig {
                    reason: format!(
                        "a timeline export is written in BT.709, so its matrix cannot be \
                     tagged {space:?}"
                    ),
                },
            ));
        }
        let hw = hwaccel_to_hardware_encoder(config.hardware);
        // The pass-through settings first: they borrow `config`, and the bitrate mode
        // is moved out of it after.
        // Every route converts to BT.709 and the encoder writes RGB in it (#1986),
        // in the limited range the composition works in, so a default export is
        // tagged as exactly that (#1888); a tag the config sets replaces it.
        let tagged = VideoEncoder::create(output)
            .color_primaries(ff_format::ColorPrimaries::Bt709)
            .color_transfer(ff_format::ColorTransfer::Bt709)
            .color_space(ff_format::ColorSpace::Bt709);
        // The limited range describes YUV; an RGB output holds 0-255 and stays
        // untagged unless the config says otherwise.
        let rgb_out = matches!(config.video_codec, ff_format::VideoCodec::Png)
            || config.pixel_format.is_some_and(|f| f.is_rgb());
        let tagged = if rgb_out {
            tagged
        } else {
            tagged.color_range(ff_format::ColorRange::Limited)
        };
        let mut enc_builder = config
            .apply_output_settings(tagged)
            .video(canvas_width, canvas_height, fps)
            .video_codec(config.video_codec)
            .bitrate_mode(config.bitrate_mode)
            .hardware_encoder(hw);
        if config.allow_codec_substitution {
            enc_builder = enc_builder.allow_codec_substitution();
        }
        if let Some(format) = config.pixel_format {
            enc_builder = enc_builder.pixel_format(format);
        }
        if has_audio {
            enc_builder = enc_builder
                .audio(sound.0, sound.1.channels())
                .audio_codec(config.audio_codec);
        }
        let mut encoder = enc_builder.build().map_err(TimelineError::Encode)?;

        let start = Instant::now();

        // Drain video → encoder: the GPU export path when eligible, else the CPU
        //    composition graph. Both push to the same unchanged encoder.
        #[cfg(feature = "gpu")]
        if let Some((indices, mut core)) = gpu_export {
            log::info!("export compositor path=gpu tracks={}", indices.len());
            let tracks: Vec<&Track> = indices.iter().map(|&i| &video_tracks[i]).collect();
            crate::gpu_export::drain_video_gpu(
                &tracks,
                (canvas_width, canvas_height),
                fps,
                &mut encoder,
                &mut core,
                &on_progress,
                start,
                total_frames,
                composition_end,
                background,
            )?;
        } else if let Some(vgraph) = video_graph {
            log::info!("export compositor path=cpu");
            drain_composited_graph(vgraph, &mut encoder, &on_progress, start, total_frames, fps)?;
        }
        #[cfg(not(feature = "gpu"))]
        if let Some(vgraph) = video_graph {
            drain_composited_graph(vgraph, &mut encoder, &on_progress, start, total_frames, fps)?;
        }

        // Drain audio graph → (optional master bus) → encoder.
        //    tick() advances the audio animation clock by the actual duration
        //    of each chunk so PTS stays sample-accurate.
        if let Some(mut agraph) = audio_graph {
            if let Some(mut master) = master_audio {
                // Route the mix through the master effect chain, interleaving pulls
                // so a plain-node chain streams (low memory) rather than buffering
                // the whole program. A two-pass step (loudness normalization) buffers
                // internally and emits nothing until `flush_audio` signals EOF, so
                // the interleaved pull naturally degrades to buffer-all for it; the
                // trailing flush + drain then emits the processed output.
                let mut audio_pts = Duration::ZERO;
                loop {
                    agraph.tick(audio_pts);
                    match agraph.pull_audio().map_err(TimelineError::Filter)? {
                        Some(frame) => {
                            audio_pts += frame.duration();
                            master
                                .push_audio(0, &frame)
                                .map_err(TimelineError::Filter)?;
                            while let Some(out) =
                                master.pull_audio().map_err(TimelineError::Filter)?
                            {
                                encoder.push_audio(&out).map_err(TimelineError::Encode)?;
                            }
                        }
                        None => break,
                    }
                }
                master.flush_audio();
                while let Some(frame) = master.pull_audio().map_err(TimelineError::Filter)? {
                    encoder.push_audio(&frame).map_err(TimelineError::Encode)?;
                }
            } else {
                let mut audio_pts = Duration::ZERO;
                loop {
                    agraph.tick(audio_pts);
                    match agraph.pull_audio().map_err(TimelineError::Filter)? {
                        Some(frame) => {
                            let chunk_dur = frame.duration();
                            encoder.push_audio(&frame).map_err(TimelineError::Encode)?;
                            audio_pts += chunk_dur;
                        }
                        None => break,
                    }
                }
            }
        } else if has_track_effects {
            // Per-track path: each track's audio is sub-mixed and run through its
            // own push/pull effect graph (so a two-pass step fires), then summed.
            let mixed = mix_tracks_with_effects(&audio_tracks, any_audio_solo, sound)?;
            // Consume `mixed` by value so each frame drops right after it is pushed
            // downstream, freeing the mix buffer as we go (the master bus keeps its
            // own copy for a two-pass step, so holding `mixed` too would double it).
            if let Some(mut master) = master_audio {
                for frame in mixed {
                    master
                        .push_audio(0, &frame)
                        .map_err(TimelineError::Filter)?;
                }
                master.flush_audio();
                while let Some(frame) = master.pull_audio().map_err(TimelineError::Filter)? {
                    encoder.push_audio(&frame).map_err(TimelineError::Encode)?;
                }
            } else {
                for frame in mixed {
                    encoder.push_audio(&frame).map_err(TimelineError::Encode)?;
                }
            }
        }

        // Both routes have pushed everything by now, so one check covers both. A
        // render that wrote nothing usable returned Ok with a file nobody could use,
        // and a host told "export finished" had no way to know better (#1918).
        check_rendered(
            encoder.video_frames_pushed(),
            encoder.audio_samples_pushed(),
            !video_tracks.is_empty(),
            has_audio,
        )?;

        encoder.finish().map_err(TimelineError::Encode)?;

        log::info!(
            "timeline render complete output={} video_tracks={nv} audio_tracks={na}",
            output.display()
        );
        Ok(())
    }
}

/// Whether a clip is backed by a single still image, which has to be held rather than
/// played (#1802).
///
/// `false` for a generated source and for anything that cannot be probed: a clip whose
/// source will not open is going to fail further down for a better reason than this, and
/// guessing "still" for it would hold a frame that does not exist.
pub(crate) fn clip_is_still(clip: &Clip) -> bool {
    let Some(src) = clip.source_path() else {
        return false;
    };
    match ff_probe::open(src) {
        Ok(info) => is_still_source(
            info.format(),
            info.video_streams().first().and_then(|v| v.frame_count()),
        ),
        Err(e) => {
            log::debug!(
                "still detection skipped: cannot probe {}: {e}",
                src.display()
            );
            false
        }
    }
}

/// The clip's frame-rate override when it places frames by index (#1988).
///
/// An override with a rate that is not positive, which a loaded project can carry
/// without passing `FrameRateOverride::new`, does not count: every length on the
/// index clock divides by `file`.
pub(crate) fn index_override(clip: &Clip) -> Option<crate::FrameRateOverride> {
    clip.interpretation
        .frame_rate
        .filter(|o| o.by_index() && o.file.is_positive() && o.read_as.is_positive())
}

/// How long `frames` frames last on the index clock: `frames / file`.
fn index_clock_length(frames: usize, o: crate::FrameRateOverride) -> Duration {
    #[allow(clippy::cast_precision_loss)]
    Duration::try_from_secs_f64(frames as f64 / o.file.as_f64()).unwrap_or(Duration::MAX)
}

/// `clip` with its sound read against a picture placed by frame index (#1988).
///
/// The picture's frames are re-timed onto `n / file`, which a variable-rate file
/// spans in a different length than its own timestamps do. The sound is continuous,
/// so it is stretched linearly to that length: a position `t` on the clip's clock is
/// read at `first + t * k`, `k` being the real span over the re-timed one, and the
/// sound plays `k` times as fast. Start and end meet the picture; the uneven spacing
/// in between is not followed. A clip not placed by index, or whose file cannot be
/// read, is returned as it is.
pub(crate) fn sound_on_index_clock(clip: &Clip) -> std::borrow::Cow<'_, Clip> {
    let Some(o) = index_override(clip) else {
        return std::borrow::Cow::Borrowed(clip);
    };
    let times = match clip.source_path().map(ff_probe::frame_times) {
        Some(Ok(times)) if times.len() >= 2 => times,
        Some(Err(e)) => {
            log::warn!("sound left unstretched: cannot read frame times error={e}");
            return std::borrow::Cow::Borrowed(clip);
        }
        _ => return std::borrow::Cow::Borrowed(clip),
    };
    let file = o.file.as_f64();
    let first = times[0];
    let real = times[times.len() - 1].saturating_sub(first).as_secs_f64() + 1.0 / file;
    let k = real / index_clock_length(times.len(), o).as_secs_f64();
    if !(k.is_finite() && k > 0.0) {
        return std::borrow::Cow::Borrowed(clip);
    }
    let mut stretched = clip.clone();
    let own = |t: Duration| {
        first.saturating_add(
            Duration::try_from_secs_f64(t.as_secs_f64() * k).unwrap_or(Duration::MAX),
        )
    };
    stretched.in_point = Some(own(clip.in_point.unwrap_or_default()));
    stretched.out_point = clip.out_point.map(own);
    stretched.speed = clip.speed * k;
    // A ramp ignores `speed`, so its curve carries the same compensation.
    stretched.speed_track = clip.speed_track.as_ref().map(|t| {
        t.keyframes()
            .iter()
            .fold(ff_filter::AnimationTrack::new(), |out, kf| {
                out.push(ff_filter::Keyframe::new(
                    kf.timestamp,
                    kf.value * k,
                    kf.easing.clone(),
                ))
            })
    });
    std::borrow::Cow::Owned(stretched)
}

/// Where a file's own clock stands at its first frame (the container's start time),
/// and its video stream's frame rate; zero and `None` for a file that cannot be
/// probed or has no video.
pub(crate) fn file_timing(path: &Path) -> (Duration, Option<f64>) {
    ff_probe::open(path).map_or((Duration::ZERO, None), |info| {
        (
            info.start_time(),
            info.video_streams()
                .first()
                .map(ff_format::VideoStreamInfo::fps),
        )
    })
}

/// The clip as its sound is cut: stretched onto the index clock for a clip placed by
/// frame index, otherwise moved onto its file's own clock.
fn sound_clock(clip: &Clip) -> std::borrow::Cow<'_, Clip> {
    if index_override(clip).is_some() {
        sound_on_index_clock(clip)
    } else {
        on_source_clock(clip, source_start(clip))
    }
}

/// [`file_timing`]'s start for a clip's source, zero for a generated one.
pub(crate) fn source_start(clip: &Clip) -> Duration {
    clip.source_path()
        .map_or(Duration::ZERO, |src| file_timing(src).0)
}

/// `clip` with its in- and out-points read on its source's own clock, for the steps
/// that cut frames by their timestamps.
///
/// The model measures a clip from its file's first frame, as a player shows it: a
/// transport stream cut mid-broadcast keeps the clock it was recorded on, and its
/// first frame can sit seconds in. Everything else (lengths, handles, the canvas)
/// stays on the model's clock, so the shift is made only where a trim or a seek
/// reads the source's timestamps (#1997).
///
/// `start` is the clock of the file actually decoded, which for a proxied picture is
/// the proxy's rather than the original's.
pub(crate) fn on_source_clock(clip: &Clip, start: Duration) -> std::borrow::Cow<'_, Clip> {
    if start.is_zero() {
        return std::borrow::Cow::Borrowed(clip);
    }
    let mut shifted = clip.clone();
    shifted.in_point = Some(clip.in_point.unwrap_or_default() + start);
    shifted.out_point = clip.out_point.map(|out| out + start);
    std::borrow::Cow::Owned(shifted)
}

/// Sets a file clip's out-point to its file's end when it has none, reading the end
/// the way `composition_end` does, so the canvas and the layer count the same slots.
///
/// A still is left alone, because it holds already, and so is a source that cannot be
/// read: it keeps the open end it had.
fn bound_to_file_end(clip: &mut Clip) {
    if clip.out_point.is_some() || clip_is_still(clip) {
        return;
    }
    // A clip placed by frame index ends where its last frame is placed on that
    // clock, not where its file's timestamps end (#1988).
    let Some(end) = source_length(clip).filter(|end| !end.is_zero()) else {
        return;
    };
    // Both edges: a clip's length is known only when both are set.
    clip.in_point = Some(clip.in_point.unwrap_or_default());
    clip.out_point = Some(end);
}

/// `timeline` with each file clip's primaries and transfer taken from its tags where
/// no override sets them, as the render settles them, for the preview (#2015).
#[cfg(feature = "preview")]
pub(crate) fn with_resolved_gamut(timeline: &Timeline) -> Timeline {
    use ff_format::{ColorPrimaries, ColorTransfer};
    let mut t = timeline.clone();
    for clip in t.video_tracks.iter_mut().flat_map(|tr| tr.clips.iter_mut()) {
        let Some(video) = clip
            .source_path()
            .and_then(|p| ff_probe::open(p).ok())
            .and_then(|i| i.video_streams().first().cloned())
        else {
            continue;
        };
        let i = &mut clip.interpretation;
        let yuv = !video.is_rgb();
        if yuv && i.color_primaries.is_none() && video.color_primaries() != ColorPrimaries::Unknown
        {
            i.color_primaries = Some(video.color_primaries());
        }
        if yuv && i.color_transfer.is_none() && video.color_transfer() != ColorTransfer::Unknown {
            i.color_transfer = Some(video.color_transfer());
        }
    }
    t
}

/// Refuses primaries or a transfer the render cannot convert to BT.709 (#2015):
/// a name `colorspace` does not take, and PQ or HLG, which need tone mapping.
/// Refuses a clip with sound whose speed curve leaves the range `atempo` can follow
/// safely (#1874). Every keyframe is checked, and each segment between two is
/// sampled on its own, because an eased segment can overshoot the values it joins
/// and a sampling across the whole curve could step over a short segment.
fn check_speed_ramp(track: &str, clip_index: usize, clip: &Clip) -> Result<(), TimelineError> {
    const SAMPLES_PER_SEGMENT: u32 = 64;
    let Some(curve) = clip.speed_track.as_ref().filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    let factor = clip.interpretation.frame_rate.map_or(1.0, |o| o.factor());
    let keyframes = curve.keyframes();
    let at_keyframes = keyframes.iter().map(|kf| kf.value * factor);
    let inside = keyframes.windows(2).flat_map(|pair| {
        let (a, b) = (pair[0].timestamp, pair[1].timestamp);
        let span = b.saturating_sub(a);
        (1..SAMPLES_PER_SEGMENT).map(move |i| {
            curve.value_at(a + span.mul_f64(f64::from(i) / f64::from(SAMPLES_PER_SEGMENT))) * factor
        })
    });
    let worst = at_keyframes
        .chain(inside)
        .find(|r| !(0.5..=2.0).contains(r));
    match worst {
        Some(rate) => Err(TimelineError::SpeedRampOutOfRange {
            track: track.to_string(),
            clip_index,
            rate,
        }),
        None => Ok(()),
    }
}

fn check_gamut(path: &Path, clip: &Clip) -> Result<(), TimelineError> {
    use ff_format::{ColorPrimaries, ColorTransfer};
    let unusable = |reason: String| TimelineError::SourceUnusable {
        path: path.display().to_string(),
        reason,
    };
    let Some(video) = ff_probe::open(path)
        .ok()
        .and_then(|i| i.video_streams().first().cloned())
    else {
        return Ok(());
    };
    let tag = |p: ColorPrimaries, t: ColorTransfer| {
        if video.is_rgb() {
            (ColorPrimaries::Unknown, ColorTransfer::Unknown)
        } else {
            (p, t)
        }
    };
    let (tagged_p, tagged_t) = tag(video.color_primaries(), video.color_transfer());
    let primaries = clip.interpretation.color_primaries.unwrap_or(tagged_p);
    let transfer = clip.interpretation.color_transfer.unwrap_or(tagged_t);
    if matches!(transfer, ColorTransfer::Pq | ColorTransfer::Hlg) {
        return Err(unusable(if ff_filter::filter_available("zscale") {
            format!("its transfer is {transfer:?}, and tone mapping it is not supported")
        } else {
            format!(
                "its transfer is {transfer:?}, which needs tone mapping by zscale; this \
                 FFmpeg build has no zscale (built without zimg)"
            )
        }));
    }
    if primaries != ColorPrimaries::Unknown
        && crate::derive::colorspace_primaries(primaries).is_none()
    {
        return Err(unusable(format!(
            "its primaries {primaries:?} cannot be converted"
        )));
    }
    if transfer != ColorTransfer::Unknown && crate::derive::colorspace_transfer(transfer).is_none()
    {
        return Err(unusable(format!(
            "its transfer {transfer:?} cannot be converted"
        )));
    }
    let mut probe = clip.clone();
    probe.interpretation.color_primaries = Some(primaries);
    probe.interpretation.color_transfer = Some(transfer);
    if crate::derive::gamut_step(&probe).is_none() {
        return Ok(());
    }
    // `colorspace` takes three-component YUV of even size: it would drop an alpha
    // channel, fail on an RGB source and on an odd frame, so those are refused here
    // rather than rendered wrong or failing in the graph.
    if video.has_alpha() {
        return Err(unusable(
            "its gamut is converted, which would lose its alpha channel".to_string(),
        ));
    }
    if video.is_rgb() {
        return Err(unusable(
            "its gamut is overridden, but it is RGB and only YUV is converted".to_string(),
        ));
    }
    if video.width() % 2 != 0 || video.height() % 2 != 0 {
        return Err(unusable(format!(
            "its gamut is converted, which needs an even frame size, not {}x{}",
            video.width(),
            video.height()
        )));
    }
    Ok(())
}

/// Refuses a matrix override no route can convert from (#1986).
fn check_color_space(path: &Path, space: ff_format::ColorSpace) -> Result<(), TimelineError> {
    use ff_format::ColorSpace;
    if matches!(
        space,
        ColorSpace::Bt709 | ColorSpace::Bt470bg | ColorSpace::Smpte170m
    ) {
        return Ok(());
    }
    Err(TimelineError::SourceUnusable {
        path: path.display().to_string(),
        reason: format!(
            "its YCbCr matrix is overridden to {space:?}, which cannot be converted; \
             use Bt709, Bt470bg or Smpte170m"
        ),
    })
}

/// Settles the matrix a file clip's video is read with, so the CPU composition
/// converts from the same one the decoder on the other routes resolves (#1986):
/// the override, else the file's tag, else BT.601 below 720 lines and BT.709 from
/// there. A file that cannot be probed, or a tag no route can convert, is left as
/// it is.
fn resolve_matrix(clip: &mut Clip) {
    use ff_format::{ColorPrimaries, ColorSpace, ColorTransfer};
    let Some(info) = clip.source_path().and_then(|p| ff_probe::open(p).ok()) else {
        return;
    };
    let Some(video) = info.video_streams().first() else {
        return;
    };
    // The gamut and curve too, from the tags, so the conversion step every route
    // derives sees them (#2015). An untagged file is BT.709 and needs none, and an
    // RGB image is shown as it is: `colorspace` converts YUV only. Asked of the
    // pixel descriptor, so a 10- or 12-bit format the probe names `Other` counts.
    let i = &mut clip.interpretation;
    let yuv = !video.is_rgb();
    if yuv && i.color_primaries.is_none() && video.color_primaries() != ColorPrimaries::Unknown {
        i.color_primaries = Some(video.color_primaries());
    }
    if yuv && i.color_transfer.is_none() && video.color_transfer() != ColorTransfer::Unknown {
        i.color_transfer = Some(video.color_transfer());
    }
    if clip.interpretation.color_space.is_some() {
        return;
    }
    clip.interpretation.color_space = Some(match video.color_space() {
        space @ (ColorSpace::Bt709 | ColorSpace::Bt470bg | ColorSpace::Smpte170m) => space,
        _ if video.height() < 720 => ColorSpace::Smpte170m,
        _ => ColorSpace::Bt709,
    });
}

/// Refuses an out-point past the end of the clip's file (#1894).
///
/// A replaced source, or a file edited on disk, can be shorter than the trim the
/// clip was given. The decoder would then end early and the clip play short with the
/// export reporting success. The out-point is a source time, so it is compared with
/// the file's own length; one frame of the timeline is allowed for a container whose
/// stated length rounds the last frame off. A clip with no out-point, a still
/// image, or a file whose length cannot be read, is not checked.
fn check_out_point(
    track: &Track,
    kind: TrackKind,
    clip: &Clip,
    frame_rate: ff_format::Rational,
) -> Result<(), TimelineError> {
    // A still image is held for as long as its clip lasts, so it has no end to pass.
    let Some(out_point) = clip.out_point.filter(|_| !clip_is_still(clip)) else {
        return Ok(());
    };
    // A sound is measured by its own stream: the picture of the same file can be
    // longer or shorter. A clip placed by frame index has its sound stretched to the
    // index clock, which is what its points are on.
    let sound_length = || {
        let info = ff_probe::open(clip.source_path()?).ok()?;
        Some(
            info.primary_audio()
                .and_then(ff_format::AudioStreamInfo::duration)
                .unwrap_or_else(|| info.duration()),
        )
    };
    let length = if kind == TrackKind::Audio && index_override(clip).is_none() {
        sound_length()
    } else {
        source_length(clip).or_else(sound_length)
    };
    let Some(length) = length.filter(|l| !l.is_zero()) else {
        return Ok(());
    };
    let slack = if frame_rate.is_positive() {
        Duration::from_secs_f64(1.0 / frame_rate.as_f64())
    } else {
        Duration::ZERO
    };
    if out_point > length + slack {
        return Err(TimelineError::OutPointPastSourceEnd {
            track: track.name.clone(),
            kind,
            clip_index: track
                .clips
                .iter()
                .position(|c| c.id == clip.id)
                .unwrap_or(0),
            out_point,
            length,
        });
    }
    Ok(())
}

/// Refuses a channel route naming a channel the source's sound does not have (#2004):
/// the `pan` filter would play silence for it and report success.
fn check_channel_route(path: &Path, route: crate::ChannelRoute) -> Result<(), TimelineError> {
    let unusable = |reason: String| TimelineError::SourceUnusable {
        path: path.display().to_string(),
        reason,
    };
    let info = ff_probe::open(path).map_err(|e| unusable(e.to_string()))?;
    let channels = info
        .audio_streams()
        .first()
        .map(ff_format::AudioStreamInfo::channels)
        .ok_or_else(|| unusable("its channels are routed, but it has no sound".to_string()))?;
    let highest = route.left.max(route.right);
    if u32::from(highest) >= channels {
        return Err(unusable(format!(
            "its sound routes channel {highest}, but it has {channels} channels \
             (counted from 0)"
        )));
    }
    Ok(())
}

/// Refuses a frame-rate override whose recorded file rate is no longer the source's.
///
/// The override times the clip by `read_as / file`, so a file replaced or relinked
/// since the override was made would be placed and stretched by a ratio that no
/// longer describes it, with nothing in the output to say so (#1980).
fn check_reinterpreted_rate(
    path: &Path,
    o: crate::interpretation::FrameRateOverride,
) -> Result<(), TimelineError> {
    let unusable = |reason: String| TimelineError::SourceUnusable {
        path: path.display().to_string(),
        reason,
    };
    let info = ff_probe::open(path).map_err(|e| unusable(e.to_string()))?;
    let actual = info
        .video_streams()
        .first()
        .map(|v| v.frame_rate())
        .ok_or_else(|| {
            unusable("its frame rate is reinterpreted, but it has no video stream".to_string())
        })?;
    if actual != o.file {
        return Err(unusable(format!(
            "its frame rate is reinterpreted from {} fps, but the file now reports {} fps; \
             make the override again",
            o.file, actual
        )));
    }
    Ok(())
}

/// The size a clip's picture is displayed at when its pixels are not square: the
/// probed display width (coded width times the sample aspect ratio) and the coded
/// height. `None` for a square-pixel or untagged source, a generated source, or one
/// that cannot be probed, which all render at their coded size as before (#1976).
pub(crate) fn clip_display_size(clip: &Clip) -> Option<(u32, u32)> {
    let src = clip.source_path()?;
    let info = match ff_probe::open(src) {
        Ok(info) => info,
        Err(e) => {
            log::debug!("display size skipped: cannot probe {}: {e}", src.display());
            return None;
        }
    };
    let video = info.video_streams().first()?;
    // An override wins over the file, including a 1:1 that undoes a wrong tag (#1978).
    let sar = clip
        .interpretation
        .pixel_aspect_ratio
        .or_else(|| video.sample_aspect_ratio())?;
    if sar == ff_format::Rational::new(1, 1) {
        return None;
    }
    let Some(width) = display_width_for(video.width(), sar) else {
        log::warn!(
            "sample aspect ratio ignored: display width out of range path={} sar={sar}",
            src.display()
        );
        return None;
    };
    Some((width, video.height()))
}

/// The width `coded_width` pixels of `sar` are displayed at, rounded to an even number
/// as `VideoStreamInfo::display_width` rounds a file's own ratio, or `None` outside
/// 2..=`MAX_DISPLAY_WIDTH`. The ratio comes from the file or a caller, so a corrupt or
/// hostile one could ask for a frame of any width; past the largest frame a codec is
/// expected to handle, the clip renders at its coded size instead of allocating it.
fn display_width_for(coded_width: u32, sar: ff_format::Rational) -> Option<u32> {
    let exact = (f64::from(coded_width) * sar.as_f64() / 2.0).round() * 2.0;
    // In range, `exact` is a whole number that fits a u32.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (2.0..=f64::from(MAX_DISPLAY_WIDTH))
        .contains(&exact)
        .then_some(exact as u32)
}

/// The widest picture a non-square-pixel source may be stretched to (#1976).
const MAX_DISPLAY_WIDTH: u32 = 16_384;

/// Whether a probed source is one image rather than a moving picture.
///
/// Two conditions, because either alone is wrong:
///
/// 1. **The demuxer is an image demuxer.** `FFmpeg` reads a lone image through a
///    `<codec>_pipe` demuxer or through `image2`; measured, a PNG reports `png_pipe` and a
///    JPEG `image2`, against `mov,mp4,m4a,3gp,3g2,mj2` for a video file. The `_pipe`
///    suffix is a family rule rather than a list that has to be kept up to date.
/// 2. **The probe found at most one frame.** `image2` is also the demuxer for an image
///    *sequence*, which is a moving source and must not be held on its first frame. A
///    still reports no frame count at all (the measured PNG and JPEG both do), where a
///    video file reports one: 180 and 1514 for the two committed fixtures.
///
/// A frame count is trusted only to exclude, never to include, so a format that reports
/// nothing is not thereby a still.
fn is_still_source(format: &str, frame_count: Option<u64>) -> bool {
    let image_demuxer = format == "image2" || format.ends_with("_pipe");
    let at_most_one_frame = frame_count.is_none_or(|n| n <= 1);
    image_demuxer && at_most_one_frame
}

/// Refuses a render that wrote nothing usable (#1918): no video frames where the
/// timeline has video tracks, no samples where it has sound, or nothing at all.
fn check_rendered(
    video_frames: u64,
    audio_samples: u64,
    expected_video: bool,
    expected_audio: bool,
) -> Result<(), TimelineError> {
    let missing_video = expected_video && video_frames == 0;
    let missing_audio = expected_audio && audio_samples == 0;
    if !missing_video && !missing_audio && video_frames + audio_samples > 0 {
        return Ok(());
    }
    let expected = match (expected_video, expected_audio) {
        (true, true) => "video and sound",
        (true, false) => "video",
        (false, true) => "sound",
        (false, false) => "no active clips",
    };
    Err(TimelineError::EmptyOutput {
        video_frames,
        audio_samples,
        expected: expected.to_string(),
    })
}

/// How long the composition is: the latest point any active video clip reaches.
///
/// This is the composition's own length, not any one layer's. The background canvas
/// is generated for exactly this long and the GPU drain runs for exactly this long,
/// so neither route ends at whichever track or clip happens to be last in a vector.
/// Ending there is what made an export depend on list order rather than on where its
/// clips sit in time, and what let a short overlay truncate a longer programme
/// (#1803).
///
/// A transition is **not** subtracted. It preserves the timeline length, being fed by
/// the outgoing clip's handle rather than by material taken out of the timeline,
/// which is the same reading the cross-fade bookkeeping in `render_inner`
/// takes.
///
/// `None` when any active clip's length cannot be established: no `out_point`, and the
/// source could not be probed for one. Both routes then keep their older behaviour,
/// because the alternative is inventing a length for a clip that runs to end-of-file.
///
/// # Why this counts frames rather than adding seconds
///
/// The length is quantised to whole frames at `frame_rate`, **per clip**, as
/// `offset_frames(offset) + derive::clip_slots(clip)`: the frame the clip's end rounds to
/// by the placement's own rule (#1972). Both routes make every layer fill
/// exactly its slots, holding its last frame or cutting it, so the canvas, the GPU drain
/// and the layer agree by construction rather than by predicting what the filters emit,
/// which #1974 measured cannot be done.
///
/// The history this replaces: a length in seconds left the canvas a slot longer than the
/// layer (#1862), and the per-clip `ceil(content * fps)` that fixed it counted the shared
/// frame of two adjacent clips twice whenever they met between frames, which added a
/// background slot to the end of the export (#1972).
fn composition_end(
    video_tracks: &[Track],
    any_video_solo: bool,
    frame_rate: f64,
) -> Option<Duration> {
    // A rate that is not a positive number makes every count below meaningless. Written
    // as a positive test so a `NaN` rate is rejected too, which `<= 0.0` would let past.
    if !frame_rate.is_finite() || frame_rate <= 0.0 {
        return None;
    }
    let mut end_frames = 0.0_f64;
    for track in video_tracks {
        if !track.is_active(any_video_solo) {
            continue;
        }
        for clip in &track.clips {
            let source_secs = if let Some(d) = clip.duration() {
                d.as_secs_f64()
            } else {
                // `?` rather than a default: an unknown length has to propagate, not
                // be read as zero.
                let decoder = VideoDecoder::open(clip.source_path()?).build().ok()?;
                let total = decoder.duration().as_secs_f64();
                clip.in_point
                    .map_or(total, |ip| (total - ip.as_secs_f64()).max(0.0))
            };
            let span = crate::transition::composited_secs(source_secs, clip.playback_rate());
            // The lead-in comes from `derive::offset_frames`, the same rule the emitted
            // `OffsetPts` is snapped with, so the canvas ends on the frame the layer
            // actually starts from. Deriving it separately here is what left the two a
            // slot apart (#1862). The content is the clip's slots from `derive`, its end
            // rounded by the same rule, so adjacent clips tile without a slot counted twice
            // (#1972); a clip shorter than a frame still contributes one.
            let lead_in = crate::derive::offset_frames(clip.offset.as_secs_f64(), frame_rate)?;
            // The slots `derive::clip_slots` defines, which both routes now make the
            // layer fill exactly (#1972); through the same rounding for a clip whose
            // length had to be decoded.
            #[allow(clippy::cast_precision_loss)]
            let content =
                crate::derive::slots_for_span(clip.offset.as_secs_f64(), span, frame_rate)? as f64;
            end_frames = end_frames.max(lead_in + content);
        }
    }
    // `try_from_secs_f64` rather than the panicking form: a frame count that overflows a
    // `Duration` is a length that cannot be established, which is what `None` means here
    // and is already handled by both routes.
    (end_frames >= 1.0)
        .then(|| Duration::try_from_secs_f64(end_frames / frame_rate).ok())
        .flatten()
}

/// Drains a built CPU composition [`FilterGraph`] to the encoder (the historical
/// export video loop). `tick()` runs before each pull so per-frame animation entries
/// update the filter parameters; `on_progress` is invoked after each push and
/// returning `false` cancels with [`TimelineError::Cancelled`].
fn drain_composited_graph(
    mut vgraph: FilterGraph,
    encoder: &mut VideoEncoder,
    on_progress: &(impl Fn(&Progress) -> bool + Send),
    start: Instant,
    total_frames: Option<u64>,
    frame_rate: f64,
) -> Result<(), TimelineError> {
    let mut video_idx: u32 = 0;
    loop {
        #[allow(clippy::cast_precision_loss)] // frame index fits comfortably in f64 mantissa
        let pts = Duration::from_secs_f64(f64::from(video_idx) / frame_rate);
        vgraph.tick(pts);
        match vgraph.pull_video().map_err(TimelineError::Filter)? {
            Some(frame) => {
                encoder.push_video(&frame).map_err(TimelineError::Encode)?;
                video_idx = video_idx.saturating_add(1);
                let progress = Progress {
                    frames_processed: u64::from(video_idx),
                    total_frames,
                    elapsed: start.elapsed(),
                };
                if !on_progress(&progress) {
                    return Err(TimelineError::Cancelled);
                }
            }
            None => break,
        }
    }
    Ok(())
}

/// Resolves a clip's effective duration for a fade-out start offset, probing the
/// source only when a fade-out actually needs it. `None` = no fade-out, or the
/// duration could not be determined.
fn audio_fade_out_eff_dur(clip: &Clip) -> Option<Duration> {
    if clip.fade_out == Duration::ZERO {
        return None;
    }
    clip.duration().or_else(|| {
        // A clip placed by frame index runs to its index length, the clock its
        // in-point is on (#1988).
        source_length(clip).map(|total| match clip.in_point {
            Some(ip) => total.saturating_sub(ip),
            None => total,
        })
    })
}

/// How long a file clip's source lasts on the clock its points are on: the index
/// clock for a clip placed by frame index, the video stream's own length otherwise.
/// `None` for a generated source or a file that cannot be read.
pub(crate) fn source_length(clip: &Clip) -> Option<Duration> {
    let src = clip.source_path()?;
    match index_override(clip) {
        Some(o) => ff_probe::frame_times(src)
            .ok()
            .map(|times| index_clock_length(times.len(), o)),
        None => VideoDecoder::open(src).build().ok().map(|d| d.duration()),
    }
}

/// Pulls a source-only audio graph to end-of-stream into a frame buffer, ticking
/// the animation clock by each chunk's duration so any volume automation stays
/// sample-accurate.
fn drain_source_audio(graph: &mut FilterGraph) -> Result<Vec<AudioFrame>, TimelineError> {
    let mut out = Vec::new();
    let mut pts = Duration::ZERO;
    loop {
        graph.tick(pts);
        match graph.pull_audio().map_err(TimelineError::Filter)? {
            Some(frame) => {
                pts += frame.duration();
                out.push(frame);
            }
            None => break,
        }
    }
    Ok(out)
}

/// `track` declared at the mix's rate and layout (#1823). The mixer converts every
/// input to its own layout whatever the declaration says, and `FFmpeg`'s format
/// negotiation resamples the rate, so a source with more channels than the layout
/// is mixed down only because the layout was asked for.
fn at_rate(
    mut track: ff_filter::AudioTrack,
    (rate, layout): (u32, ChannelLayout),
) -> ff_filter::AudioTrack {
    track.sample_rate = rate;
    track.channel_layout = layout;
    track
}

/// Refuses a clip whose sound needs processing defined for two channels (balance pan,
/// channel routing) when the delivery is not stereo (#1823). Mixed into another
/// layout it would be silently treated as stereo, which is the defect the layout
/// setting exists to remove.
fn check_stereo_only_processing(
    audio_tracks: &[Track],
    any_audio_solo: bool,
    layout: ChannelLayout,
) -> Result<(), TimelineError> {
    for track in audio_tracks.iter().filter(|t| t.is_active(any_audio_solo)) {
        for clip in &track.clips {
            let Some(path) = clip.source_path() else {
                continue;
            };
            let panned = !matches!(
                derive::audio_pan(clip, &track.automation),
                ff_filter::AnimatedValue::Static(p) if p == 0.0
            );
            let routed = clip.interpretation.channels.is_some();
            if panned || routed {
                return Err(TimelineError::SourceUnusable {
                    path: path.to_string_lossy().into_owned(),
                    reason: format!(
                        "its {} is defined for stereo, and the delivery is {layout:?}",
                        if routed { "channel routing" } else { "pan" }
                    ),
                });
            }
        }
    }
    Ok(())
}

/// The per-track (pre-mix) audio path: sub-mix each active track's clips, run the
/// track's [`audio_effects`](Track::audio_effects) chain through its own push/pull
/// [`FilterGraph`] (so a two-pass step such as loudness normalization fires), then
/// sum the processed tracks with an additive `amix`. Returns the mixed program
/// audio (before the timeline master bus).
fn mix_tracks_with_effects(
    audio_tracks: &[Track],
    any_audio_solo: bool,
    sound: (u32, ChannelLayout),
) -> Result<Vec<AudioFrame>, TimelineError> {
    let mut track_buffers: Vec<Vec<AudioFrame>> = Vec::new();
    for track in audio_tracks {
        if !track.is_active(any_audio_solo) {
            continue;
        }
        // Sub-mix this track's audio-bearing clips (generated clips carry no audio).
        let mut sub = MultiTrackAudioMixer::new(sound.0, sound.1);
        let mut has_clip = false;
        for clip in &track.clips {
            if clip.source_path().is_none() {
                continue;
            }
            sub = sub.add_track(at_rate(
                derive::audio_track(
                    &sound_clock(clip),
                    &track.automation,
                    audio_fade_out_eff_dur(clip),
                ),
                sound,
            ));
            has_clip = true;
        }
        if !has_clip {
            continue;
        }
        let mut sub_graph = sub.build().map_err(TimelineError::Filter)?;

        // No effect chain: the track's contribution is the raw sub-mix. Otherwise
        // route the sub-mix through the track's push/pull effect graph.
        let processed = if track.audio_effects.is_empty() {
            drain_source_audio(&mut sub_graph)?
        } else {
            let mut fx_builder = FilterGraph::builder();
            for step in &track.audio_effects {
                fx_builder = fx_builder.add_step(step.clone());
            }
            let mut fx = fx_builder.build().map_err(TimelineError::Filter)?;
            let mut pts = Duration::ZERO;
            loop {
                sub_graph.tick(pts);
                match sub_graph.pull_audio().map_err(TimelineError::Filter)? {
                    Some(frame) => {
                        pts += frame.duration();
                        fx.push_audio(0, &frame).map_err(TimelineError::Filter)?;
                    }
                    None => break,
                }
            }
            fx.flush_audio();
            let mut out = Vec::new();
            while let Some(frame) = fx.pull_audio().map_err(TimelineError::Filter)? {
                out.push(frame);
            }
            out
        };
        if !processed.is_empty() {
            track_buffers.push(processed);
        }
    }

    // Sum the processed tracks. One (or zero) track needs no mix; several are
    // combined with an additive `amix`, pushed slot-by-slot in frame-index
    // lockstep so the inputs stay aligned and no input reaches EOF early.
    Ok(match track_buffers.len() {
        0 => Vec::new(),
        1 => track_buffers.into_iter().next().unwrap_or_default(),
        n => {
            let mut amix = FilterGraph::builder()
                .amix(n)
                .build()
                .map_err(TimelineError::Filter)?;
            let max_len = track_buffers.iter().map(Vec::len).max().unwrap_or(0);
            let mut mixed = Vec::new();
            for i in 0..max_len {
                for (slot, buf) in track_buffers.iter().enumerate() {
                    if let Some(frame) = buf.get(i) {
                        amix.push_audio(slot, frame)
                            .map_err(TimelineError::Filter)?;
                    }
                }
                while let Some(frame) = amix.pull_audio().map_err(TimelineError::Filter)? {
                    mixed.push(frame);
                }
            }
            amix.flush_audio();
            while let Some(frame) = amix.pull_audio().map_err(TimelineError::Filter)? {
                mixed.push(frame);
            }
            mixed
        }
    })
}

/// Builder for [`Timeline`].
///
/// Obtain one via [`Timeline::builder()`].
pub struct TimelineBuilder {
    canvas_width: Option<u32>,
    canvas_height: Option<u32>,
    frame_rate: Option<Rational>,
    tempo: Option<Tempo>,
    background: Option<Color>,
    video_tracks: Vec<Track>,
    audio_tracks: Vec<Track>,
    /// See [`TimelineBuilder::lavfi_overlay`].
    lavfi_overlay: Option<String>,
    /// See [`TimelineBuilder::audio_filter`].
    audio_filter: Vec<FilterStep>,
}

impl Default for TimelineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl TimelineBuilder {
    /// Creates a new builder with no tracks and no canvas/frame-rate set.
    pub fn new() -> Self {
        Self {
            canvas_width: None,
            canvas_height: None,
            frame_rate: None,
            tempo: None,
            background: None,
            video_tracks: Vec::new(),
            audio_tracks: Vec::new(),
            lavfi_overlay: None,
            audio_filter: Vec::new(),
        }
    }

    /// Sets the output canvas dimensions in pixels.
    #[must_use]
    pub fn canvas(self, width: u32, height: u32) -> Self {
        Self {
            canvas_width: Some(width),
            canvas_height: Some(height),
            ..self
        }
    }

    /// Sets the colour behind every track, shown wherever no clip draws: around a
    /// source smaller than the canvas, and where a clip is moved or scaled away. Unset,
    /// it is black.
    ///
    /// Two fills are not the background yet and stay black: the corners a rotated clip
    /// leaves inside its own frame, and the bars [`FitMode::Fit`](crate::FitMode::Fit)
    /// pads a clip with.
    ///
    /// A blend mode reads it too. Where nothing lies beneath a layer, the layer blends
    /// against this colour, so a `Multiply` layer there comes out as the layer times
    /// the colour, as it would over a solid clip of that colour.
    ///
    /// The colour must be opaque: [`build`](Self::build) refuses one whose alpha is
    /// below 255 with [`TimelineError::TranslucentBackground`]. A see-through programme
    /// is a different output, not a background.
    ///
    /// The export renders it on both routes. The preview does not yet:
    /// `TimelinePlayer::open` refuses a timeline that sets one rather
    /// than show it over black.
    #[must_use]
    pub fn background(self, color: Color) -> Self {
        Self {
            background: Some(color),
            ..self
        }
    }

    /// Sets the tempo musical positions are counted against.
    ///
    /// Leaving it unset is normal: an edit that is not music-driven has no tempo, and a
    /// beat-addressed command on such a timeline is refused rather than guessed.
    #[must_use]
    pub fn tempo(self, tempo: Tempo) -> Self {
        Self {
            tempo: Some(tempo),
            ..self
        }
    }

    /// Sets the output frame rate.
    ///
    /// A ratio, so the rate is unambiguous: `Rational::new(30000, 1001)` is NTSC, and
    /// `30.into()` is thirty. There is deliberately no decimal form, because `29.97` is
    /// a different rate from `30000/1001` and only the caller knows which was meant
    /// (#1947).
    ///
    /// [`build`](Self::build) returns
    /// [`TimelineError::InvalidFrameRate`](crate::TimelineError::InvalidFrameRate) for a
    /// rate that is not positive, which for a ratio includes a zero denominator.
    #[must_use]
    pub fn frame_rate(self, rate: Rational) -> Self {
        Self {
            frame_rate: Some(rate),
            ..self
        }
    }

    /// Appends a video track holding `clips` (default flags, no name). Track 0
    /// (first call) is the bottom layer.
    ///
    /// Use [`video_track_with`](Self::video_track_with) to append a track with a
    /// name or mute/solo/enabled/lock flags set.
    #[must_use]
    pub fn video_track(self, clips: Vec<Clip>) -> Self {
        self.video_track_with(Track::new(clips))
    }

    /// Appends a preconfigured video [`Track`] (name, mute/solo/enabled/lock).
    #[must_use]
    pub fn video_track_with(self, track: Track) -> Self {
        let mut video_tracks = self.video_tracks;
        video_tracks.push(track);
        Self {
            video_tracks,
            ..self
        }
    }

    /// Appends an audio track holding `clips` (default flags, no name).
    #[must_use]
    pub fn audio_track(self, clips: Vec<Clip>) -> Self {
        self.audio_track_with(Track::new(clips))
    }

    /// Appends a preconfigured audio [`Track`] (name, mute/solo/enabled/lock).
    #[must_use]
    pub fn audio_track_with(self, track: Track) -> Self {
        let mut audio_tracks = self.audio_tracks;
        audio_tracks.push(track);
        Self {
            audio_tracks,
            ..self
        }
    }

    /// Sets a video-layer animation on the video track at `track_index` (its
    /// position among the video tracks added so far).
    ///
    /// The animation is stored on the [`Track`] itself (see
    /// [`TrackAutomation`](crate::TrackAutomation)), so it stays with that track
    /// through reordering or removal. Add the video track first; an out-of-range
    /// `track_index` is ignored with a `log::warn!`.
    #[must_use]
    pub fn video_animation(
        mut self,
        track_index: usize,
        property: VideoProperty,
        animation: AnimationTrack<f64>,
    ) -> Self {
        if let Some(track) = self.video_tracks.get_mut(track_index) {
            track.automation.set_video(property, animation);
        } else {
            log::warn!("video_animation ignored: no video track at index={track_index}");
        }
        self
    }

    /// Sets an audio-track animation on the audio track at `track_index` (its
    /// position among the audio tracks added so far).
    ///
    /// The animation is stored on the [`Track`] itself (see
    /// [`TrackAutomation`](crate::TrackAutomation)), so it stays with that track
    /// through reordering or removal. Add the audio track first; an out-of-range
    /// `track_index` is ignored with a `log::warn!`.
    #[must_use]
    pub fn audio_animation(
        mut self,
        track_index: usize,
        property: AudioProperty,
        animation: AnimationTrack<f64>,
    ) -> Self {
        if let Some(track) = self.audio_tracks.get_mut(track_index) {
            track.automation.set_audio(property, animation);
        } else {
            log::warn!("audio_animation ignored: no audio track at index={track_index}");
        }
        self
    }

    /// Sets an `FFmpeg` `lavfi` filtergraph string that is composited as the topmost
    /// video layer during rendering.
    ///
    /// The string is interpreted by `FFmpeg`'s `lavfi` virtual demuxer via the `movie`
    /// filter's `format_name=lavfi` option. Use `drawtext` to render text titles, or
    /// chain multiple filter expressions with `,`:
    ///
    /// ```ignore
    /// builder.lavfi_overlay(
    ///     "color=s=1920x1080:c=black@0.0,\
    ///      drawtext=text='Hello World':fontsize=48:fontcolor=white:\
    ///      x=(w-text_w)/2:y=(h-text_h)/2"
    /// )
    /// ```
    ///
    /// When not set (the default) no overlay is added and the rendering path is unchanged.
    #[must_use]
    pub fn lavfi_overlay(self, filter: impl Into<String>) -> Self {
        Self {
            lavfi_overlay: Some(filter.into()),
            ..self
        }
    }

    /// Sets a timeline-level (master bus) audio effect chain applied to the final
    /// mix on render.
    ///
    /// The steps run in order on the whole program's mixed audio, after the
    /// multi-track mix and before the encoder — the natural place for loudness
    /// normalization ([`FilterStep::LoudnessNormalize`]). When not set (the
    /// default, an empty chain) the audio path is unchanged. Per-track (pre-mix)
    /// effects are a separate feature (see issue #1446).
    #[must_use]
    pub fn audio_filter(self, steps: Vec<FilterStep>) -> Self {
        Self {
            audio_filter: steps,
            ..self
        }
    }

    /// Builds the [`Timeline`].
    ///
    /// # Errors
    ///
    /// - [`TimelineError::NoInput`] — both track lists are empty
    /// - [`TimelineError::ClipNotFound`] — canvas/fps auto-probe needed but
    ///   the first video clip's source file does not exist
    /// - [`TimelineError::Decode`] — the first video clip could not be opened
    /// - [`TimelineError::TranslucentBackground`] — the background is not opaque
    pub fn build(self) -> Result<Timeline, TimelineError> {
        if self.video_tracks.is_empty() && self.audio_tracks.is_empty() {
            return Err(TimelineError::NoInput);
        }
        // Refused rather than drawn opaque: the alpha would otherwise be dropped
        // without a word, and a translucent programme is what alpha output is for.
        if let Some(color) = self.background
            && color.a != u8::MAX
        {
            return Err(TimelineError::TranslucentBackground { color });
        }

        // A clip whose source cannot serve the track it was placed on. The builder
        // reaches this state with no command at all, so `apply`'s guard is not enough.
        // Checked before ids are stamped, because the caller has not seen
        // them: the track's name and the clip's position are what it can act on.
        for (tracks, kind) in [
            (&self.video_tracks, TrackKind::Video),
            (&self.audio_tracks, TrackKind::Audio),
        ] {
            for track in tracks {
                if let Some(index) = track
                    .clips
                    .iter()
                    .position(|clip| !clip.source.serves_track_kind(kind))
                {
                    return Err(TimelineError::ClipCannotServeTrack {
                        track: track.name.clone(),
                        kind,
                        clip_index: index,
                    });
                }
            }
        }

        // A source the render cannot use, refused while the user still knows which file
        // they picked (#1850). `build` is where a rule that needs to read a file lives;
        // the edit path cannot, because it is pure.
        for (path, kinds) in required_source_kinds(&self.video_tracks, &self.audio_tracks) {
            let info = ff_probe::open(path).map_err(|e| TimelineError::SourceUnusable {
                path: path.display().to_string(),
                reason: format!("the container could not be opened ({e})"),
            })?;
            for kind in kinds {
                if !source_serves_kind(&info, kind) {
                    return Err(TimelineError::SourceUnusable {
                        path: path.display().to_string(),
                        reason: format!(
                            "it carries no {} stream this build can decode, \
                             but it sits on a {kind:?} track",
                            match kind {
                                TrackKind::Video => "video",
                                TrackKind::Audio => "audio",
                            }
                        ),
                    });
                }
            }
        }

        let canvas_explicit = self.canvas_width.is_some() && self.canvas_height.is_some();
        let (canvas_width, canvas_height, frame_rate) = self.resolve_canvas_and_fps()?;

        // After resolution rather than before, so a rate that came from probing a
        // source is judged too: a file reporting a nonsense rate is the same broken
        // document as a caller passing one (#1932).
        // `Rational::is_positive()` is `num > 0 && den > 0`, so this rejects every
        // degenerate ratio in one call: `0/1`, a negative, and a zero denominator, which
        // `as_f64()` would report as infinity or NaN. A ratio does not remove the
        // degenerate cases, it respells them (#1947).
        if !frame_rate.is_positive() {
            return Err(TimelineError::InvalidFrameRate { rate: frame_rate });
        }

        // Stamp stable ids from monotonic counters (0 = unset; ids start at 1),
        // video tracks first. The final counter values are stored so later edits
        // (`AddClip` / `AddTrack`) keep minting fresh, never-reused ids.
        let mut next_track_id: u64 = 1;
        let mut next_clip_id: u64 = 1;
        let mut next_effect_id: u64 = 1;
        let mut video_tracks = self.video_tracks;
        let mut audio_tracks = self.audio_tracks;
        for track in video_tracks.iter_mut().chain(audio_tracks.iter_mut()) {
            track.id = TrackId::from_raw(next_track_id);
            next_track_id += 1;
            for clip in &mut track.clips {
                clip.id = ClipId::from_raw(next_clip_id);
                next_clip_id += 1;
                for effect in &mut clip.effects {
                    effect.id = EffectId::from_raw(next_effect_id);
                    next_effect_id += 1;
                }
            }
        }

        Ok(Timeline {
            canvas_width,
            canvas_height,
            canvas_explicit,
            frame_rate,
            tempo: self.tempo,
            background: self.background,
            video_tracks,
            audio_tracks,
            next_clip_id,
            next_track_id,
            next_marker_id: 1,
            next_group_id: 1,
            next_effect_id,
            markers: Vec::new(),
            lavfi_overlay: self.lavfi_overlay,
            audio_filter: self.audio_filter,
        })
    }

    /// Resolves canvas dimensions and frame rate.
    ///
    /// When all three values are explicitly set, returns them directly.
    /// Otherwise probes the first video clip with `VideoDecoder`. For
    /// audio-only timelines (no video tracks) falls back to 1920×1080 @ 30 fps.
    fn resolve_canvas_and_fps(&self) -> Result<(u32, u32, Rational), TimelineError> {
        let need_probe = self.canvas_width.is_none()
            || self.canvas_height.is_none()
            || self.frame_rate.is_none();

        // Probe the first video clip when it is file-backed. A leading generated
        // (Text/Solid) clip has no file to probe (`source_path()` is `None`), so
        // the canvas falls through to the 1920x1080@30 default.
        if need_probe
            && let Some(source) = self
                .video_tracks
                .first()
                .and_then(|t| t.clips.first())
                .and_then(|c| c.source_path())
        {
            if !source.exists() {
                return Err(TimelineError::ClipNotFound {
                    path: source.to_string_lossy().into_owned(),
                });
            }
            let vdec = VideoDecoder::open(source).build()?;
            let w = self.canvas_width.unwrap_or_else(|| vdec.width());
            let h = self.canvas_height.unwrap_or_else(|| vdec.height());
            // `frame_rate_exact`, not `frame_rate`: the decoder's decimal cannot
            // represent the broadcast rates, and this value is what every frame
            // position is computed from.
            let fps = self.frame_rate.unwrap_or_else(|| vdec.frame_rate_exact());
            return Ok((w, h, fps));
        }

        // All values explicit, no video tracks (audio-only), or a leading
        // generated clip with no file to probe — fall back for absent values.
        Ok((
            self.canvas_width.unwrap_or(1920),
            self.canvas_height.unwrap_or(1080),
            self.frame_rate.unwrap_or(DEFAULT_FRAME_RATE),
        ))
    }
}

// Timeline -> Scene derivation (real-time preview)

/// Projects one video clip into a [`ScenePlacement`](ff_preview::ScenePlacement).
/// `is_base` selects the V1 base track, where a crossfade transition contributes a
/// `xfade_dur`; overlays force zero (matching the compositor).
///
/// `transition` and `handle` are this clip's two placement quantities:
/// how long its own transition really lasts, and how far past its out-point it has to
/// keep producing video for the next clip's. Both come from the caller, which resolves
/// the whole track through `transition::effective_durations` -- the same rule the export
/// derives from, so the two routes cannot disagree. Overlays force both to zero,
/// matching the compositor.
#[cfg(feature = "preview")]
fn video_placement(
    clip: &Clip,
    is_base: bool,
    transition: Duration,
    handle: Duration,
    automation: &crate::track::TrackAutomation,
    canvas_width: u32,
    canvas_height: u32,
) -> ff_preview::ScenePlacement {
    let (xfade_dur, video_handle) = if is_base {
        (transition, handle)
    } else {
        (Duration::ZERO, Duration::ZERO)
    };
    // Carry the transition kind (not just its duration) so preview renders the
    // actual xfade kind; overlays force no transition (matching the compositor).
    let xfade_kind = if xfade_dur.is_zero() {
        None
    } else {
        clip.transition
    };
    // File clips decode; generated (Text/Solid) clips are rendered by the runner
    // via ff-filter's SolidSource/TextSource (the same filters export uses).
    let source = match &clip.source {
        crate::clip::ClipSource::File(path) => ff_preview::SceneSource::File(path.clone()),
        crate::clip::ClipSource::Text(spec) => ff_preview::SceneSource::Text(spec.clone()),
        crate::clip::ClipSource::Solid(color) => ff_preview::SceneSource::Solid(*color),
        // Held like Solid and Text, from the raster the export's still holds (#1906).
        crate::clip::ClipSource::Shape(spec) => ff_preview::SceneSource::Shape(spec.clone()),
    };
    let mut placement = ff_preview::ScenePlacement::new(source, clip.offset);
    placement.source_range = clip.interpretation.color_range;
    placement.source_matrix = clip.interpretation.color_space;
    placement.frame_index_rate = index_override(clip).map(|o| o.file.as_f64());
    placement.channel_route = clip.interpretation.channels.map(|r| (r.left, r.right));
    placement.in_point = clip.in_point.unwrap_or(Duration::ZERO);
    placement.out_point = clip.out_point;
    placement.speed = clip.playback_rate().max(0.01);
    placement.xfade_dur = xfade_dur;
    placement.xfade_kind = xfade_kind;
    placement.video_handle = video_handle;
    placement.opacity = clip.opacity.clamp(0.0, 1.0);
    // The single derive: preview and export build their video layers from the
    // same `avio::derive`, so the timeline-level animations (scale/rotation and
    // the opacity/x/y track-level fallbacks) reach the preview too.
    placement.layer = crate::derive::realtime_descriptor(
        clip,
        automation,
        canvas_width,
        canvas_height,
        clip_display_size(clip),
    );
    placement.fade_in = clip.fade_in;
    placement.fade_out = clip.fade_out;
    // V1 clip audio has no dedicated audio-track counterpart in export (which
    // mixes only `audio_tracks`), so its volume is the per-clip merge only.
    placement.volume = crate::derive::audio_volume(clip, &crate::track::TrackAutomation::default());
    // The same shared derive as export, so preview pitch matches export.
    placement.pitch = crate::derive::audio_pitch(clip);
    // The pan 3-way merge, same shared derive as export.
    placement.pan = crate::derive::audio_pan(clip, &crate::track::TrackAutomation::default());
    placement
}

/// Projects one audio-only clip into a [`SceneAudioPlacement`](ff_preview::SceneAudioPlacement).
/// `automation` is the audio track's [`TrackAutomation`](crate::track::TrackAutomation).
#[cfg(feature = "preview")]
fn audio_placement(
    clip: &Clip,
    automation: &crate::track::TrackAutomation,
) -> ff_preview::SceneAudioPlacement {
    let source = clip
        .source_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut placement = ff_preview::SceneAudioPlacement::new(source, clip.offset);
    placement.frame_index_rate = index_override(clip).map(|o| o.file.as_f64());
    placement.channel_route = clip.interpretation.channels.map(|r| (r.left, r.right));
    placement.in_point = clip.in_point.unwrap_or(Duration::ZERO);
    placement.out_point = clip.out_point;
    placement.speed = clip.playback_rate().max(0.01);
    placement.fade_in = clip.fade_in;
    placement.fade_out = clip.fade_out;
    // The single derive: the volume 3-way merge (incl. the track-level
    // `volume` automation) reaches preview, matching export.
    placement.volume = crate::derive::audio_volume(clip, automation);
    // The same shared derive as export, so preview pitch matches export.
    placement.pitch = crate::derive::audio_pitch(clip);
    // The pan 3-way merge (incl. the track-level `pan` automation), matching export.
    placement.pan = crate::derive::audio_pan(clip, automation);
    placement
}

#[cfg(feature = "preview")]
impl Timeline {
    /// Projects this timeline into a primitive [`Scene`](ff_preview::Scene) for the
    /// real-time preview runner. Media-dependent resolution (durations, audio
    /// presence, frame size) happens later in
    /// [`ScenePlayer::open`](ff_preview::ScenePlayer::open).
    ///
    /// Video track `0` is the V1 base (crossfade transitions apply); tracks `1..`
    /// are overlays (transitions forced off, matching the compositor).
    ///
    /// The timeline's [`background`](Self::background) is not carried: a `Scene`
    /// has no background colour, and
    /// `TimelinePlayer::open` refuses a timeline that sets one.
    ///
    /// This is otherwise a pure model projection, with one exception: a **transition
    /// boundary** is probed, because its duration is clamped to the handle the
    /// outgoing clip has left, and only the source knows how long that is.
    /// Both routes read it through the same `transition::effective_durations`, so
    /// preview and export cannot blend over different spans. The base track's
    /// boundaries are resolved in one pass, so the cost is one probe per *transition* —
    /// not per clip, and not two per transition — and a timeline without transitions
    /// still re-derives with no I/O at all.
    #[must_use]
    pub fn to_scene(&self) -> ff_preview::Scene {
        // Inactive tracks (disabled, muted, or shadowed by a solo elsewhere in the
        // list) project no placements, but keep their slot so the base-track
        // (index 0) rule stays aligned; track-level automation lives on the track.
        let any_video_solo = self.video_tracks.iter().any(|t| t.solo);
        let video_tracks = self
            .video_tracks
            .iter()
            .enumerate()
            .map(|(track_idx, track)| {
                ff_preview::SceneVideoTrack::new(if track.is_active(any_video_solo) {
                    // Resolved once per track, and only for the base track: overlays
                    // force their transitions off, so probing them would be pure cost.
                    let boundaries = if track_idx == 0 {
                        crate::transition::effective_durations(&track.clips)
                    } else {
                        Vec::new()
                    };
                    let at = |i: usize| boundaries.get(i).copied().unwrap_or(Duration::ZERO);
                    // A disabled clip is placed as contributing nothing, as the export
                    // renders it (#1878), so the scene keeps its length and layout.
                    (0..track.clips.len())
                        .map(|clip_idx| {
                            video_placement(
                                &track.clips[clip_idx].as_rendered(),
                                track_idx == 0,
                                at(clip_idx),
                                at(clip_idx + 1),
                                &track.automation,
                                self.canvas_width,
                                self.canvas_height,
                            )
                        })
                        .collect()
                } else {
                    Vec::new()
                })
            })
            .collect();

        let any_audio_solo = self.audio_tracks.iter().any(|t| t.solo);
        let audio_tracks = self
            .audio_tracks
            .iter()
            .map(|track| {
                ff_preview::SceneAudioTrack::new(if track.is_active(any_audio_solo) {
                    track
                        .clips
                        .iter()
                        .map(|clip| audio_placement(&clip.as_rendered(), &track.automation))
                        .collect()
                } else {
                    Vec::new()
                })
            })
            .collect();

        // The scene carries a decimal; the conversion is the usual boundary one.
        let mut scene = ff_preview::Scene::new(self.frame_rate().as_f64().max(1.0));
        // Always concrete: explicit, or probed from the first clip at build. The
        // preview places every layer on this canvas exactly as the export does,
        // so an implicit canvas must not leave the runner to derive
        // its own from the base frame.
        scene.canvas = Some((self.canvas_width, self.canvas_height));
        scene.lavfi_overlay.clone_from(&self.lavfi_overlay);
        scene.video_tracks = video_tracks;
        scene.audio_tracks = audio_tracks;
        scene
    }
}

/// Which track kinds each existing file-backed source has to serve.
///
/// Separated from the probing so the "once per distinct path" guarantee is a property
/// of this map rather than of an incidental cache: a source used by forty clips is one
/// key, and a source used by a video and an audio track is one key with two kinds
/// (#1850).
///
/// A generated (`Text`/`Solid`) source has no file, and a path that does not exist is
/// a relink case rather than a broken document, so both are skipped.
fn required_source_kinds<'a>(
    video_tracks: &'a [Track],
    audio_tracks: &'a [Track],
) -> Vec<(&'a Path, Vec<TrackKind>)> {
    let mut order: Vec<&Path> = Vec::new();
    let mut kinds: HashMap<&Path, Vec<TrackKind>> = HashMap::new();
    for (tracks, kind) in [
        (video_tracks, TrackKind::Video),
        (audio_tracks, TrackKind::Audio),
    ] {
        for clip in tracks.iter().flat_map(|tr| tr.clips.iter()) {
            let Some(path) = clip.source_path() else {
                continue;
            };
            if !path.exists() {
                continue;
            }
            let entry = kinds.entry(path).or_insert_with(|| {
                order.push(path);
                Vec::new()
            });
            if !entry.contains(&kind) {
                entry.push(kind);
            }
        }
    }
    order
        .into_iter()
        .map(|path| {
            let k = kinds.remove(path).unwrap_or_default();
            (path, k)
        })
        .collect()
}

/// Whether a probed source carries a stream of `kind` this build can decode.
///
/// A stream whose `decoder_available` is `None` counts as usable: nobody asked, and a
/// check that rejects working media is worse than the late failure it replaces. Only an
/// explicit `Some(false)` disqualifies a stream (#1850).
fn source_serves_kind(info: &ff_format::MediaInfo, kind: TrackKind) -> bool {
    match kind {
        TrackKind::Video => info
            .video_streams()
            .iter()
            .any(|s| s.decoder_available() != Some(false)),
        TrackKind::Audio => info
            .audio_streams()
            .iter()
            .any(|s| s.decoder_available() != Some(false)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ff_filter::AnimatedValue;

    use super::*;

    #[test]
    fn display_width_for_should_round_like_the_probe_and_refuse_what_cannot_be_allocated() {
        use ff_format::{Rational, VideoStreamInfo};
        // 853 x 4/3 = 1137.3, which only an even rounding turns into 1138.
        for (coded, sar) in [(720, Rational::new(64, 45)), (853, Rational::new(4, 3))] {
            let probed = VideoStreamInfo::builder()
                .width(coded)
                .height(480)
                .sample_aspect_ratio(sar)
                .build()
                .display_width();
            assert_eq!(
                display_width_for(coded, sar),
                Some(probed),
                "{coded} at {sar}"
            );
        }
        assert_eq!(display_width_for(720, Rational::new(64, 45)), Some(1024));
        assert_eq!(
            display_width_for(720, Rational::new(1000, 1)),
            None,
            "too wide"
        );
        assert_eq!(
            display_width_for(720, Rational::new(1, 1000)),
            None,
            "narrower than 2"
        );
    }

    #[test]
    fn position_of_beat_should_be_none_without_a_tempo() {
        let timeline = Timeline::builder()
            .canvas(640, 360)
            .frame_rate(Rational::new(30, 1))
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();

        assert!(timeline.tempo().is_none());
        assert!(
            timeline
                .position_of_beat(Beats::new(Rational::new(1, 1)))
                .is_none()
        );
        assert!(timeline.beat_at(Duration::from_secs(1), 4).is_none());
    }

    #[test]
    fn position_of_beat_and_beat_at_should_round_trip_on_their_own_grid() {
        let timeline = Timeline::builder()
            .canvas(640, 360)
            .frame_rate(Rational::new(30_000, 1001))
            .tempo(Tempo::new(Rational::new(174, 1)).unwrap())
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();

        for (num, den) in [(0, 1), (1, 1), (7, 2), (1, 3), (5, 16), (1740, 1)] {
            let b = Beats::new(Rational::new(num, den));
            let position = timeline.position_of_beat(b).unwrap();
            #[expect(
                clippy::cast_sign_loss,
                reason = "the denominators here are the positive grid sizes above"
            )]
            let back = timeline.beat_at(position, den as u32).unwrap();
            assert_eq!(back.count(), b.count(), "beat {num}/{den}");
        }
    }

    /// Every frame has to read back as itself, at a rate where a frame is not a whole
    /// number of nanoseconds.
    #[test]
    fn frame_at_and_position_of_frame_should_round_trip() {
        for rate in [
            Rational::new(30_000, 1001),
            Rational::new(24_000, 1001),
            Rational::new(30, 1),
            Rational::new(25, 1),
        ] {
            let timeline = Timeline::builder()
                .canvas(640, 360)
                .frame_rate(rate)
                .video_track(vec![Clip::new("a.mp4")])
                .build()
                .unwrap();
            for frame in [0u64, 1, 2, 29, 30, 1799, 1800, 107_892] {
                let back = timeline.frame_at(timeline.position_of_frame(frame));
                assert_eq!(
                    back,
                    frame,
                    "frame {frame} at {}/{} came back as {back}",
                    rate.num(),
                    rate.den()
                );
            }
        }
    }

    #[test]
    fn timecode_at_should_use_drop_frame_at_a_broadcast_rate() {
        let timeline = Timeline::builder()
            .canvas(640, 360)
            .frame_rate(Rational::new(30_000, 1001))
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();

        let tc = timeline
            .timecode_at(timeline.position_of_frame(1800))
            .unwrap();
        assert!(tc.is_drop_frame());
        assert_eq!(tc.to_string(), "00:01:00;02");
    }

    #[test]
    fn timecode_at_should_use_non_drop_where_the_rate_defines_no_dropping() {
        let timeline = Timeline::builder()
            .canvas(640, 360)
            .frame_rate(Rational::new(25, 1))
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();

        let tc = timeline
            .timecode_at(timeline.position_of_frame(1500))
            .unwrap();
        assert!(!tc.is_drop_frame());
        assert_eq!(tc.to_string(), "00:01:00:00");
    }

    /// An existing file, so `required_source_kinds` does not skip it. Any file in the
    /// repository will do; the helper only calls `Path::exists`.
    fn existing_source() -> std::path::PathBuf {
        std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
    }

    /// A second existing file, distinct from [`existing_source`].
    fn second_existing_source() -> std::path::PathBuf {
        std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"))
    }

    /// Forty clips on one source are one key: this is what makes "probed once per
    /// distinct path" a property of the structure rather than of a cache.
    #[test]
    fn required_kinds_should_dedup_a_path_used_by_many_clips() {
        let path = existing_source();
        let clips: Vec<Clip> = (0..40).map(|_| Clip::new(&path)).collect();
        let tracks = vec![Track::new(clips)];
        let required = required_source_kinds(&tracks, &[]);
        assert_eq!(required.len(), 1, "one source, one probe: {required:?}");
        assert_eq!(required[0].1, vec![TrackKind::Video]);
    }

    /// A source that only appears on a later clip must still be judged. Without this,
    /// a loop that looks at the first clip of each track passes every other test here.
    #[test]
    fn required_kinds_should_include_a_source_introduced_by_a_later_clip() {
        let first = existing_source();
        let second = second_existing_source();
        let tracks = vec![Track::new(vec![Clip::new(&first), Clip::new(&second)])];
        let required = required_source_kinds(&tracks, &[]);
        assert_eq!(
            required.len(),
            2,
            "both sources must be judged: {required:?}"
        );
        assert!(
            required.iter().any(|(p, _)| *p == second.as_path()),
            "the source introduced by the second clip is missing: {required:?}"
        );
    }

    #[test]
    fn required_kinds_should_record_both_kinds_for_a_shared_path() {
        let path = existing_source();
        let video = vec![Track::new(vec![Clip::new(&path)])];
        let audio = vec![Track::new(vec![Clip::new(&path)])];
        let required = required_source_kinds(&video, &audio);
        assert_eq!(required.len(), 1, "still one probe: {required:?}");
        assert_eq!(
            required[0].1,
            vec![TrackKind::Video, TrackKind::Audio],
            "both kinds must be judged from the one probe"
        );
    }

    /// A generated source has no file, and a missing one is a relink case rather than a
    /// broken document (the decision recorded in #1850).
    #[test]
    fn required_kinds_should_skip_generated_and_missing_sources() {
        let tracks = vec![Track::new(vec![
            Clip::text(ff_format::TextSpec::new("title")),
            Clip::new("this-file-does-not-exist-9999.mp4"),
        ])];
        assert!(required_source_kinds(&tracks, &[]).is_empty());
    }

    /// A probe result carrying one video and one audio stream, each with the given
    /// `decoder_available` state. `None` is a stream the probe recorded nothing about,
    /// which is a different thing from a stream that is not there (see
    /// [`audio_only`]).
    fn both_streams(video: Option<bool>, audio: Option<bool>) -> ff_format::MediaInfo {
        let mut v = ff_format::stream::VideoStreamInfo::builder();
        if let Some(available) = video {
            v = v.decoder_available(available);
        }
        let mut a = ff_format::stream::AudioStreamInfo::builder();
        if let Some(available) = audio {
            a = a.decoder_available(available);
        }
        ff_format::MediaInfo::builder()
            .path("x.mp4")
            .video_stream(v.build())
            .audio_stream(a.build())
            .build()
    }

    /// A probe result with no video stream at all, like an MP3.
    fn audio_only() -> ff_format::MediaInfo {
        ff_format::MediaInfo::builder()
            .path("x.mp3")
            .audio_stream(
                ff_format::stream::AudioStreamInfo::builder()
                    .decoder_available(true)
                    .build(),
            )
            .build()
    }

    #[test]
    fn a_stream_with_no_decoder_should_not_satisfy_its_kind() {
        let info = both_streams(Some(false), Some(false));
        assert!(!source_serves_kind(&info, TrackKind::Video));
        assert!(!source_serves_kind(&info, TrackKind::Audio));
    }

    /// The fail-open direction: nobody asked, so the source is accepted and the render
    /// is left to fail as it did before. A check that rejects working media would be
    /// worse than the late failure it replaces.
    #[test]
    fn an_unasked_stream_should_satisfy_its_kind() {
        let info = both_streams(None, None);
        assert!(source_serves_kind(&info, TrackKind::Video));
        assert!(source_serves_kind(&info, TrackKind::Audio));
    }

    #[test]
    fn a_decodable_stream_should_satisfy_its_kind() {
        let info = both_streams(Some(true), Some(true));
        assert!(source_serves_kind(&info, TrackKind::Video));
        assert!(source_serves_kind(&info, TrackKind::Audio));
    }

    /// A stream of the needed kind that is absent entirely, which is the file-backed
    /// half of the kind rule relocated from #1927.
    #[test]
    fn an_absent_stream_kind_should_not_be_satisfied() {
        let audio_only = audio_only();
        assert!(!source_serves_kind(&audio_only, TrackKind::Video));
        assert!(source_serves_kind(&audio_only, TrackKind::Audio));
    }

    /// The builder reaches the state with no command at all, so `apply`'s guard is not
    /// enough.
    ///
    /// These are #1932's cases, respelled rather than relaxed. A `Rational` cannot be
    /// `NaN` or infinite, but it degenerates in four ways instead, because
    /// `Rational::new` normalises a negative denominator and does not reject a zero one
    /// (#1947). The table keeps #1932's lesson: `num > 0` and `den > 0` are two halves of
    /// one predicate and each is broken on its own here, so dropping either fails a row.
    #[test]
    fn build_should_refuse_a_degenerate_frame_rate() {
        // `0/1` and `-30/1` break `num > 0`; `30/0` and `0/0` break `den > 0`, and
        // `as_f64` would report those last two as infinity and `NaN`.
        for rate in [
            Rational::new(0, 1),
            Rational::new(-30, 1),
            Rational::new(30, 0),
            Rational::new(0, 0),
        ] {
            let result = Timeline::builder()
                .canvas(1920, 1080)
                .frame_rate(rate)
                .video_track(vec![Clip::new("v.mp4")])
                .build();
            let err = result.unwrap_err();
            // The components rather than `==`: `Rational`'s `PartialEq` cross-multiplies,
            // so `0/0` compares equal to every ratio and two of these rows would pass
            // even if the error named something else.
            assert!(
                matches!(&err, TimelineError::InvalidFrameRate { rate: got } if got.num() == rate.num() && got.den() == rate.den()),
                "expected InvalidFrameRate naming {}/{}, got {err:?}",
                rate.num(),
                rate.den()
            );
        }
    }

    /// The control: the check must not refuse an ordinary rate, including the broadcast
    /// one this whole change exists to be able to hold.
    #[test]
    fn build_should_accept_a_normal_frame_rate() {
        for rate in [Rational::new(30, 1), Rational::new(30000, 1001)] {
            let result = Timeline::builder()
                .canvas(1920, 1080)
                .frame_rate(rate)
                .video_track(vec![Clip::new("v.mp4")])
                .build();
            assert!(
                result.is_ok(),
                "{}/{} is an ordinary rate: {result:?}",
                rate.num(),
                rate.den()
            );
        }
    }

    /// The kind is which list holds the track, so the query has to consult both
    /// (#1927).
    #[test]
    fn track_kind_should_answer_for_both_lists() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![Clip::new("a.mp3")])
            .build()
            .unwrap();
        assert_eq!(
            t.track_kind(t.video_tracks()[0].id),
            Some(crate::ids::TrackKind::Video)
        );
        assert_eq!(
            t.track_kind(t.audio_tracks()[0].id),
            Some(crate::ids::TrackKind::Audio)
        );
    }

    #[test]
    fn track_kind_should_be_none_for_an_unknown_id() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .build()
            .unwrap();
        assert_eq!(t.track_kind(TrackId::UNSET), None);
    }

    /// The builder reaches the state with no command at all, so `apply`'s guard is
    /// not enough (#1927).
    #[test]
    fn build_should_refuse_a_generated_clip_on_an_audio_track() {
        let result = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![
                Clip::text(ff_format::TextSpec::new("title"))
                    .trim(Duration::ZERO, Duration::from_secs(2)),
            ])
            .build();
        let err = result.unwrap_err();
        assert!(
            matches!(
                &err,
                TimelineError::ClipCannotServeTrack {
                    kind: crate::ids::TrackKind::Audio,
                    clip_index: 0,
                    ..
                }
            ),
            "expected ClipCannotServeTrack for the audio track's title, got {err:?}"
        );
    }

    /// The file-backed half stays #1850's: an MP3 on a video track is wrong too, but
    /// deciding it means reading the file.
    #[test]
    fn build_should_accept_a_file_clip_on_an_audio_track() {
        let result = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![Clip::new("a.mp3")])
            .build();
        assert!(
            result.is_ok(),
            "a file source is not judged here: {result:?}"
        );
    }

    /// The predicate that decides whether a clip's frame is held (#1802). Both halves
    /// matter: the demuxer name alone would take an image *sequence* for a still, and the
    /// frame count alone would take any format that does not report one.
    ///
    /// Every value here was measured with `avio::open` on a real file rather than guessed.
    #[test]
    fn is_still_source_should_hold_a_lone_image_and_nothing_else() {
        // A PNG reads through a `<codec>_pipe` demuxer and reports no frame count.
        assert!(is_still_source("png_pipe", None));
        // A JPEG reads through `image2`, which is the same demuxer as a sequence.
        assert!(is_still_source("image2", None));
        // Other `_pipe` demuxers follow the same naming, which is why the rule is the
        // suffix rather than a list that has to be kept up to date.
        assert!(is_still_source("webp_pipe", Some(1)));

        // An `image2` source with more than one frame is a sequence: a moving picture
        // that must not be frozen on its first frame.
        assert!(!is_still_source("image2", Some(180)));
        // A container is not a still however few frames it happens to report, and a
        // format that reports nothing is not thereby an image.
        assert!(!is_still_source("mov,mp4,m4a,3gp,3g2,mj2", Some(1514)));
        assert!(!is_still_source("mov,mp4,m4a,3gp,3g2,mj2", None));
        assert!(!is_still_source("mp3", None));
        assert!(!is_still_source("matroska,webm", Some(1)));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn timeline_to_scene_should_project_clip_fields() {
        use ff_filter::XfadeTransition;

        let timeline = Timeline::builder()
            // Explicit canvas + fps so build() does not probe the fake sources.
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4")
                    .trim(Duration::from_secs(1), Duration::from_secs(3))
                    .offset(Duration::from_millis(500))
                    .with_opacity(0.5)
                    .with_speed(2.0)
                    .with_volume_track(AnimationTrack::new()),
                Clip::new("b.mp4")
                    .with_transition(XfadeTransition::Fade, Duration::from_millis(750)),
            ])
            .video_track(vec![
                // Overlay: a transition here must project as zero.
                Clip::new("overlay.mp4")
                    .with_transition(XfadeTransition::Fade, Duration::from_millis(400)),
            ])
            .audio_track(vec![
                Clip::new("music.mp3")
                    .with_fade_in(Duration::from_millis(200))
                    .with_fade_out(Duration::from_millis(300))
                    .volume(-6.0),
            ])
            .build()
            .unwrap();

        let scene = timeline.to_scene();

        assert!((scene.fps - 30.0).abs() < f64::EPSILON);
        assert_eq!(scene.canvas, Some((1920, 1080)));
        assert_eq!(scene.video_tracks.len(), 2);
        assert_eq!(scene.audio_tracks.len(), 1);

        let base = &scene.video_tracks[0].placements[0];
        assert!(
            matches!(&base.source, ff_preview::SceneSource::File(p) if p.to_str() == Some("a.mp4"))
        );
        assert_eq!(base.offset, Duration::from_millis(500));
        assert_eq!(base.in_point, Duration::from_secs(1));
        assert_eq!(base.out_point, Some(Duration::from_secs(3)));
        assert!((base.speed - 2.0).abs() < f64::EPSILON);
        assert!((base.opacity - 0.5).abs() < f32::EPSILON);
        assert_eq!(base.xfade_dur, Duration::ZERO, "clip 0 has no transition");
        assert_eq!(base.xfade_kind, None, "clip 0 has no transition kind");
        assert!(matches!(base.volume, AnimatedValue::Track(_)));
        assert!(
            matches!(base.layer.opacity, AnimatedValue::Static(v) if (v - 0.5).abs() < f64::EPSILON)
        );

        // The clamp, seen from the projection: none of these paths is a real file, so
        // the handle behind clip 0 is unknown and the boundary degrades to a hard cut.
        // The media-backed case -- where the kind and the full duration do
        // reach the placement -- is
        // `preview_transition_reach::a_derived_scene_should_give_the_outgoing_clip_the_handle_its_transition_needs`,
        // which needs an encoded source and so cannot live here.
        let base1 = &scene.video_tracks[0].placements[1];
        assert_eq!(
            base1.xfade_dur,
            Duration::ZERO,
            "an unreadable source has no handle to feed a transition"
        );
        assert_eq!(
            base1.xfade_kind, None,
            "a transition clamped to nothing must not leave its kind behind, or the \
             runner would arm a zero-length blend"
        );

        let overlay = &scene.video_tracks[1].placements[0];
        assert_eq!(
            overlay.xfade_dur,
            Duration::ZERO,
            "overlay transitions must project as zero"
        );
        assert_eq!(
            overlay.xfade_kind, None,
            "overlay transition kind is forced off"
        );

        let audio = &scene.audio_tracks[0].placements[0];
        assert_eq!(audio.source.to_str(), Some("music.mp3"));
        assert_eq!(audio.fade_in, Duration::from_millis(200));
        assert_eq!(audio.fade_out, Duration::from_millis(300));
        assert!(matches!(audio.volume, AnimatedValue::Static(v) if (v + 6.0).abs() < f64::EPSILON));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_route_timeline_animations_into_the_preview_layer() {
        use ff_filter::{AnimatedValue, Easing, FilterStep, Keyframe};

        // Track 1 (overlay) gets timeline scale_x + rotation animations, and an opacity
        // animation the neutral clip should fall back to (the 3-way merge). The single
        // derive must route all three into the preview placement's layer: opacity as an
        // animated scalar, scale/rotation as self-animating effect steps.
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("base.mp4")])
            .video_track(vec![Clip::new("overlay.mp4")])
            .video_animation(
                1,
                VideoProperty::ScaleX,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear)),
            )
            .video_animation(
                1,
                VideoProperty::Rotation,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 45.0, Easing::Linear)),
            )
            .video_animation(
                1,
                VideoProperty::Opacity,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 1.0, Easing::Linear)),
            )
            .build()
            .unwrap();

        let scene = timeline.to_scene();
        let overlay = &scene.video_tracks[1].placements[0];
        // Opacity animates on the scalar (send_command); scale/rotation move to
        // self-animating effect steps with a neutralized scalar.
        assert!(matches!(overlay.layer.opacity, AnimatedValue::Track(_)));
        assert!(
            matches!(overlay.layer.scale_x, AnimatedValue::Static(v) if (v - 1.0).abs() < 1e-9)
        );
        assert!(matches!(overlay.layer.rotation, AnimatedValue::Static(v) if v.abs() < 1e-9));
        assert!(
            overlay
                .layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::ScaleBy { .. }))
        );
        assert!(
            overlay
                .layer
                .effects
                .iter()
                .any(|s| matches!(s, FilterStep::RotateAnimated { .. }))
        );
    }

    #[test]
    fn check_rendered_should_refuse_what_is_missing() {
        // Mutation: dropping any of the three conditions accepts its row.
        let refused = |v, a, ev, ea| {
            matches!(
                check_rendered(v, a, ev, ea),
                Err(TimelineError::EmptyOutput { .. })
            )
        };
        assert!(
            refused(0, 48_000, true, true),
            "no video where the timeline has it"
        );
        assert!(
            refused(30, 0, true, true),
            "no sound where the timeline has it"
        );
        assert!(refused(0, 0, false, false), "nothing at all");
        assert!(!refused(30, 0, true, false), "no sound expected");
        assert!(!refused(0, 48_000, false, true), "audio only");
        assert!(!refused(30, 48_000, true, true));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_keep_a_disabled_clip_in_place_contributing_nothing() {
        // Mutation: leaving the placement out shortened the preview and changed the
        // layout's count, which a live update could not follow (#1878).
        let two = || {
            vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1)),
                Clip::new("b.mp4")
                    .trim(Duration::ZERO, Duration::from_secs(1))
                    .offset(Duration::from_secs(1)),
            ]
        };
        let mut video = two();
        video[1].enabled = false;
        let mut audio = two();
        audio[1].enabled = false;
        let scene = Timeline::builder()
            .canvas(320, 240)
            .frame_rate(30.into())
            .video_track(video)
            .audio_track(audio)
            .build()
            .unwrap()
            .to_scene();
        let placements = &scene.video_tracks[0].placements;
        assert_eq!(placements.len(), 2);
        assert!((placements[0].opacity - 1.0).abs() < f32::EPSILON);
        assert!(
            placements[1].opacity.abs() < f32::EPSILON,
            "the disabled clip is transparent"
        );
        let sounds = &scene.audio_tracks[0].placements;
        assert_eq!(sounds.len(), 2);
        assert!(
            matches!(sounds[1].volume, ff_filter::AnimatedValue::Static(db) if db <= -100.0),
            "the disabled clip is silent: {:?}",
            sounds[1].volume
        );
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_carry_lavfi_overlay() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .lavfi_overlay("color=s=1920x1080:c=black@0.0")
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        assert_eq!(
            scene.lavfi_overlay.as_deref(),
            Some("color=s=1920x1080:c=black@0.0")
        );
    }

    #[test]
    fn timeline_default_audio_filter_should_be_empty() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();
        assert!(timeline.audio_filter.is_empty());
    }

    #[test]
    fn timeline_builder_audio_filter_should_set_chain() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .audio_filter(vec![FilterStep::Volume(-6.0)])
            .build()
            .unwrap();
        assert_eq!(timeline.audio_filter.len(), 1);
        assert!(matches!(
            timeline.audio_filter[0],
            FilterStep::Volume(v) if (v - (-6.0)).abs() < 1e-9
        ));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_carry_audio_speed_and_merged_volume() {
        use ff_filter::{Easing, Keyframe};

        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![Clip::new("a.mp3").with_speed(2.0)]) // neutral volume
            .audio_animation(
                0,
                AudioProperty::Volume,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, -3.0, Easing::Linear)),
            )
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        let audio = &scene.audio_tracks[0].placements[0];
        assert!((audio.speed - 2.0).abs() < f64::EPSILON);
        // The neutral clip volume falls back to the audio track's `volume` automation.
        assert!(matches!(audio.volume, AnimatedValue::Track(_)));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_carry_pitch() {
        use ff_filter::{Easing, Keyframe};

        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4").with_pitch(3.0)])
            .audio_track(vec![Clip::new("a.mp3").with_pitch(1.0).with_pitch_track(
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 5.0, Easing::Linear)),
            )])
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        // Video-clip audio carries the static per-clip pitch.
        assert!((scene.video_tracks[0].placements[0].pitch - 3.0).abs() < f64::EPSILON);
        // Audio-only clip: a set pitch_track wins over the static pitch, at t=0.
        assert!((scene.audio_tracks[0].placements[0].pitch - 5.0).abs() < f64::EPSILON);
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_carry_clip_pan() {
        use ff_filter::{Easing, Keyframe};

        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4").pan(-0.4)])
            .audio_track(vec![Clip::new("a.mp3")]) // center clip pan
            .audio_animation(
                0,
                AudioProperty::Pan,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.6, Easing::Linear)),
            )
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        // Video-clip audio carries the static per-clip pan.
        assert!(matches!(
            scene.video_tracks[0].placements[0].pan,
            AnimatedValue::Static(x) if (x + 0.4).abs() < 1e-9
        ));
        // Audio-only clip: the center clip pan falls back to the track's pan automation.
        assert!(matches!(
            scene.audio_tracks[0].placements[0].pan,
            AnimatedValue::Track(_)
        ));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_project_text_and_solid_as_scene_source() {
        use ff_format::{Color, TextSpec};

        // #1615: generated (Text/Solid) clips project as SceneSource variants (not an
        // empty path) so the runner renders them; File clips stay File; timeline order
        // is preserved.
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("base.mp4"),
                Clip::text(TextSpec::new("Title")).trim(Duration::ZERO, Duration::from_secs(2)),
                Clip::solid(Color::rgb(255, 0, 0)).trim(Duration::ZERO, Duration::from_secs(1)),
            ])
            .build()
            .unwrap();
        let placements = &timeline.to_scene().video_tracks[0].placements;
        assert!(matches!(
            &placements[0].source,
            ff_preview::SceneSource::File(p) if p.to_str() == Some("base.mp4")
        ));
        assert!(matches!(
            &placements[1].source,
            ff_preview::SceneSource::Text(spec) if spec.text == "Title"
        ));
        assert!(matches!(
            &placements[2].source,
            ff_preview::SceneSource::Solid(c) if *c == Color::rgb(255, 0, 0)
        ));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_drop_disabled_video_track_placements() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track_with(Track::new(vec![Clip::new("base.mp4")]).enabled(false))
            .video_track(vec![Clip::new("overlay.mp4")])
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        assert_eq!(scene.video_tracks.len(), 2, "track slots are preserved");
        assert!(
            scene.video_tracks[0].placements.is_empty(),
            "a disabled track projects no placements"
        );
        assert_eq!(scene.video_tracks[1].placements.len(), 1);
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_drop_muted_video_track_placements() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track_with(Track::new(vec![Clip::new("base.mp4")]).muted(true))
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        assert!(scene.video_tracks[0].placements.is_empty());
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_solo_should_keep_only_soloed_video_tracks() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("base.mp4")]) // not soloed
            .video_track_with(Track::new(vec![Clip::new("overlay.mp4")]).soloed(true))
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        assert!(
            scene.video_tracks[0].placements.is_empty(),
            "a non-soloed track is shadowed when another is soloed"
        );
        assert_eq!(scene.video_tracks[1].placements.len(), 1);
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_drop_muted_audio_track_placements() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track_with(Track::new(vec![Clip::new("a.mp3")]).muted(true))
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        assert!(scene.audio_tracks[0].placements.is_empty());
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_should_drop_disabled_audio_track_placements() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track_with(Track::new(vec![Clip::new("a.mp3")]).enabled(false))
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        assert!(scene.audio_tracks[0].placements.is_empty());
    }

    #[cfg(feature = "preview")]
    #[test]
    fn to_scene_solo_should_keep_only_soloed_audio_tracks() {
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![Clip::new("a.mp3")]) // not soloed
            .audio_track_with(Track::new(vec![Clip::new("b.mp3")]).soloed(true))
            .build()
            .unwrap();
        let scene = timeline.to_scene();
        assert!(
            scene.audio_tracks[0].placements.is_empty(),
            "a non-soloed audio track is shadowed when another is soloed"
        );
        assert_eq!(scene.audio_tracks[1].placements.len(), 1);
    }

    #[test]
    fn timeline_builder_should_err_when_no_tracks() {
        let result = Timeline::builder().build();
        assert!(matches!(result, Err(TimelineError::NoInput)));
    }

    #[test]
    fn render_should_reject_generated_clip_without_out_point() {
        use ff_format::TextSpec;
        // A Text clip with no out_point is infinite; the render pre-check must
        // reject it before touching FFmpeg (deterministic on any machine).
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::text(TextSpec::new("no out_point"))])
            .build()
            .unwrap();
        let out = std::env::temp_dir().join("avio_generated_no_outpoint_test.mp4");
        let result = timeline.render(out, EncoderConfig::builder().build());
        assert!(matches!(
            result,
            Err(TimelineError::GeneratedSourceNeedsDuration)
        ));
    }

    #[test]
    fn render_should_accept_generated_clip_with_out_point_only() {
        use ff_format::Color;
        // Only out_point bounds a generated source (in_point may be unset); the
        // derive emits `Trim { end }` from it. The pre-check must NOT reject this
        // valid, bounded clip. Deterministic on any machine: whatever the render
        // outcome, it must not be GeneratedSourceNeedsDuration.
        let mut clip = Clip::solid(Color::rgb(0, 0, 0));
        clip.out_point = Some(Duration::from_secs(1));
        assert!(clip.in_point.is_none());
        let timeline = Timeline::builder()
            .canvas(160, 90)
            .frame_rate(30.into())
            .video_track(vec![clip])
            .build()
            .unwrap();
        let out = std::env::temp_dir().join("avio_generated_outpoint_only_test.mp4");
        let result = timeline.render(out, EncoderConfig::builder().build());
        assert!(
            !matches!(result, Err(TimelineError::GeneratedSourceNeedsDuration)),
            "an out_point-only generated clip must not be rejected"
        );
    }

    #[test]
    fn build_should_default_canvas_when_first_clip_is_generated() {
        use ff_format::Color;
        // A leading generated clip has no file to probe, so the canvas falls
        // through to the 1920x1080@30 default without any I/O.
        let timeline = Timeline::builder()
            .video_track(vec![
                Clip::solid(Color::rgb(0, 0, 0)).trim(Duration::ZERO, Duration::from_secs(1)),
            ])
            .build()
            .unwrap();
        assert_eq!(timeline.canvas_width, 1920);
        assert_eq!(timeline.canvas_height, 1080);
        assert_eq!(timeline.frame_rate, 30.into());
    }

    #[test]
    fn timeline_builder_should_succeed_with_video_track() {
        let clip = Clip::new("video.mp4");
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![clip])
            .build()
            .unwrap();

        assert_eq!(timeline.canvas_width, 1920);
        assert_eq!(timeline.canvas_height, 1080);
        assert_eq!(timeline.frame_rate, 30.into());
        assert_eq!(timeline.video_tracks.len(), 1);
        assert!(timeline.audio_tracks.is_empty());
    }

    #[test]
    fn timeline_builder_should_store_video_animation_track() {
        use ff_filter::{AnimationTrack, Easing, Keyframe};
        use std::time::Duration;

        let track = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 1.0_f64, Easing::Linear))
            .push(Keyframe::new(
                Duration::from_secs(2),
                0.0_f64,
                Easing::Linear,
            ));

        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("video.mp4")])
            .video_animation(0, VideoProperty::Opacity, track)
            .build()
            .unwrap();

        assert!(
            timeline.video_tracks[0].automation.opacity.is_some(),
            "the opacity animation lives on the track"
        );
    }

    #[test]
    fn timeline_builder_should_store_audio_animation_track() {
        use ff_filter::{AnimationTrack, Easing, Keyframe};
        use std::time::Duration;

        let track = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 0.0_f64, Easing::Linear))
            .push(Keyframe::new(
                Duration::from_secs(2),
                -6.0_f64,
                Easing::Linear,
            ));

        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .audio_track(vec![Clip::new("audio.mp4")])
            .audio_animation(0, AudioProperty::Volume, track)
            .build()
            .unwrap();

        assert!(
            timeline.audio_tracks[0].automation.volume.is_some(),
            "the volume animation lives on the track"
        );
    }

    #[test]
    fn reordering_tracks_should_not_misalign_automation() {
        use ff_filter::{Easing, Keyframe};

        // Track 0 carries an opacity animation; track 1 does not.
        let mut timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .video_track(vec![Clip::new("b.mp4")])
            .video_animation(
                0,
                VideoProperty::Opacity,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear)),
            )
            .build()
            .unwrap();

        // Reorder the two tracks. With index-keyed automation this would misalign;
        // with on-track automation the animation moves with its track.
        timeline.video_tracks.swap(0, 1);

        assert!(
            timeline.video_tracks[1].automation.opacity.is_some(),
            "the animated track keeps its automation after reordering"
        );
        assert!(
            timeline.video_tracks[0].automation.opacity.is_none(),
            "the un-animated track gains no automation after reordering"
        );
    }

    #[test]
    fn removing_a_track_should_drop_only_its_automation() {
        use crate::{Command, apply};
        use ff_filter::{Easing, Keyframe};

        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .video_track(vec![Clip::new("b.mp4")])
            .video_animation(
                0,
                VideoProperty::Opacity,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear)),
            )
            .video_animation(
                1,
                VideoProperty::Rotation,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 45.0, Easing::Linear)),
            )
            .build()
            .unwrap();

        let removed = timeline.video_tracks[0].id;
        let kept_rotation_present = timeline.video_tracks[1].automation.rotation.is_some();
        let out = apply(&timeline, &Command::RemoveTrack { track: removed }).unwrap();

        assert_eq!(out.video_tracks.len(), 1, "one track removed");
        assert!(
            out.video_tracks[0].automation.rotation.is_some() && kept_rotation_present,
            "the surviving track keeps its own automation"
        );
        assert!(
            out.video_tracks[0].automation.opacity.is_none(),
            "the removed track's automation is gone (only its automation dropped)"
        );
    }

    #[test]
    fn video_animation_out_of_range_index_should_be_ignored() {
        use ff_filter::{Easing, Keyframe};

        // Only one video track exists; addressing index 5 must be ignored (a
        // warn, not a panic) and leave no automation behind.
        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .video_animation(
                5,
                VideoProperty::Opacity,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear)),
            )
            .build()
            .unwrap();
        assert!(
            timeline.video_tracks[0].automation.opacity.is_none(),
            "an out-of-range track_index sets no automation"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn track_automation_should_round_trip_through_serde() {
        use ff_filter::{Easing, Keyframe};

        let timeline = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .video_animation(
                0,
                VideoProperty::Opacity,
                AnimationTrack::new().push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear)),
            )
            .build()
            .unwrap();

        let json = serde_json::to_string(&timeline).unwrap();
        let back: Timeline = serde_json::from_str(&json).unwrap();
        assert!(
            back.video_tracks[0].automation.opacity.is_some(),
            "track automation must survive a serde round-trip"
        );
    }

    #[test]
    fn find_source_uses_should_return_empty_for_unused_path() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();
        assert!(t.find_source_uses(std::path::Path::new("b.mp4")).is_empty());
    }

    #[test]
    fn find_source_uses_should_return_active_source() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();
        let uses = t.find_source_uses(std::path::Path::new("a.mp4"));
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].track_kind, TrackKind::Video);
        assert_eq!(uses[0].role, crate::source_use::SourceRole::ActiveSource);
    }

    #[test]
    fn find_source_uses_should_return_proxy() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4").proxy("a_proxy.mp4")])
            .build()
            .unwrap();
        let uses = t.find_source_uses(std::path::Path::new("a_proxy.mp4"));
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].role, crate::source_use::SourceRole::Proxy);
    }

    #[test]
    fn find_source_uses_should_include_clips_on_disabled_tracks() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track_with(Track::new(vec![Clip::new("a.mp4")]).enabled(false))
            .build()
            .unwrap();
        let uses = t.find_source_uses(std::path::Path::new("a.mp4"));
        assert_eq!(
            uses.len(),
            1,
            "clip on a disabled track is still a reference"
        );
    }

    #[test]
    fn find_source_uses_performs_no_io() {
        // A path that does not exist on disk — the method must not panic or error.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("nonexistent-9999.mp4")])
            .build()
            .unwrap();
        let uses = t.find_source_uses(std::path::Path::new("nonexistent-9999.mp4"));
        assert_eq!(uses.len(), 1, "non-existent path is still a reference");
    }

    #[test]
    fn distinct_sources_should_return_each_path_exactly_once() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            // Two clips on the same source, plus a proxy on the second.
            .video_track(vec![
                Clip::new("a.mp4"),
                Clip::new("a.mp4").proxy("a_proxy.mp4"),
            ])
            .audio_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap();
        let sources = t.distinct_sources();
        assert_eq!(
            sources.len(),
            2,
            "a.mp4 and a_proxy.mp4, each once: {sources:?}"
        );
        assert!(
            sources.contains(&std::path::PathBuf::from("a.mp4")),
            "active source must appear"
        );
        assert!(
            sources.contains(&std::path::PathBuf::from("a_proxy.mp4")),
            "proxy must appear"
        );
    }
}
