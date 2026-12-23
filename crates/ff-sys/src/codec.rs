//! Borrowed handle to a static FFmpeg `AVCodec`.
//!
//! [`Codec`] wraps a `*const AVCodec` returned by a finder such as
//! [`find_decoder`](Codec::find_decoder). FFmpeg codecs are static singletons
//! owned by the library, so this is a `Copy` borrowed handle with no `Drop`; it
//! replaces the raw `*const AVCodec` in the safe API.

use std::ffi::CString;
use std::ptr::NonNull;

use crate::{AVCodec, AVCodecID};

/// A borrowed handle to a static FFmpeg codec.
#[derive(Clone, Copy, Debug)]
pub struct Codec {
    ptr: NonNull<AVCodec>,
}

impl Codec {
    /// Finds a decoder by codec id, returning `None` when none is registered.
    ///
    /// This is a pure table lookup with no precondition, so it is a safe fn.
    #[must_use]
    pub fn find_decoder(codec_id: AVCodecID) -> Option<Self> {
        // SAFETY: `find_decoder` is a pure table lookup that dereferences no
        //         caller pointer; it returns a valid static codec pointer or `None`.
        let ptr = unsafe { crate::avcodec::find_decoder(codec_id) }?;
        NonNull::new(ptr.cast_mut()).map(|ptr| Self { ptr })
    }

    /// Finds an encoder by codec id, returning `None` when none is registered.
    ///
    /// A pure table lookup with no precondition, so it is a safe fn.
    #[must_use]
    pub fn find_encoder(codec_id: AVCodecID) -> Option<Self> {
        // SAFETY: `find_encoder` is a pure table lookup that dereferences no
        //         caller pointer; it returns a valid static codec pointer or `None`.
        let ptr = unsafe { crate::avcodec::find_encoder(codec_id) }?;
        NonNull::new(ptr.cast_mut()).map(|ptr| Self { ptr })
    }

    /// Finds an encoder by name (e.g. `"libx264"`), returning `None` when none is
    /// registered or `name` contains an interior null byte.
    ///
    /// A pure table lookup with no precondition, so it is a safe fn.
    #[must_use]
    pub fn find_encoder_by_name(name: &str) -> Option<Self> {
        let c_name = CString::new(name).ok()?;
        // SAFETY: `c_name` is a valid NUL-terminated C string that outlives the
        //         call; `find_encoder_by_name` reads only that string and returns a
        //         valid static codec pointer or `None`.
        let ptr = unsafe { crate::avcodec::find_encoder_by_name(c_name.as_ptr()) }?;
        NonNull::new(ptr.cast_mut()).map(|ptr| Self { ptr })
    }

    /// The pixel formats this codec accepts, in its order of preference, or `None`
    /// when it declares no restriction.
    #[must_use]
    pub fn supported_pixel_formats(&self) -> Option<Vec<crate::AVPixelFormat>> {
        // `avcodec_get_supported_config` arrived in libavcodec 61.13 (FFmpeg 7.1); an
        // older build reads the codec's own list, which FFmpeg 8 no longer exposes.
        #[cfg(ffmpeg8)]
        {
            let mut configs: *const std::ffi::c_void = std::ptr::null();
            let mut count: std::ffi::c_int = 0;
            // SAFETY: `self.ptr` is a valid static codec; a null context asks for the
            //         codec's own list. On success `configs` points at a static array
            //         of `count` pixel formats owned by FFmpeg, or is null for no
            //         restriction.
            let ret = unsafe {
                crate::avcodec_get_supported_config(
                    std::ptr::null(),
                    self.ptr.as_ptr(),
                    crate::AVCodecConfig_AV_CODEC_CONFIG_PIX_FORMAT,
                    0,
                    &raw mut configs,
                    &raw mut count,
                )
            };
            if ret < 0 || configs.is_null() {
                return None;
            }
            let len = usize::try_from(count).unwrap_or(0);
            // SAFETY: FFmpeg reported `len` pixel formats at `configs`, which it owns
            //         for the life of the process; they are copied out here.
            let formats =
                unsafe { std::slice::from_raw_parts(configs.cast::<crate::AVPixelFormat>(), len) };
            Some(formats.to_vec())
        }
        #[cfg(not(ffmpeg8))]
        {
            // SAFETY: `self.ptr` is a valid static codec; `pix_fmts` is null or a
            //         static array FFmpeg ends with `AV_PIX_FMT_NONE`, read up to it.
            unsafe {
                let mut cursor = (*self.ptr.as_ptr()).pix_fmts;
                if cursor.is_null() {
                    return None;
                }
                let mut formats = Vec::new();
                while *cursor != crate::AVPixelFormat_AV_PIX_FMT_NONE {
                    formats.push(*cursor);
                    cursor = cursor.add(1);
                }
                Some(formats)
            }
        }
    }

    /// Returns the underlying codec pointer for FFI calls.
    ///
    /// [`Codec`] is a lightweight borrowed handle to a static FFmpeg codec, not a
    /// sealed owned resource, so it deliberately exposes its raw pointer for
    /// consumers that read codec-descriptor fields (`sample_fmts`, `capabilities`,
    /// …) the safe API does not (yet) mirror.
    // seal-allow-raw: Codec is a borrowed static handle, intentionally out of the
    // #1506 owned-type seal (see #1566); consumers read AVCodec descriptor fields
    // through this pointer.
    #[must_use]
    pub const fn as_ptr(&self) -> *const AVCodec {
        self.ptr.as_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_pixel_formats_should_list_what_the_encoder_accepts() {
        let Some(prores) = Codec::find_encoder_by_name("prores_ks") else {
            return; // no ProRes encoder in this build
        };
        let formats = prores
            .supported_pixel_formats()
            .expect("ProRes declares its formats");
        assert!(formats.contains(&crate::AVPixelFormat_AV_PIX_FMT_YUV422P10LE));
        assert!(!formats.contains(&crate::AVPixelFormat_AV_PIX_FMT_YUV420P));
    }

    #[test]
    fn find_decoder_should_return_none_for_codec_none() {
        // `AV_CODEC_ID_NONE` is the sentinel with no registered decoder, so the
        // lookup is deterministically empty regardless of the linked FFmpeg build.
        let result = Codec::find_decoder(crate::AVCodecID_AV_CODEC_ID_NONE);
        assert!(result.is_none());
    }

    #[test]
    fn find_encoder_should_return_none_for_codec_none() {
        // `AV_CODEC_ID_NONE` has no registered encoder, so the lookup is
        // deterministically empty regardless of the linked FFmpeg build.
        let result = Codec::find_encoder(crate::AVCodecID_AV_CODEC_ID_NONE);
        assert!(result.is_none());
    }
}
