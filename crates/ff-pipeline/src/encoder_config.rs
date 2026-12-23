//! Codec and quality configuration for the pipeline output.

use ff_encode::{BitrateMode, EncodeError};
use ff_filter::HwAccel;
use ff_format::{AudioCodec, ChannelLayout, PixelFormat, VideoCodec};

/// Codec and quality configuration for the pipeline output.
///
/// Passed to [`PipelineBuilder::output`](crate::PipelineBuilder::output) alongside the output path.
///
/// Construct via [`EncoderConfig::builder`].
#[non_exhaustive]
pub struct EncoderConfig {
    /// Video codec to use for the output stream.
    pub video_codec: VideoCodec,

    /// Audio codec to use for the output stream.
    pub audio_codec: AudioCodec,

    /// Bitrate control mode (CBR, VBR, or CRF).
    pub bitrate_mode: BitrateMode,

    /// Output resolution as `(width, height)` in pixels.
    ///
    /// Resolution precedence in [`Pipeline::run`](crate::Pipeline::run):
    /// 1. This field when `Some` — explicit value always wins.
    /// 2. The output dimensions of a `scale` filter, inferred automatically.
    /// 3. The source video's native resolution.
    ///
    /// When a `scale` filter is used via [`PipelineBuilder::filter`](crate::PipelineBuilder::filter) you
    /// typically do **not** need to set this field; the pipeline infers the
    /// encoder dimensions from the filter. Set it explicitly only to override
    /// the filter's output size or to resize without a filter.
    pub resolution: Option<(u32, u32)>,

    /// Output frame rate in frames per second.
    ///
    /// `None` preserves the source frame rate.
    pub framerate: Option<f64>,

    /// Hardware acceleration device to use during encoding.
    ///
    /// `None` uses software (CPU) encoding.
    pub hardware: Option<HwAccel>,

    /// Accept an encoder from a different codec family when `video_codec` has no
    /// encoder available.
    ///
    /// Defaults to `false`, which makes an encode that cannot honour
    /// `video_codec` fail rather than quietly produce another codec.
    pub allow_codec_substitution: bool,

    /// Pixel format the video is encoded in (#1808).
    ///
    /// `None` uses `yuv420p` where the encoder accepts it, and otherwise the
    /// encoder's own first choice (`yuv422p10le` for [`VideoCodec::ProRes`]). A format the encoder
    /// does not accept fails the encode with an error naming it.
    pub pixel_format: Option<PixelFormat>,

    /// Audio sample rate in Hz (#1823). `None` keeps each caller's default: 48 kHz
    /// for [`Timeline::render`], the source's rate for a pipeline.
    ///
    /// [`Timeline::render`]: https://docs.rs/avio/latest/avio/struct.Timeline.html#method.render
    pub audio_sample_rate: Option<u32>,

    /// Audio channel layout (#1823). `None` keeps each caller's default: stereo for
    /// a timeline render, the source's channel count for a pipeline. A layout other
    /// than the source's is mixed to it, so a downmix or upmix happens only because
    /// it was asked for.
    pub audio_channel_layout: Option<ChannelLayout>,
}

impl EncoderConfig {
    /// Refuses an audio channel layout the encoder cannot deliver as itself.
    ///
    /// The encoder is told a channel count and takes `FFmpeg`'s default layout for it,
    /// so a layout that is not that default (3.0 is delivered as 2.1, quad as 4.0)
    /// would put its channels on the wrong speakers and report success (#1823).
    ///
    /// # Errors
    ///
    /// [`EncodeError::InvalidConfig`] naming the layout, for 3.0, quad and
    /// [`ChannelLayout::Other`].
    pub fn check_audio_layout(&self) -> Result<(), EncodeError> {
        match self.audio_channel_layout {
            None
            | Some(
                ChannelLayout::Mono
                | ChannelLayout::Stereo
                | ChannelLayout::Stereo2_1
                | ChannelLayout::Surround5_0
                | ChannelLayout::Surround5_1
                | ChannelLayout::Surround6_1
                | ChannelLayout::Surround7_1,
            ) => Ok(()),
            Some(layout) => Err(EncodeError::InvalidConfig {
                reason: format!(
                    "audio channel layout {layout:?} cannot be delivered: the encoder \
                     takes the default layout for its channel count"
                ),
            }),
        }
    }

    /// Returns an [`EncoderConfigBuilder`] with sensible defaults:
    /// H.264 video, AAC audio, CRF 23, no resolution/framerate override, software encoding.
    #[must_use]
    pub fn builder() -> EncoderConfigBuilder {
        EncoderConfigBuilder::new()
    }
}

/// Consuming builder for [`EncoderConfig`].
///
/// Obtain via [`EncoderConfig::builder`].
pub struct EncoderConfigBuilder {
    video_codec: VideoCodec,
    audio_codec: AudioCodec,
    bitrate_mode: BitrateMode,
    resolution: Option<(u32, u32)>,
    framerate: Option<f64>,
    hardware: Option<HwAccel>,
    allow_codec_substitution: bool,
    pixel_format: Option<PixelFormat>,
    audio_sample_rate: Option<u32>,
    audio_channel_layout: Option<ChannelLayout>,
}

impl EncoderConfigBuilder {
    fn new() -> Self {
        Self {
            video_codec: VideoCodec::H264,
            audio_codec: AudioCodec::Aac,
            bitrate_mode: BitrateMode::Crf(23),
            resolution: None,
            framerate: None,
            hardware: None,
            allow_codec_substitution: false,
            pixel_format: None,
            audio_sample_rate: None,
            audio_channel_layout: None,
        }
    }

    /// Sets the video codec.
    #[must_use]
    pub fn video_codec(mut self, codec: VideoCodec) -> Self {
        self.video_codec = codec;
        self
    }

    /// Sets the audio codec.
    #[must_use]
    pub fn audio_codec(mut self, codec: AudioCodec) -> Self {
        self.audio_codec = codec;
        self
    }

    /// Sets the bitrate control mode.
    #[must_use]
    pub fn bitrate_mode(mut self, mode: BitrateMode) -> Self {
        self.bitrate_mode = mode;
        self
    }

    /// Convenience: sets `BitrateMode::Crf(crf)`.
    #[must_use]
    pub fn crf(mut self, crf: u32) -> Self {
        self.bitrate_mode = BitrateMode::Crf(crf);
        self
    }

    /// Sets the output resolution in pixels.
    #[must_use]
    pub fn resolution(mut self, width: u32, height: u32) -> Self {
        self.resolution = Some((width, height));
        self
    }

    /// Sets the output frame rate in frames per second.
    #[must_use]
    pub fn framerate(mut self, fps: f64) -> Self {
        self.framerate = Some(fps);
        self
    }

    /// Sets the hardware acceleration backend.
    #[must_use]
    pub fn hardware(mut self, hw: HwAccel) -> Self {
        self.hardware = Some(hw);
        self
    }

    /// Accepts an encoder from a different codec family when the requested video
    /// codec has no encoder available.
    ///
    /// Without this, an encode that cannot honour the requested codec fails
    /// instead of silently writing a different one.
    #[must_use]
    pub fn allow_codec_substitution(mut self) -> Self {
        self.allow_codec_substitution = true;
        self
    }

    /// Sets the pixel format the video is encoded in; see
    /// [`EncoderConfig::pixel_format`].
    #[must_use]
    pub fn pixel_format(mut self, format: PixelFormat) -> Self {
        self.pixel_format = Some(format);
        self
    }

    /// Sets the audio sample rate; see [`EncoderConfig::audio_sample_rate`].
    #[must_use]
    pub fn audio_sample_rate(mut self, rate: u32) -> Self {
        self.audio_sample_rate = Some(rate);
        self
    }

    /// Sets the audio channel layout; see [`EncoderConfig::audio_channel_layout`].
    #[must_use]
    pub fn audio_channel_layout(mut self, layout: ChannelLayout) -> Self {
        self.audio_channel_layout = Some(layout);
        self
    }

    /// Builds the [`EncoderConfig`]. Never fails; returns the config directly.
    #[must_use]
    pub fn build(self) -> EncoderConfig {
        EncoderConfig {
            video_codec: self.video_codec,
            audio_codec: self.audio_codec,
            bitrate_mode: self.bitrate_mode,
            resolution: self.resolution,
            framerate: self.framerate,
            hardware: self.hardware,
            allow_codec_substitution: self.allow_codec_substitution,
            pixel_format: self.pixel_format,
            audio_sample_rate: self.audio_sample_rate,
            audio_channel_layout: self.audio_channel_layout,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_should_use_h264_aac_crf23_as_defaults() {
        let config = EncoderConfig::builder().build();
        assert!(matches!(config.video_codec, VideoCodec::H264));
        assert!(matches!(config.audio_codec, AudioCodec::Aac));
        assert!(matches!(config.bitrate_mode, BitrateMode::Crf(23)));
        assert!(config.resolution.is_none());
        assert!(config.framerate.is_none());
        assert!(config.hardware.is_none());
    }

    #[test]
    fn builder_should_store_all_fields() {
        let config = EncoderConfig::builder()
            .video_codec(VideoCodec::H265)
            .audio_codec(AudioCodec::Opus)
            .bitrate_mode(BitrateMode::Cbr(4_000_000))
            .resolution(1280, 720)
            .framerate(30.0)
            .build();

        assert!(matches!(config.video_codec, VideoCodec::H265));
        assert!(matches!(config.audio_codec, AudioCodec::Opus));
        assert!(matches!(config.bitrate_mode, BitrateMode::Cbr(4_000_000)));
        assert_eq!(config.resolution, Some((1280, 720)));
        assert_eq!(config.framerate, Some(30.0));
    }

    #[test]
    fn crf_convenience_should_set_crf_mode() {
        let config = EncoderConfig::builder().crf(28).build();
        assert!(matches!(config.bitrate_mode, BitrateMode::Crf(28)));
    }
}
