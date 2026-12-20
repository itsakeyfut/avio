//! Time primitives for video/audio processing.
//!
//! This module provides [`Rational`] for representing fractions (like time bases
//! and frame rates) and [`Timestamp`] for representing media timestamps with
//! their associated time base.
//!
//! # Examples
//!
//! ```
//! use ff_format::{Rational, Timestamp};
//! use std::time::Duration;
//!
//! // Create a rational number (e.g., 1/90000 time base)
//! let time_base = Rational::new(1, 90000);
//! assert_eq!(time_base.as_f64(), 1.0 / 90000.0);
//!
//! // Create a timestamp at 1 second (90000 * 1/90000)
//! let ts = Timestamp::new(90000, time_base);
//! assert!((ts.as_secs_f64() - 1.0).abs() < 0.0001);
//!
//! // Convert to Duration
//! let duration = ts.as_duration();
//! assert_eq!(duration.as_secs(), 1);
//! ```
//!
//! # Frames, and why the reverse conversion rounds
//!
//! [`Timestamp::from_frame_number`] and [`Timestamp::as_frame_number_rational`] are a pair,
//! and the second one **rounds**. That is not a stylistic choice and it must not be
//! simplified to a cast.
//!
//! **The lossy step is the `Duration` conversion, not the frame rate.** One frame at 30 fps
//! is 33333333.33... nanoseconds and a `Duration` holds whole nanoseconds, so a position
//! computed from a frame and then converted back lands just below the integer. Truncating
//! there loses the frame. Measured over 2006 frames in `avio`'s
//! `tests/frame_rate_round_trip.rs`, flooring the reverse conversion is wrong for between
//! 135 and 783 of them **at every rate including 25 and 50**, where one frame *is* a whole
//! number of nanoseconds; rounding is wrong for none at any rate. The broadcast rates are
//! not a special case here, which is the part that reads as surprising.
//!
//! [`Timecode`] writes a frame position the way a delivery specification writes it, and
//! carries the drop-frame rules.
//!
//! # Beats
//!
//! [`Beats`] is a musical position and [`Tempo`] converts between one and a wall-clock
//! position. A beat count is a fraction rather than a tick index, so triplets and dotted
//! values are exact; the bound that representation has is documented on `Beats`, and
//! reaching it is refused rather than wrapped.

mod beats;
mod rational;
mod tempo;
mod timecode;
mod timestamp;

pub use beats::Beats;
pub use rational::Rational;
pub use tempo::Tempo;
pub use timecode::Timecode;
pub use timestamp::Timestamp;

/// Which frame a position `seconds` into a stream running at `fps` falls on.
///
/// **The one rounding rule**, so that a caller asking where a frame is and a renderer
/// deciding where to put one cannot come to different answers. Everything that converts a
/// position to a frame goes through here: [`Timestamp::as_frame_number`] and, in `avio`,
/// the export's own placement.
///
/// # Rounding, not truncating
///
/// Nearest, which is load-bearing rather than a preference. Converting a position into a
/// `Duration` is inexact at every rate, because a frame is rarely a whole number of
/// nanoseconds and the conversion through `f64` seconds is itself approximate, so
/// truncating here loses frames. Measured over 2006 frames in `avio`'s
/// `tests/frame_rate_round_trip.rs`, flooring is wrong for between 135 and 783 of them at
/// every rate **including 25 and 50**, where one frame *is* a whole number of nanoseconds.
/// Rounding is wrong for none at any rate.
///
/// `None` when `seconds` or `fps` cannot name a frame: a rate that is not positive and
/// finite, or a position that is negative or not finite. Returned rather than clamped so a
/// caller can fall back to an unquantised position instead of collapsing to frame zero.
///
/// The frame count is snapped to a millionth of a frame before it is rounded. Two values
/// that name the same instant can differ by a nanosecond once each has been through its
/// own float arithmetic, and at a position exactly half way between two frames that
/// nanosecond would decide the frame: the end of one clip and the start of the next would
/// round apart and leave a frame empty or covered twice (#1972, measured in 70 of 1904
/// razor cuts at half frames). Snapped, both land on the half and round the same way.
/// Anything further from a tie than a millionth of a frame rounds as before.
///
/// # Examples
///
/// ```
/// use ff_format::time::frame_at_seconds;
///
/// // One second at 29.97 is 29.97002997... frames, and the nearest is 30.
/// assert_eq!(frame_at_seconds(1.0, 30000.0 / 1001.0), Some(30));
/// assert_eq!(frame_at_seconds(-1.0, 30.0), None);
/// assert_eq!(frame_at_seconds(1.0, 0.0), None);
/// ```
#[must_use]
pub fn frame_at_seconds(seconds: f64, fps: f64) -> Option<u64> {
    if !fps.is_finite() || fps <= 0.0 || !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the guard above rejects a negative or non-finite input, and the cast saturates rather than wrapping"
    )]
    Some(((seconds * fps * 1e6).round() / 1e6).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_at_seconds_should_round_a_half_frame_tie_the_same_way_despite_nanosecond_noise() {
        // 8.5 frames at 30 fps is 0.283333... s; a nanosecond either side of it.
        let below = 0.283_333_332;
        let above = 0.283_333_334;
        assert_eq!(frame_at_seconds(below, 30.0), frame_at_seconds(above, 30.0));
        assert_eq!(
            frame_at_seconds(above, 30.0),
            Some(9),
            "the tie rounds away from zero"
        );
        // A position clearly off the tie still rounds to its nearest frame.
        assert_eq!(frame_at_seconds(0.28, 30.0), Some(8));
    }
}
