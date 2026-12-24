use super::{
    AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVPixelFormat, ColorPrimaries,
    ColorRange, ColorSpace, DecodeError, PixelFormat, VideoCodec, VideoDecoderInner, VideoFrame,
};

impl VideoDecoderInner {
    /// Converts FFmpeg pixel format to our PixelFormat enum.
    pub(super) fn convert_pixel_format(fmt: AVPixelFormat) -> PixelFormat {
        Self::known_pixel_format(fmt).unwrap_or_else(|| {
            log::warn!(
                "pixel_format unsupported, falling back to Yuv420p requested={fmt} fallback=Yuv420p"
            );
            PixelFormat::Yuv420p
        })
    }

    /// The [`PixelFormat`] that names `fmt`, or `None` when none does.
    pub(super) fn known_pixel_format(fmt: AVPixelFormat) -> Option<PixelFormat> {
        // The JPEG formats have the planes of their plain counterparts and differ
        // only in range, which `source_range` reports; named here, they pass through
        // untouched rather than being converted and squeezed to limited range.
        Some(
            if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUV420P
                || fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUVJ420P
            {
                PixelFormat::Yuv420p
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUV422P
                || fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUVJ422P
            {
                PixelFormat::Yuv422p
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUV444P
                || fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUVJ444P
            {
                PixelFormat::Yuv444p
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_RGB24 {
                PixelFormat::Rgb24
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_BGR24 {
                PixelFormat::Bgr24
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_RGBA {
                PixelFormat::Rgba
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_BGRA {
                PixelFormat::Bgra
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_GRAY8 {
                PixelFormat::Gray8
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_NV12 {
                PixelFormat::Nv12
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_NV21 {
                PixelFormat::Nv21
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE {
                PixelFormat::Yuv420p10le
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE {
                PixelFormat::Yuv422p10le
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUV444P10LE {
                PixelFormat::Yuv444p10le
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_P010LE {
                PixelFormat::P010le
            } else if fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_GBRPF32LE {
                PixelFormat::Gbrpf32le
            } else {
                return None;
            },
        )
    }

    /// Converts FFmpeg color space to our ColorSpace enum.
    pub(super) fn convert_color_space(space: AVColorSpace) -> ColorSpace {
        if space == ff_sys::AVColorSpace_AVCOL_SPC_BT709 {
            ColorSpace::Bt709
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_BT470BG {
            ColorSpace::Bt470bg
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_SMPTE170M {
            ColorSpace::Smpte170m
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_SMPTE240M {
            ColorSpace::Smpte240m
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_FCC {
            ColorSpace::Fcc
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_YCGCO {
            ColorSpace::Ycgco
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_BT2020_NCL {
            ColorSpace::Bt2020Ncl
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_BT2020_CL {
            ColorSpace::Bt2020Cl
        } else if space == ff_sys::AVColorSpace_AVCOL_SPC_RGB {
            ColorSpace::Rgb
        } else {
            log::warn!(
                "color_space unsupported, falling back to Bt709 requested={space} fallback=Bt709"
            );
            ColorSpace::Bt709
        }
    }

    /// Converts FFmpeg color range to our ColorRange enum.
    pub(super) fn convert_color_range(range: AVColorRange) -> ColorRange {
        if range == ff_sys::AVColorRange_AVCOL_RANGE_JPEG {
            ColorRange::Full
        } else if range == ff_sys::AVColorRange_AVCOL_RANGE_MPEG {
            ColorRange::Limited
        } else {
            log::warn!(
                "color_range unsupported, falling back to Limited requested={range} fallback=Limited"
            );
            ColorRange::Limited
        }
    }

    /// Converts FFmpeg color primaries to our ColorPrimaries enum.
    pub(super) fn convert_color_primaries(primaries: AVColorPrimaries) -> ColorPrimaries {
        if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_BT709 {
            ColorPrimaries::Bt709
        } else if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_BT470BG {
            ColorPrimaries::Bt470bg
        } else if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_SMPTE170M {
            ColorPrimaries::Smpte170m
        } else if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_SMPTE240M {
            ColorPrimaries::Smpte240m
        } else if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_FILM {
            ColorPrimaries::Film
        } else if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_SMPTE431 {
            ColorPrimaries::DciP3
        } else if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_SMPTE432 {
            ColorPrimaries::DisplayP3
        } else if primaries == ff_sys::AVColorPrimaries_AVCOL_PRI_BT2020 {
            ColorPrimaries::Bt2020
        } else {
            log::warn!(
                "color_primaries unsupported, falling back to Bt709 requested={primaries} fallback=Bt709"
            );
            ColorPrimaries::Bt709
        }
    }

    /// Converts FFmpeg codec ID to our VideoCodec enum.
    pub(super) fn convert_codec(codec_id: AVCodecID) -> VideoCodec {
        if codec_id == ff_sys::AVCodecID_AV_CODEC_ID_H264 {
            VideoCodec::H264
        } else if codec_id == ff_sys::AVCodecID_AV_CODEC_ID_HEVC {
            VideoCodec::H265
        } else if codec_id == ff_sys::AVCodecID_AV_CODEC_ID_VP8 {
            VideoCodec::Vp8
        } else if codec_id == ff_sys::AVCodecID_AV_CODEC_ID_VP9 {
            VideoCodec::Vp9
        } else if codec_id == ff_sys::AVCodecID_AV_CODEC_ID_AV1 {
            VideoCodec::Av1
        } else if codec_id == ff_sys::AVCodecID_AV_CODEC_ID_MPEG4 {
            VideoCodec::Mpeg4
        } else if codec_id == ff_sys::AVCodecID_AV_CODEC_ID_PRORES {
            VideoCodec::ProRes
        } else {
            log::warn!(
                "video codec unsupported, falling back to H264 codec_id={codec_id} fallback=H264"
            );
            VideoCodec::H264
        }
    }

    /// Converts our `PixelFormat` to FFmpeg `AVPixelFormat`.
    pub(super) fn pixel_format_to_av(format: PixelFormat) -> AVPixelFormat {
        match format {
            PixelFormat::Yuv420p => ff_sys::AVPixelFormat_AV_PIX_FMT_YUV420P,
            PixelFormat::Yuv422p => ff_sys::AVPixelFormat_AV_PIX_FMT_YUV422P,
            PixelFormat::Yuv444p => ff_sys::AVPixelFormat_AV_PIX_FMT_YUV444P,
            PixelFormat::Rgb24 => ff_sys::AVPixelFormat_AV_PIX_FMT_RGB24,
            PixelFormat::Bgr24 => ff_sys::AVPixelFormat_AV_PIX_FMT_BGR24,
            PixelFormat::Rgba => ff_sys::AVPixelFormat_AV_PIX_FMT_RGBA,
            PixelFormat::Bgra => ff_sys::AVPixelFormat_AV_PIX_FMT_BGRA,
            PixelFormat::Gray8 => ff_sys::AVPixelFormat_AV_PIX_FMT_GRAY8,
            PixelFormat::Nv12 => ff_sys::AVPixelFormat_AV_PIX_FMT_NV12,
            PixelFormat::Nv21 => ff_sys::AVPixelFormat_AV_PIX_FMT_NV21,
            PixelFormat::Yuv420p10le => ff_sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE,
            PixelFormat::Yuv422p10le => ff_sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE,
            PixelFormat::Yuv444p10le => ff_sys::AVPixelFormat_AV_PIX_FMT_YUV444P10LE,
            PixelFormat::Yuva444p10le => ff_sys::AVPixelFormat_AV_PIX_FMT_YUVA444P10LE,
            PixelFormat::P010le => ff_sys::AVPixelFormat_AV_PIX_FMT_P010LE,
            PixelFormat::Gbrpf32le => ff_sys::AVPixelFormat_AV_PIX_FMT_GBRPF32LE,
            _ => {
                log::warn!(
                    "pixel_format has no AV mapping, falling back to Yuv420p format={format:?} fallback=AV_PIX_FMT_YUV420P"
                );
                ff_sys::AVPixelFormat_AV_PIX_FMT_YUV420P
            }
        }
    }

    /// The range the current frame's YUV values are read in: the caller's override,
    /// else what the frame records.
    pub(super) fn source_range(&self) -> ColorRange {
        self.color_range_override
            .unwrap_or_else(|| crate::shared::color_range::frame_color_range(&self.frame))
    }

    /// The matrix the current frame's YUV values are read with; see
    /// [`frame_matrix`](crate::shared::color_range::frame_matrix).
    pub(super) fn source_matrix(&self, height: u32) -> ff_sys::SwsMatrix {
        crate::shared::color_range::frame_matrix(&self.frame, self.color_space_override, height)
    }

    /// Converts pixel format and/or scales a frame using `libswscale`.
    ///
    /// The `sws_ctx` is cached and recreated only when the source/destination
    /// parameters change (cache key: `(src_w, src_h, src_fmt, dst_w, dst_h, dst_fmt)`).
    pub(super) unsafe fn convert_with_sws(
        &mut self,
        src_width: u32,
        src_height: u32,
        src_format: i32,
        dst_width: u32,
        dst_height: u32,
        dst_format: i32,
    ) -> Result<VideoFrame, DecodeError> {
        // SAFETY: Caller ensures frame and context pointers are valid
        unsafe {
            // Get or create SwScale context, invalidating cache when parameters change.
            let range = self.source_range();
            let full_range = range == ColorRange::Full;
            let matrix = self.source_matrix(src_height);
            let cache_key = (
                src_width, src_height, src_format, dst_width, dst_height, dst_format, range, matrix,
            );
            if self.sws_cache_key != Some(cache_key) {
                // The old context (if any) drops on reassignment.
                self.sws_ctx = Some(
                    ff_sys::ScaleContext::new(
                        src_width as i32,
                        src_height as i32,
                        src_format,
                        dst_width as i32,
                        dst_height as i32,
                        dst_format,
                        // Exact rounding: a matrix other than the default makes the
                        // fast path miss a saturated colour by a few levels (#1986).
                        ff_sys::swscale::scale_flags::BILINEAR
                            | ff_sys::swscale::scale_flags::ACCURATE_RND
                            | ff_sys::swscale::scale_flags::FULL_CHR_H_INT,
                    )
                    .map_err(|e| DecodeError::Ffmpeg {
                        code: 0,
                        message: format!("Failed to create sws context: {e}"),
                    })?,
                );
                // A context reads every input as limited until told otherwise, which
                // turns a full-range source's black grey and its white dim (#1985).
                // Said explicitly for a known limited range too: a YUVJ pixel format
                // reads as full by default, so a limited override has to be stated.
                if range != ColorRange::Unknown
                    && let Some(ctx) = self.sws_ctx.as_mut()
                    && let Err(e) = ctx.set_input_range(full_range)
                {
                    log::warn!("input range not applied range={range:?} error={e}");
                }
                // A context reads every input as BT.601 until told otherwise, which
                // shifts an HD source's colour when it becomes RGB (#1986). A YUV
                // output is left alone: it keeps the source's matrix by default, and
                // stating one makes libswscale squeeze a limited input's levels.
                if !Self::convert_pixel_format(dst_format).is_yuv()
                    && let Some(ctx) = self.sws_ctx.as_mut()
                    && let Err(e) = ctx.set_input_matrix(matrix)
                {
                    log::warn!("matrix not applied matrix={matrix:?} error={e}");
                }
                self.sws_cache_key = Some(cache_key);
            }

            let Some(sws_ctx) = self.sws_ctx.as_mut() else {
                return Err(DecodeError::Ffmpeg {
                    code: 0,
                    message: "SwsContext not initialized".to_string(),
                });
            };

            // Allocate destination frame (owned; freed on scope exit by Drop).
            let mut dst_frame = ff_sys::Frame::new().map_err(|e| DecodeError::Ffmpeg {
                code: e.code(),
                message: format!(
                    "Failed to allocate frame: {}",
                    ff_sys::av_error_string(e.code())
                ),
            })?;

            dst_frame.set_width(dst_width as i32);
            dst_frame.set_height(dst_height as i32);
            dst_frame.set_format(dst_format);

            dst_frame.get_buffer(0).map_err(|e| DecodeError::Ffmpeg {
                code: e.code(),
                message: format!(
                    "Failed to allocate frame buffer: {}",
                    ff_sys::av_error_string(e.code())
                ),
            })?;

            // Perform conversion/scaling from the decoder's frame into the owned
            // destination frame (the number of input rows to process is read
            // internally from the source frame's height).
            // SAFETY: `dst_frame` was allocated via `get_buffer` just above and its
            // geometry matches the context; `self.frame` is a decoded source frame.
            // (Already inside an `unsafe` block above.)
            sws_ctx
                .scale_frames(&self.frame, &mut dst_frame)
                .map_err(|e| DecodeError::Ffmpeg {
                    code: 0,
                    message: format!("Failed to scale frame: {e}"),
                })?;

            dst_frame.set_pts(self.frame.pts());

            let mut video_frame = self.av_frame_to_video_frame(&dst_frame)?;
            // A YUV output keeps the source's matrix, so it says which: a converter to
            // RGB downstream (the preview's) reads it rather than guessing (#1986).
            if Self::convert_pixel_format(dst_format).is_yuv() {
                video_frame.set_color_space(crate::shared::color_range::matrix_space(matrix));
            }

            Ok(video_frame)
        }
    }
}
