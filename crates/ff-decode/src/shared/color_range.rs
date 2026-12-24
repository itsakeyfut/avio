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

/// The YCbCr matrix a frame's values are to be read with (#1986): `override_`,
/// else the frame's tag, else the conventional assumption by height, BT.601 below
/// 720 lines and BT.709 from there.
///
/// An override or tag naming a matrix libswscale cannot convert (BT.2020, `YCgCo`)
/// falls through to the next rule.
pub(crate) fn frame_matrix(
    frame: &ff_sys::Frame,
    override_: Option<ff_format::ColorSpace>,
    height: u32,
) -> ff_sys::SwsMatrix {
    use ff_format::ColorSpace;
    let named = |space: ColorSpace| match space {
        ColorSpace::Bt709 => Some(ff_sys::SwsMatrix::Bt709),
        ColorSpace::Bt470bg | ColorSpace::Smpte170m => Some(ff_sys::SwsMatrix::Bt601),
        _ => None,
    };
    let tagged = match frame.colorspace() {
        ff_sys::AVColorSpace_AVCOL_SPC_BT709 => Some(ff_sys::SwsMatrix::Bt709),
        ff_sys::AVColorSpace_AVCOL_SPC_BT470BG | ff_sys::AVColorSpace_AVCOL_SPC_SMPTE170M => {
            Some(ff_sys::SwsMatrix::Bt601)
        }
        _ => None,
    };
    override_
        .and_then(named)
        .or(tagged)
        .unwrap_or(if height < 720 {
            ff_sys::SwsMatrix::Bt601
        } else {
            ff_sys::SwsMatrix::Bt709
        })
}

/// The tag for a matrix, as a frame carries it: BT.601 is written as SMPTE 170M.
pub(crate) fn matrix_space(matrix: ff_sys::SwsMatrix) -> ff_format::ColorSpace {
    match matrix {
        ff_sys::SwsMatrix::Bt709 => ff_format::ColorSpace::Bt709,
        ff_sys::SwsMatrix::Bt601 => ff_format::ColorSpace::Smpte170m,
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

    #[test]
    fn frame_matrix_should_prefer_the_override_then_the_tag_then_the_height() {
        // Mutation: the tag winning over the override, or the boundary at 719/721
        // lines, picks the other matrix in one of these.
        use ff_format::ColorSpace;
        use ff_sys::SwsMatrix::{Bt601, Bt709};
        let mut f = ff_sys::Frame::new().expect("frame allocation should succeed");
        f.set_colorspace(ff_sys::AVColorSpace_AVCOL_SPC_UNSPECIFIED);
        assert_eq!(frame_matrix(&f, None, 719), Bt601, "untagged SD");
        assert_eq!(frame_matrix(&f, None, 720), Bt709, "untagged HD");
        f.set_colorspace(ff_sys::AVColorSpace_AVCOL_SPC_BT709);
        assert_eq!(frame_matrix(&f, None, 480), Bt709, "a tag beats the height");
        assert_eq!(
            frame_matrix(&f, Some(ColorSpace::Smpte170m), 1080),
            Bt601,
            "an override beats the tag"
        );
        f.set_colorspace(ff_sys::AVColorSpace_AVCOL_SPC_BT2020_NCL);
        assert_eq!(
            frame_matrix(&f, None, 1080),
            Bt709,
            "an unconvertible tag falls through"
        );
        assert_eq!(
            frame_matrix(&f, Some(ColorSpace::Bt2020Ncl), 480),
            Bt601,
            "and so does an unconvertible override"
        );
    }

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
