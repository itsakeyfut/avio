//! The range a decoded frame's YUV values are recorded in, shared by the decoders
//! so they report the same range for the same file (#2012).

use ff_format::ColorRange;
use ff_sys::AVPixelFormat;

/// The range `frame` records: its tag, else full for a JPEG format, which is full
/// range by definition, else unknown.
pub(crate) fn frame_color_range(frame: &ff_sys::Frame) -> ColorRange {
    match frame.color_range() {
        ff_sys::AVColorRange_AVCOL_RANGE_JPEG => ColorRange::Full,
        ff_sys::AVColorRange_AVCOL_RANGE_MPEG => ColorRange::Limited,
        _ if is_jpeg_format(frame.format()) => ColorRange::Full,
        _ => ColorRange::Unknown,
    }
}

/// Whether `fmt` is one of the full-range JPEG YUV formats.
pub(crate) fn is_jpeg_format(fmt: AVPixelFormat) -> bool {
    fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUVJ420P
        || fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUVJ422P
        || fmt == ff_sys::AVPixelFormat_AV_PIX_FMT_YUVJ444P
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(format: AVPixelFormat, range: ff_sys::AVColorRange) -> ff_sys::Frame {
        let mut frame = ff_sys::Frame::new().expect("frame allocation should succeed");
        frame.set_format(format);
        frame.set_color_range(range);
        frame
    }

    #[test]
    fn frame_color_range_should_read_an_untagged_jpeg_format_as_full() {
        // Mutation: dropping the JPEG-format rule reports Unknown here.
        let untagged = ff_sys::AVColorRange_AVCOL_RANGE_UNSPECIFIED;
        let jpeg = frame(ff_sys::AVPixelFormat_AV_PIX_FMT_YUVJ420P, untagged);
        assert_eq!(frame_color_range(&jpeg), ColorRange::Full);
        let plain = frame(ff_sys::AVPixelFormat_AV_PIX_FMT_YUV420P, untagged);
        assert_eq!(frame_color_range(&plain), ColorRange::Unknown);
        let tagged = frame(
            ff_sys::AVPixelFormat_AV_PIX_FMT_YUV420P,
            ff_sys::AVColorRange_AVCOL_RANGE_MPEG,
        );
        assert_eq!(frame_color_range(&tagged), ColorRange::Limited);
    }
}
