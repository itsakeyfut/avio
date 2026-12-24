//! Codec and quality configuration for the pipeline output.

use ff_encode::{BitrateMode, EncodeError, VideoCodecOptions, VideoEncoderBuilder};
use ff_filter::HwAccel;
use ff_format::{
    AudioCodec, ChannelLayout, ColorPrimaries, ColorRange, ColorSpace, ColorTransfer, PixelFormat,
    VideoCodec,
};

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

    /// Colour primaries written to the video stream (#1888). `None` keeps each
    /// caller's default: BT.709 for [`Timeline::render`], which converts every
    /// source to BT.709 limited range and tags all four as that; no tag for a
    /// pipeline, which passes the source's values through unconverted.
    ///
    /// [`Timeline::render`]: https://docs.rs/avio/latest/avio/struct.Timeline.html#method.render
    pub color_primaries: Option<ColorPrimaries>,

    /// Transfer characteristic written to the video stream. `None` keeps the
    /// caller's default; see [`color_primaries`](Self::color_primaries).
    pub color_transfer: Option<ColorTransfer>,

    /// YUV matrix written to the video stream. `None` keeps the caller's default;
    /// see [`color_primaries`](Self::color_primaries). A timeline export is
    /// written in BT.709 and refuses any other value.
    ///
    /// For a stream written from RGB the encoder converts with the matrix the tag
    /// names: BT.601 for `Bt470bg`/`Smpte170m`, BT.709 for `Bt709`, and for no tag
    /// or any other BT.601 below 720 lines and BT.709 from there. For YUV it only
    /// labels the values, so a tag other than the values' matrix makes a player
    /// decode them with the wrong one.
    pub color_space: Option<ColorSpace>,

    /// Colour range written to the video stream. `None` keeps the caller's
    /// default; see [`color_primaries`](Self::color_primaries).
    pub color_range: Option<ColorRange>,

    /// Moves the MP4/MOV index to the front of the file, so playback can start
    /// before the whole file has arrived (#1888). Costs a second pass over the file
    /// when it is finished.
    pub faststart: bool,

    /// Per-codec encoder settings: profile, level, GOP length, B-frames (#1888).
    /// `None` keeps the encoder's defaults. The variant has to match
    /// [`video_codec`](Self::video_codec).
    pub video_codec_options: Option<VideoCodecOptions>,

    /// Audio bitrate in bits per second (#1888). `None` keeps the encoder's
    /// default.
    pub audio_bitrate: Option<u64>,

    /// File-level metadata tags (title, artist, ...), written in order (#1888).
    pub metadata: Vec<(String, String)>,
}

impl EncoderConfig {
    /// Hands the output settings that every route passes through unchanged to an
    /// encoder builder: the colour tags, faststart, the codec options, the audio
    /// bitrate and the metadata.
    ///
    /// One place, so a route that builds its own encoder cannot leave a setting
    /// out and still report success.
    #[must_use]
    pub fn apply_output_settings(&self, mut builder: VideoEncoderBuilder) -> VideoEncoderBuilder {
        if let Some(primaries) = self.color_primaries {
            builder = builder.color_primaries(primaries);
        }
        if let Some(transfer) = self.color_transfer {
            builder = builder.color_transfer(transfer);
        }
        if let Some(space) = self.color_space {
            builder = builder.color_space(space);
        }
        if let Some(range) = self.color_range {
            builder = builder.color_range(range);
        }
        if self.faststart {
            builder = builder.faststart();
        }
        if let Some(options) = &self.video_codec_options {
            builder = builder.codec_options(options.clone());
        }
        if let Some(bitrate) = self.audio_bitrate {
            builder = builder.audio_bitrate(bitrate);
        }
        for (key, value) in &self.metadata {
            builder = builder.metadata(key, value);
        }
        builder
    }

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

    /// Refuses codec options built for another codec than
    /// [`video_codec`](Self::video_codec).
    ///
    /// The encoder applies options by their variant, not by the codec it opens, so
    /// H.265 options on an H.264 export set H.265's profile on libx264 and the export
    /// reports success with a profile nobody asked for (#1888).
    ///
    /// # Errors
    ///
    /// [`EncodeError::InvalidConfig`] naming both.
    pub fn check_codec_options(&self) -> Result<(), EncodeError> {
        let Some(options) = &self.video_codec_options else {
            return Ok(());
        };
        let matches = matches!(
            (options, self.video_codec),
            (VideoCodecOptions::H264(_), VideoCodec::H264)
                | (VideoCodecOptions::H265(_), VideoCodec::H265)
                | (VideoCodecOptions::Av1(_), VideoCodec::Av1)
                | (VideoCodecOptions::Av1Svt(_), VideoCodec::Av1Svt)
                | (VideoCodecOptions::Vp9(_), VideoCodec::Vp9)
                | (VideoCodecOptions::ProRes(_), VideoCodec::ProRes)
                | (VideoCodecOptions::Dnxhd(_), VideoCodec::DnxHd)
        );
        if matches {
            return Ok(());
        }
        Err(EncodeError::InvalidConfig {
            reason: format!(
                "codec options {options:?} do not belong to the video codec {:?}",
                self.video_codec
            ),
        })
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
    color_primaries: Option<ColorPrimaries>,
    color_transfer: Option<ColorTransfer>,
    color_space: Option<ColorSpace>,
    color_range: Option<ColorRange>,
    faststart: bool,
    video_codec_options: Option<VideoCodecOptions>,
    audio_bitrate: Option<u64>,
    metadata: Vec<(String, String)>,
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
            color_primaries: None,
            color_transfer: None,
            color_space: None,
            color_range: None,
            faststart: false,
            video_codec_options: None,
            audio_bitrate: None,
            metadata: Vec::new(),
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

    /// Tags the video stream's colour: primaries, transfer, matrix and range. See
    /// [`EncoderConfig::color_space`] for what a tag does not do.
    #[must_use]
    pub fn color(
        mut self,
        primaries: ColorPrimaries,
        transfer: ColorTransfer,
        space: ColorSpace,
        range: ColorRange,
    ) -> Self {
        self.color_primaries = Some(primaries);
        self.color_transfer = Some(transfer);
        self.color_space = Some(space);
        self.color_range = Some(range);
        self
    }

    /// Moves the MP4/MOV index to the front of the file; see
    /// [`EncoderConfig::faststart`].
    #[must_use]
    pub fn faststart(mut self) -> Self {
        self.faststart = true;
        self
    }

    /// Sets the per-codec encoder settings; see
    /// [`EncoderConfig::video_codec_options`].
    #[must_use]
    pub fn video_codec_options(mut self, options: VideoCodecOptions) -> Self {
        self.video_codec_options = Some(options);
        self
    }

    /// Sets the audio bitrate in bits per second.
    #[must_use]
    pub fn audio_bitrate(mut self, bitrate: u64) -> Self {
        self.audio_bitrate = Some(bitrate);
        self
    }

    /// Adds a file-level metadata tag. Tags are written in the order added.
    #[must_use]
    pub fn metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.push((key.into(), value.into()));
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
            color_primaries: self.color_primaries,
            color_transfer: self.color_transfer,
            color_space: self.color_space,
            color_range: self.color_range,
            faststart: self.faststart,
            video_codec_options: self.video_codec_options,
            audio_bitrate: self.audio_bitrate,
            metadata: self.metadata,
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
