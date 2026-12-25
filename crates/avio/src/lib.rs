//! `avio` is a safe, high-level **video-editing engine** for Rust: assemble a
//! [`Timeline`] of [`Clip`]s, edit it through an [`Editor`], and render it to a file.
//!
//! The engine owns the editing model (timeline / clips / tracks, the model-to-scene
//! derivation, and edit history) and speaks in `ff-format` value types ([`VideoCodec`],
//! [`AudioCodec`], [`PixelFormat`], [`Color`], [`TextSpec`], ...) plus the `ff-filter`
//! authoring types ([`FilterStep`], [`BlendMode`], [`AnimationTrack`], ...). The
//! lower-level `ff-*` primitives (standalone decoders, encoders, pipelines, stream
//! outputs, the GPU compositor) live in their own crates; depend on those directly when
//! you need a primitive.
//!
//! # Feature flags
//!
//! | Feature   | Default | Effect                                            |
//! |-----------|---------|---------------------------------------------------|
//! | `hwaccel` | yes     | hardware-accelerated export (`ff-encode/hwaccel`) |
//! | `preview` | no      | real-time `TimelinePlayer` + `Scene` types        |
//! | `serde`   | no      | `serde` (de)serialization of the model            |
//! | `gpu`     | no      | GPU compositing for preview and export (`wgpu`)   |
//! | `gpl`     | no      | GPL-only codecs (x264 / x265)                     |
//!
//! The editing model, `render`, probe ([`open`]), and media analysis are always present.
//!
//! # Quick start
//!
//! Build a [`Timeline`] of [`Clip`]s and [`render`](Timeline::render) it with an
//! [`EncoderConfig`]; the `timeline_render` example is a complete end-to-end flow.
//!
//! ```ignore
//! use avio::{Clip, EncoderConfig, Timeline, VideoCodec, AudioCodec, BitrateMode};
//!
//! let timeline: Timeline = /* build from clips */ Timeline::default();
//! timeline.render("output.mp4", EncoderConfig::builder()
//!     .video_codec(VideoCodec::H264)
//!     .audio_codec(AudioCodec::Aac)
//!     .bitrate_mode(BitrateMode::Crf(23))
//!     .build())?;
//! ```
//!
//! Edit through an [`Editor`] with [`Command`]s (undo/redo), inspect a source with
//! [`open`] before importing it, and - with the `preview` feature - play a timeline in
//! real time via `TimelinePlayer`.
//!
//! # Projects using avio
//!
//! [`avio-editor-demo`](https://github.com/itsakeyfut/avio-editor-demo) is a non-linear
//! video editor and the primary driver of this API: multi-track composition with
//! per-clip colour correction and transitions, a real-time preview that matches the
//! exported result, and scene / silence / loudness analysis.

// Always-available types from ff-format
//
// ff-format is an unconditional dependency, so these types are always present
// regardless of which features are enabled. Re-exporting them here avoids the
// duplicate-symbol problem that would arise from re-exporting VideoCodec /
// AudioCodec separately from ff-probe *and* ff-encode (both of which pull them
// in from ff-format anyway).
pub use ff_format::subtitle::{SubtitleError, SubtitleEvent, SubtitleTrack};
pub use ff_format::{
    AlphaMode, Anchor, AudioCodec, AudioFrame, AudioStreamInfo, AudioStreamInfoBuilder, Beats,
    ChannelLayout, ChapterInfo, ChapterInfoBuilder, Color, ColorPrimaries, ColorRange, ColorSpace,
    ColorTransfer, ContainerInfo, ContainerInfoBuilder, ErrorSeverity, FieldOrder, FormatError,
    FrameError, Hdr10Metadata, MasteringDisplay, MediaError, MediaInfo, MediaInfoBuilder,
    NetworkOptions, PixelFormat, Rational, SampleFormat, ShapeKind, ShapeSpec, SubtitleCodec,
    SubtitleStreamInfo, SubtitleStreamInfoBuilder, Tempo, TempoError, TextSpec, TextStyle,
    Timecode, TimecodeError, Timestamp, VideoCodec, VideoFrame, VideoStreamInfo,
    VideoStreamInfoBuilder,
};

// probe (media metadata)
// `open` inspects a file before building a Timeline; kept as an engine convenience.
pub use ff_probe::{ProbeError, open};

// Errors the engine's `TimelineError` wraps by `#[from]`.
pub use ff_decode::DecodeError;

// Custom byte source / sink bounds (#1600): `VideoDecoder::from_reader` and
// `VideoEncoderBuilder::output_sink` accept anything meeting these, so a caller
// only names them to store one.
pub use ff_decode::IoSource;
pub use ff_encode::IoSink;

// analysis (scene / silence / loudness / scopes)
// Media analysis feeds editing decisions; kept as an engine convenience.
pub use ff_analysis::{
    AnalysisError, BlackFrameDetector, BpmResult, FrameHistogram, Histogram, HistogramExtractor,
    KeyframeEnumerator, RgbParade, SceneDetector, ScopeAnalyzer, SilenceDetector, SilenceRange,
    WaveformAnalyzer, WaveformSample,
};

// `BitrateMode` configures `EncoderConfig`; `EncodeError` is wrapped by `TimelineError`.
pub use ff_encode::{BitrateMode, EncodeError};

// the ff-filter authoring set the model speaks
// Clip fields (BlendMode / CompositeOp / XfadeTransition), FilterStep variant
// payloads (ScaleAlgorithm / ToneMap / EqBand / DrawTextOptions / YadifMode / Rgb /
// AnimatedValue), animation authoring (AnimationTrack / Keyframe / Easing),
// Clip::realtime_layer[_descriptor] returns, FilterError, and the EncoderConfig HwAccel setter.
//
// `ff_filter::xfade_frand` / `xfade_frand_field` / `dissolve_mask` are deliberately
// **not** re-exported: they are how the transition paths agree on `FFmpeg`'s pixel
// selection, not something the editing surface asks for. A caller drives transitions
// through `Clip::with_transition`.
pub use ff_filter::{
    AnimatedValue, AnimationTrack, BlendMode, CompositeOp, DrawTextOptions, Easing, EqBand,
    FilterError, FilterStep, HwAccel, Keyframe, PitchAlgo, RealtimeLayer, RealtimeLayerDescriptor,
    Rgb, ScaleAlgorithm, TEXT_FILTER, ToneMap, XfadeTransition, YadifMode,
    text_rendering_available,
};

// editing model (unconditional)
//
// The editing model (`Timeline` / `Clip` / `Editor` / `render` / `TimelineError`) is
// defined in `avio` itself — the engine owns the model, always compiled
// (`ff-decode` / `ff-encode` / `ff-filter` / `ff-pipeline` are non-optional).
mod clip;
mod derive;
mod edit;
mod editor;
mod effect;
mod error;
#[cfg(feature = "gpu")]
mod gpu;
#[cfg(feature = "gpu")]
mod gpu_compositor;
#[cfg(feature = "gpu")]
mod gpu_export;
#[cfg(all(feature = "gpu", feature = "preview"))]
mod gpu_preview;
#[cfg(feature = "gpu")]
mod gpu_transition;
mod ids;
mod interpretation;
mod marker;
mod preset;
#[cfg(feature = "serde")]
mod project;
mod shape;
mod silence_cut;
mod source_use;
mod time_remap;
mod timeline;
mod track;
mod transition;
mod validate;

pub use clip::{Clip, ClipSource, FitMode, MIN_SPEED, VideoEffectRenderer};
pub use edit::{ClipProperty, Command, EditError, apply};
pub use editor::Editor;
pub use effect::{
    ClipEffect, EffectDescriptor, EffectDomain, EffectKind, Param, ParamDescriptor, ParamValue,
};
pub use error::TimelineError;
#[cfg(feature = "gpu")]
pub use gpu::{
    GpuEffect, GpuFallback, GpuLayerPlan, GpuLayerSource, GpuMapping, GpuScenePlan, map_scene,
};
#[cfg(feature = "gpu")]
pub use gpu_compositor::GpuCompositor;
#[cfg(all(feature = "gpu", feature = "preview"))]
pub use gpu_preview::GpuPreviewCompositor;
#[cfg(feature = "gpu")]
pub use gpu_transition::{GpuTransition, map_transition};
pub use ids::{ClipId, EffectId, GroupId, MarkerId, TrackId, TrackKind};
pub use interpretation::{
    ChannelRoute, FrameRateOverride, FrameTiming, Interpretation, Interpreted, SourceInterpretation,
};
pub use marker::Marker;
pub use preset::{EffectPreset, PresetAutomation, PresetError};
#[cfg(feature = "serde")]
pub use project::{PROJECT_FORMAT_VERSION, Project, ProjectError};
pub use silence_cut::{SilenceCut, silence_cut_command, silence_cut_regions};
pub use source_use::{SourceRole, SourceUse};
pub use timeline::{Timeline, TimelineBuilder};
pub use track::{AudioProperty, Track, TrackAutomation, VideoProperty};
pub use validate::TimelineIssue;

// `Timeline::render` takes an `EncoderConfig` and reports `Progress`.
pub use ff_pipeline::{EncoderConfig, EncoderConfigBuilder, Progress};

// real-time preview (opt-in `preview`)
//
// `TimelinePlayer` is avio's engine preview entry: it derives a `Scene` from a
// `Timeline` and hands it to `ff-preview`'s runner. The `Scene` value types and the
// `SceneRunner` / `PlayerHandle` handles + `PreviewError` are named by
// `TimelinePlayer::open`. All are gated on `preview` (`ff-preview` is optional).
//
// `FrameSink` and its reference implementation come with them: a runner's only output
// channel is the sink `SceneRunner::set_sink` takes, so without the trait the preview is
// write-only for anyone depending on avio alone, and without `RgbaSink` every consumer
// re-writes the same latest-frame store.
#[cfg(feature = "preview")]
mod player;
#[cfg(feature = "preview")]
pub use ff_preview::{
    FrameSink, OutputChannels, Pacing, PlayerEvent, PlayerHandle, PreviewCompositor, PreviewError,
    RgbaFrame, RgbaSink, Scene, SceneAudioPlacement, SceneAudioTrack, ScenePlacement, SceneRunner,
    SceneSource, SceneVideoTrack,
};
#[cfg(feature = "preview")]
pub use player::TimelinePlayer;
/// This crate's README, run as doctests so its example cannot fall out of step with the API.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

#[cfg(test)]
mod tests {
    use super::*;

    // The re-export surface: the editing engine + the value types the
    // model speaks + the convenience keeps (probe / analysis). Standalone primitives
    // (decoders, encoders, pipelines, stream outputs, the render module) are no longer
    // reachable through `avio`.
    //
    // These resolve names through `use super::*`, which sees crate-internal items, so
    // they check that the crate compiles and the names exist, *not* that they are
    // public: a `pub use` demoted to `pub(crate) use` still passes here. Public
    // reachability is asserted from outside the crate in
    // `crates/avio/tests/public_surface_tests.rs`.

    #[test]
    fn format_value_types_should_be_accessible() {
        let _: VideoCodec = VideoCodec::default();
        let _: AudioCodec = AudioCodec::default();
        let _: PixelFormat = PixelFormat::default();
        let _: SampleFormat = SampleFormat::default();
        let _: ChannelLayout = ChannelLayout::default();
        let _: ColorSpace = ColorSpace::default();
        let _: Rational = Rational::default();
        let _: Timestamp = Timestamp::default();
        let _: MediaInfo = MediaInfo::default();
        let _: NetworkOptions = NetworkOptions::default();
    }

    #[test]
    fn editing_model_should_be_accessible() {
        // avio owns the model; its types must resolve by name.
        let _ = std::mem::size_of::<Timeline>();
        let _ = std::mem::size_of::<TimelineBuilder>();
        let _ = std::mem::size_of::<Clip>();
        let _ = std::mem::size_of::<Track>();
        let _ = std::mem::size_of::<Editor>();
        let _ = std::mem::size_of::<Command>();
        let _ = std::mem::size_of::<Marker>();
        let _ = std::mem::size_of::<TimelineError>();
        let _ = std::mem::size_of::<ClipId>();
        let _ = std::mem::size_of::<TrackId>();
    }

    #[test]
    fn filter_authoring_types_should_be_accessible() {
        // The ff-filter value types the model speaks (Clip fields / FilterStep payloads / animation).
        let _ = std::mem::size_of::<FilterStep>();
        let _ = std::mem::size_of::<BlendMode>();
        let _ = std::mem::size_of::<CompositeOp>();
        let _ = std::mem::size_of::<XfadeTransition>();
        let _ = std::mem::size_of::<AnimationTrack<f64>>();
        let _ = std::mem::size_of::<Keyframe<f64>>();
        let _: ToneMap = ToneMap::Hable;
        let _: ScaleAlgorithm = ScaleAlgorithm::Bilinear;
    }

    #[test]
    fn export_config_should_be_accessible() {
        let _: BitrateMode = BitrateMode::Crf(23);
        let _config = EncoderConfig::builder()
            .video_codec(VideoCodec::H264)
            .audio_codec(AudioCodec::Aac)
            .bitrate_mode(BitrateMode::Cbr(4_000_000))
            .build();
        let _ = std::mem::size_of::<Progress>();
    }

    #[test]
    fn error_types_should_be_accessible() {
        // TimelineError wraps these primitive errors by `#[from]`.
        let _ = DecodeError::decoding_failed("test");
        let _ = EncodeError::Cancelled;
        let _ = std::mem::size_of::<FilterError>();
    }

    #[test]
    fn probe_convenience_should_be_accessible() {
        let result = open("/no/such/file.mp4");
        assert!(matches!(result, Err(ProbeError::FileNotFound { .. })));
    }

    #[test]
    fn analysis_convenience_should_be_accessible() {
        let _ = std::mem::size_of::<SceneDetector>();
        let _ = std::mem::size_of::<SilenceDetector>();
        let _ = std::mem::size_of::<WaveformAnalyzer>();
        let _ = std::mem::size_of::<ScopeAnalyzer>();
    }

    #[cfg(feature = "preview")]
    #[test]
    fn preview_engine_surface_should_be_accessible() {
        // TimelinePlayer (avio-defined) plus the Scene types / handles it names.
        let _ = std::mem::size_of::<TimelinePlayer>();
        let _ = std::mem::size_of::<SceneRunner>();
        let _ = std::mem::size_of::<Scene>();
        let _ = std::mem::size_of::<PlayerHandle>();
    }
}
