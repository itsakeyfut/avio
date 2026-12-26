//! Error type for the editing model ([`Timeline`](crate::Timeline) /
//! [`Clip`](crate::Clip) derivation and rendering).

use thiserror::Error;

/// Errors from building or rendering the editing model.
///
/// Wraps the underlying primitive errors from decode / filter / encode via
/// `#[from]`, and adds the model-level failures (`ClipNotFound`, `NoInput`,
/// `Cancelled`, `TimelineRenderFailed`).
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TimelineError {
    /// A decoding step failed (e.g. probing a clip for its duration).
    #[error("decode failed: {0}")]
    Decode(#[from] ff_decode::DecodeError),

    /// A filter graph step failed (composition or per-clip effects).
    #[error("filter failed: {0}")]
    Filter(#[from] ff_filter::FilterError),

    /// An encoding step failed while writing the rendered output.
    #[error("encode failed: {0}")]
    Encode(#[from] ff_encode::EncodeError),

    /// No input was provided to the timeline builder — both the video and audio
    /// track lists were empty.
    #[error("no input specified")]
    NoInput,

    /// A disabled clip on the base track is joined to a neighbour by a transition
    /// (#1878). The transition chain composites its clips together, so such a clip
    /// cannot yet be turned off without showing it or moving the clips after it.
    /// Remove the transition, or the clip, to render.
    #[error(
        "clip {clip_index} on the base track {track:?} is disabled but joined to a \
         neighbour by a transition, which cannot be rendered yet"
    )]
    DisabledClipInTransition {
        /// The base track's name.
        track: String,
        /// The disabled clip's position in the track.
        clip_index: usize,
    },

    /// The render was cancelled by the progress callback returning `false`.
    #[error("timeline render cancelled by caller")]
    Cancelled,

    /// The render wrote nothing usable (#1918): no video frames where the timeline
    /// has video tracks, no sound where it has sound, or nothing at all, as for a
    /// timeline whose tracks hold no clips. The file is left as written.
    #[error(
        "the render produced nothing usable: {video_frames} video frames and {audio_samples} \
         audio samples written, the timeline having {expected}"
    )]
    EmptyOutput {
        /// Video frames the encoder accepted.
        video_frames: u64,
        /// Audio samples (per channel) the encoder accepted.
        audio_samples: u64,
        /// What the timeline was expected to produce, in words.
        expected: String,
    },

    /// A [`Timeline::render`](crate::Timeline::render) call failed for a
    /// structural reason not covered by a nested variant.
    #[error("timeline render failed: {reason}")]
    TimelineRenderFailed {
        /// Human-readable description of the failure.
        reason: String,
    },

    /// A clip's source file could not be found on disk.
    ///
    /// Returned by [`TimelineBuilder::build`](crate::TimelineBuilder::build) and
    /// [`Timeline::render`](crate::Timeline::render) when `Clip.source` does not
    /// exist.
    #[error("clip source not found: path={path}")]
    ClipNotFound {
        /// Absolute or relative path that could not be found.
        path: String,
    },

    /// The timeline's frame rate is not a positive, finite number.
    ///
    /// Raised by [`TimelineBuilder::build`](crate::TimelineBuilder::build), which the
    /// builder reaches with no command at all, so [`apply`](crate::apply)'s guard is
    /// not enough. The advisory twin is
    /// [`TimelineIssue::DegenerateFrameRate`](crate::TimelineIssue::DegenerateFrameRate),
    /// and the edit path returns
    /// [`EditError::InvalidFrameRate`](crate::EditError::InvalidFrameRate).
    #[error("frame rate {rate} is not positive")]
    InvalidFrameRate {
        /// The rejected frame rate, as the ratio it was given as. A ratio rather than a
        /// decimal so `30/0` and `0/0` stay distinguishable; `as_f64` collapses them to
        /// infinity and `NaN` (#1947).
        rate: ff_format::Rational,
    },

    /// The timeline's background colour is not opaque.
    ///
    /// Raised by [`TimelineBuilder::build`](crate::TimelineBuilder::build), and by the
    /// render for a timeline loaded from a project file. A
    /// background is drawn behind every track, so its alpha has nothing to show
    /// through to; it would be dropped, and the programme would come out opaque
    /// without saying so.
    #[error(
        "background colour rgba({}, {}, {}, {}) is not opaque; a background's alpha must be 255",
        color.r, color.g, color.b, color.a
    )]
    TranslucentBackground {
        /// The rejected colour.
        color: ff_format::Color,
    },

    /// A source file exists but the configured render path cannot use it.
    ///
    /// Either libavformat could not open it, or it carries no stream of the kind the
    /// track needs that this build has a decoder for. Raised by
    /// [`TimelineBuilder::build`](crate::TimelineBuilder::build) so the failure lands
    /// when the clip is added rather than at export (#1850).
    ///
    /// A source that does **not** exist is not reported here: a project reopened with
    /// a moved file is a relink case, and refusing to build the document would be the
    /// wrong answer to it.
    #[error("source {path} cannot be used: {reason}")]
    SourceUnusable {
        /// The source file.
        path: String,
        /// Why the render path cannot use it.
        reason: String,
    },

    /// A clip was placed on a track of a kind its source cannot serve.
    ///
    /// A generated (`Text`/`Solid`) source synthesizes video and carries no audio, so
    /// it cannot serve an audio track. The clip is named by its position within the
    /// track, because the builder has not stamped ids yet when this is found. The
    /// same rule on the edit path is
    /// [`EditError::ClipCannotServeTrack`](crate::EditError::ClipCannotServeTrack),
    /// and [`TimelineIssue::ClipCannotServeTrack`](crate::TimelineIssue::ClipCannotServeTrack)
    /// reports it for a timeline that reached neither.
    #[error("clip {clip_index} on {kind:?} track \"{track}\" has a source that cannot serve it")]
    ClipCannotServeTrack {
        /// Name of the track the clip was placed on.
        track: String,
        /// Kind of that track.
        kind: crate::ids::TrackKind,
        /// Position of the offending clip within the track's clip list.
        clip_index: usize,
    },

    /// A clip on an active track has an out-point before its in-point.
    ///
    /// No edit produces such a trim (`apply` clamps a trim that would run backwards),
    /// so it comes from a clip built by hand, and the render refuses it rather than
    /// guess which edge is wrong.
    /// [`TimelineIssue::TrimOutBeforeIn`](crate::TimelineIssue::TrimOutBeforeIn)
    /// reports it before a render.
    #[error(
        "clip {clip_index} on {kind:?} track \"{track}\" has its out-point before its in-point"
    )]
    TrimOutBeforeIn {
        /// Name of the track the clip is on.
        track: String,
        /// Kind of that track.
        kind: crate::ids::TrackKind,
        /// Position of the offending clip within the track's clip list.
        clip_index: usize,
    },

    /// A clip's out-point is past the end of its file.
    ///
    /// A source replaced by [`Command::ReplaceSource`](crate::Command::ReplaceSource),
    /// or a file changed on disk, can be shorter than the trim the clip keeps. The
    /// render refuses it rather than let the clip play short, and leaves the trim for
    /// the caller to fix (#1894).
    #[error(
        "clip {clip_index} on {kind:?} track \"{track}\" ends at {out_point:?}, past its \
         file's end at {length:?}"
    )]
    OutPointPastSourceEnd {
        /// Name of the track the clip is on.
        track: String,
        /// Kind of that track.
        kind: crate::ids::TrackKind,
        /// Position of the clip within the track's clip list.
        clip_index: usize,
        /// The clip's out-point, a time in its source.
        out_point: std::time::Duration,
        /// How long the file lasts.
        length: std::time::Duration,
    },

    /// A clip with sound ramps its speed outside 0.5 to 2.0 (#1874).
    ///
    /// A ramp's sound is retimed by `atempo`, whose tempo changes as the clip plays.
    /// `atempo` does not check its buffer above 2.0, so a faster ramp would corrupt
    /// the sound without an error, and it takes nothing below 0.5. A ramp on a video
    /// track has no such limit.
    #[error(
        "clip {clip_index} on audio track \"{track}\" ramps its speed to {rate}, outside \
         the 0.5 to 2.0 a ramp's sound supports"
    )]
    SpeedRampOutOfRange {
        /// Name of the audio track the clip is on.
        track: String,
        /// Position of the clip within the track's clip list.
        clip_index: usize,
        /// The rate the curve reaches outside the range.
        rate: f64,
    },

    /// A generated (`Text`/`Solid`) clip was placed on an active track without an
    /// out-point.
    ///
    /// A generated source synthesizes frames indefinitely, so it has no intrinsic
    /// end; the clip must set an [`out_point`](crate::Clip::out_point) (e.g. via
    /// [`Clip::trim`](crate::Clip::trim)) to bound its duration before rendering.
    #[error("generated source clip needs an out_point to bound its duration")]
    GeneratedSourceNeedsDuration,

    /// A text clip was rendered on an `FFmpeg` build that carries no `drawtext`
    /// filter.
    ///
    /// `drawtext` needs freetype, which several common packages are built without.
    /// Ask [`text_rendering_available`](ff_filter::text_rendering_available) before
    /// offering a text tool, or
    /// [`Timeline::validate`](crate::Timeline::validate) before rendering.
    #[error(
        "text clips need FFmpeg's `drawtext` filter, which this build does not have; \
         install an FFmpeg built with freetype (Windows: \
         `vcpkg install ffmpeg[core,drawtext]:x64-windows`)"
    )]
    TextRendererUnavailable,
}

#[cfg(test)]
mod tests {
    use super::TimelineError;

    #[test]
    fn timeline_error_render_failed_should_display_correctly() {
        let err = TimelineError::TimelineRenderFailed {
            reason: "not implemented".to_string(),
        };
        assert_eq!(err.to_string(), "timeline render failed: not implemented");
    }

    #[test]
    fn timeline_error_clip_not_found_should_include_path_in_message() {
        let err = TimelineError::ClipNotFound {
            path: "/tmp/missing.mp4".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "clip source not found: path=/tmp/missing.mp4"
        );
    }
}
