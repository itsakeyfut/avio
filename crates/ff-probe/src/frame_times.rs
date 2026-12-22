//! Every frame time of a file's video, read from its packets.

use std::path::Path;
use std::time::Duration;

use crate::ProbeError;

/// The presentation time of every frame of `path`'s first video stream, in
/// presentation order, on the file's own clock.
///
/// Only packets are read, so no decoder is opened; a frame is one packet. A
/// variable-frame-rate file is the reason to ask: its frames are not at
/// `index / rate`, and placing them by index needs each one's actual time. A packet
/// with no timestamp is skipped.
///
/// The whole file is read, which for a long recording takes as long as reading it
/// from disk; ask once per file.
///
/// # Errors
///
/// [`ProbeError::FileNotFound`], [`ProbeError::CannotOpen`] or
/// [`ProbeError::InvalidMedia`] as [`open`](crate::open) returns them, and
/// [`ProbeError::NoStreams`] for a file with no video stream.
pub fn frame_times(path: impl AsRef<Path>) -> Result<Vec<Duration>, ProbeError> {
    let path = path.as_ref();
    if !path.exists() {
        return Err(ProbeError::FileNotFound {
            path: path.to_path_buf(),
        });
    }
    let mut ctx = ff_sys::InputFormatContext::open(path).map_err(|e| ProbeError::CannotOpen {
        path: path.to_path_buf(),
        reason: ff_sys::av_error_string(e.code()),
    })?;
    ctx.find_stream_info()
        .map_err(|e| ProbeError::InvalidMedia {
            path: path.to_path_buf(),
            reason: ff_sys::av_error_string(e.code()),
        })?;
    let video = (0..ctx.nb_streams() as usize)
        .find(|&i| {
            ctx.stream(i).is_some_and(|s| {
                s.codecpar().codec_type() == ff_sys::AVMediaType_AVMEDIA_TYPE_VIDEO
            })
        })
        .ok_or_else(|| ProbeError::NoStreams {
            path: path.to_path_buf(),
        })?;
    let time_base = ctx
        .stream(video)
        .map_or(ff_sys::AVRational { num: 0, den: 1 }, |s| s.time_base());
    if time_base.num <= 0 || time_base.den <= 0 {
        return Err(ProbeError::InvalidMedia {
            path: path.to_path_buf(),
            reason: "the video stream has no time base".to_string(),
        });
    }
    let mut pkt = ff_sys::Packet::new().map_err(|e| ProbeError::Ffmpeg {
        code: e.code(),
        message: ff_sys::av_error_string(e.code()),
    })?;
    // Stream counts are u32, so an index fits in the packet's i32.
    #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
    let video = video as i32;
    let mut ticks: Vec<i64> = Vec::new();
    // End of file and a read error both end the scan with what was read.
    while ctx.read_frame(&mut pkt).is_ok() {
        if pkt.stream_index() == video {
            // A stream may write only decode timestamps on its packets.
            let ts = if pkt.pts() == ff_sys::AV_NOPTS_VALUE {
                pkt.dts()
            } else {
                pkt.pts()
            };
            if ts != ff_sys::AV_NOPTS_VALUE {
                ticks.push(ts);
            }
        }
        pkt.unref();
    }
    // Packets arrive in decode order; frames are shown in timestamp order.
    ticks.sort_unstable();
    let (num, den) = (i128::from(time_base.num), i128::from(time_base.den));
    Ok(ticks
        .into_iter()
        .filter(|&t| t >= 0)
        .map(|t| {
            let nanos = i128::from(t) * num * 1_000_000_000 / den;
            Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
        })
        .collect())
}
