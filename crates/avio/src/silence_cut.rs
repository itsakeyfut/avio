//! Turning detected silence into edits (#1880).
//!
//! [`SilenceDetector`](crate::SilenceDetector) reports silent intervals in a source
//! file's own time. This module maps them onto a clip on the timeline, keeps a margin
//! around the speech either side, and builds the command that removes what is left.
//! It does no I/O: the host runs the detector, shows the proposed regions for review,
//! and applies the command, normally as one named undo step:
//!
//! ```ignore
//! let silences = SilenceDetector::new(source).run()?;
//! let regions = silence_cut_regions(editor.current(), clip, &silences, &SilenceCut::default())?;
//! editor.apply_labeled(&silence_cut_command(clip, &regions), "Delete silences")?;
//! ```
//!
//! The cut follows the clip's group, so a linked video clip loses the same ranges and
//! stays in sync. A video clip that is not linked to the audio is not touched.

use std::ops::Range;
use std::time::Duration;

use ff_analysis::SilenceRange;

use crate::edit::{Command, EditError, clip_footprint, clip_of};
use crate::ids::ClipId;
use crate::timeline::Timeline;

/// How much of a detected silence is kept, and which silences are too short to cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SilenceCut {
    /// Kept at each end of a silence, so the fall-off of the word before it and the
    /// onset of the word after it are not cut away. A cut exactly at the detection
    /// threshold clips the start of words.
    pub padding: Duration,
    /// A region shorter than this after padding is left in place. Short pauses are the
    /// rhythm of speech, and cutting them makes the result sound chopped.
    pub min_cut: Duration,
}

impl Default for SilenceCut {
    /// 150 ms of padding at each end and a 200 ms minimum cut. With the detector's
    /// default 500 ms minimum silence, the shortest pause that is cut is half a second,
    /// and it keeps 300 ms of it.
    fn default() -> Self {
        Self {
            padding: Duration::from_millis(150),
            min_cut: Duration::from_millis(200),
        }
    }
}

/// The timeline ranges to remove from `clip`, given silences detected in its source.
///
/// Each silence is clamped to the part of the source the clip plays, mapped onto the
/// timeline through the clip's `in_point`, `offset` and `speed`, shrunk by
/// [`SilenceCut::padding`] at both ends, and dropped when shorter than
/// [`SilenceCut::min_cut`]. The result is in ascending order and does not overlap,
/// ready for review and for [`silence_cut_command`]. A clip with no silence in its
/// played range gives an empty list.
///
/// # Errors
///
/// Returns [`EditError::ClipNotFound`] when `clip` is not in `timeline`.
pub fn silence_cut_regions(
    timeline: &Timeline,
    clip: ClipId,
    silences: &[SilenceRange],
    options: &SilenceCut,
) -> Result<Vec<Range<Duration>>, EditError> {
    let c = clip_of(timeline, clip).ok_or(EditError::ClipNotFound { id: clip })?;
    let speed = c.playback_rate().max(crate::MIN_SPEED);
    let in_point = c.in_point.unwrap_or(Duration::ZERO);
    // The source the clip plays ends at its out-point; without one it runs to the end
    // of the file, which bounds nothing here.
    let source_end = c.out_point;
    let footprint_end = clip_footprint(c).map(|f| c.offset + f);
    let to_timeline = |source: Duration| -> Option<Duration> {
        let elapsed = source.checked_sub(in_point)?;
        // A ramp is mapped through its curve, not its mean rate (#1874).
        let secs = if c.speed_track.is_some() {
            c.timeline_elapsed(elapsed.as_secs_f64())
        } else {
            elapsed.as_secs_f64() / speed
        };
        Duration::try_from_secs_f64(secs).ok().map(|d| c.offset + d)
    };

    let mut regions: Vec<Range<Duration>> = Vec::new();
    for silence in silences {
        let src_start = silence.start.max(in_point);
        let src_end = source_end.map_or(silence.end, |out| silence.end.min(out));
        if src_start >= src_end {
            continue; // outside the part of the source the clip plays
        }
        let (Some(t_start), Some(t_end)) = (to_timeline(src_start), to_timeline(src_end)) else {
            continue;
        };
        let start = t_start + options.padding;
        let mut end = t_end.saturating_sub(options.padding);
        if let Some(clip_end) = footprint_end {
            end = end.min(clip_end);
        }
        if end <= start || end.saturating_sub(start) < options.min_cut {
            continue;
        }
        regions.push(start..end);
    }
    regions.sort_by_key(|r| r.start);
    // The detector does not report overlapping intervals, but a caller-built list
    // might; merging keeps the command's ranges disjoint.
    let mut merged: Vec<Range<Duration>> = Vec::with_capacity(regions.len());
    for r in regions {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    Ok(merged)
}

/// The command that removes `regions` from `clip` and its group, closing each gap.
///
/// A [`Command::Batch`] of [`Command::RippleDeleteRange`], latest region first, so each
/// removal leaves the positions of the regions before it where
/// [`silence_cut_regions`] put them. Applied through
/// [`Editor::apply_labeled`](crate::Editor::apply_labeled) it is one undo step. An empty
/// `regions` gives an empty batch, which changes nothing.
#[must_use]
pub fn silence_cut_command(clip: ClipId, regions: &[Range<Duration>]) -> Command {
    Command::Batch(
        regions
            .iter()
            .rev()
            .map(|r| Command::RippleDeleteRange {
                clip,
                start: r.start,
                end: r.end,
            })
            .collect(),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{Clip, Editor};

    fn secs(v: f64) -> Duration {
        Duration::from_secs_f64(v)
    }

    fn silence(start: f64, end: f64) -> SilenceRange {
        SilenceRange {
            start: secs(start),
            end: secs(end),
        }
    }

    /// No padding and no minimum, so a test sees the mapping alone.
    const RAW: SilenceCut = SilenceCut {
        padding: Duration::ZERO,
        min_cut: Duration::ZERO,
    };

    fn one_clip(clip: Clip) -> (Timeline, ClipId) {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .audio_track(vec![clip])
            .build()
            .unwrap();
        let id = t.audio_tracks()[0].clips[0].id;
        (t, id)
    }

    #[test]
    fn regions_should_map_source_time_through_in_point_offset_and_speed() {
        // Source 10..30 s at 2x, placed at 5 s: source s maps to 5 + (s - 10) / 2.
        let (t, c) = one_clip(
            Clip::new("talk.wav")
                .trim(secs(10.0), secs(30.0))
                .offset(secs(5.0))
                .with_speed(2.0),
        );
        let r = silence_cut_regions(&t, c, &[silence(14.0, 18.0)], &RAW).unwrap();
        assert_eq!(r, vec![secs(7.0)..secs(9.0)]);
    }

    #[test]
    fn regions_should_map_source_time_through_a_frame_rate_reinterpretation() {
        // Read at half rate, source s maps to (s - 10) * 2 on the timeline (#1980).
        let mut clip = Clip::new("talk.mp4").trim(secs(10.0), secs(30.0));
        clip.interpretation.frame_rate =
            Some(crate::FrameRateOverride::new(60.into(), 30.into()).unwrap());
        let (t, c) = one_clip(clip);
        let r = silence_cut_regions(&t, c, &[silence(14.0, 18.0)], &RAW).unwrap();
        assert_eq!(r, vec![secs(8.0)..secs(16.0)]);
    }

    #[test]
    fn regions_should_map_source_time_through_a_speed_ramp() {
        // From 1x to 2x over 2 s: after t seconds the clip has consumed t + t^2/4 of
        // source, so silence at source 0.5..1.5 s sits at about 0.449..1.162 s.
        // Mutation: the mean rate puts it at 0.300..0.900 s.
        use ff_filter::{AnimationTrack, Easing, Keyframe};
        let ramp = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 1.0, Easing::Linear))
            .push(Keyframe::new(secs(2.0), 2.0, Easing::Linear));
        let (t, c) = one_clip(
            Clip::new("talk.wav")
                .trim(Duration::ZERO, secs(5.0))
                .with_speed_track(ramp),
        );
        let r = silence_cut_regions(&t, c, &[silence(0.5, 1.5)], &RAW).unwrap();
        let (start, end) = (r[0].start.as_secs_f64(), r[0].end.as_secs_f64());
        assert!((start - (6f64.sqrt() - 2.0)).abs() < 1e-3, "{start}");
        assert!((end - (10f64.sqrt() - 2.0)).abs() < 1e-3, "{end}");
    }

    #[test]
    fn regions_should_keep_padding_either_side_of_the_silence() {
        let (t, c) = one_clip(Clip::new("talk.wav").trim(Duration::ZERO, secs(10.0)));
        let r = silence_cut_regions(&t, c, &[silence(2.0, 4.0)], &SilenceCut::default()).unwrap();
        // The detected boundaries are 2.0 and 4.0; a cut on them clips the words.
        assert_eq!(r, vec![secs(2.15)..secs(3.85)]);
    }

    #[test]
    fn regions_should_drop_a_pause_shorter_than_the_minimum_cut() {
        let (t, c) = one_clip(Clip::new("talk.wav").trim(Duration::ZERO, secs(10.0)));
        // 0.45 s of silence keeps 0.15 s after padding, under the 0.2 s minimum.
        let short = silence(2.0, 2.45);
        // 0.55 s keeps 0.25 s, over it.
        let long = silence(5.0, 5.55);
        let r = silence_cut_regions(&t, c, &[short, long], &SilenceCut::default()).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].start, secs(5.15));
    }

    #[test]
    fn regions_should_ignore_silence_outside_the_played_source() {
        let (t, c) = one_clip(Clip::new("talk.wav").trim(secs(10.0), secs(20.0)));
        let r = silence_cut_regions(
            &t,
            c,
            &[silence(0.0, 5.0), silence(25.0, 30.0), silence(18.0, 25.0)],
            &RAW,
        )
        .unwrap();
        // Only the tail 18..20 of the last one is played, at timeline 8..10.
        assert_eq!(r, vec![secs(8.0)..secs(10.0)]);
    }

    #[test]
    fn regions_should_be_sorted_and_merged() {
        let (t, c) = one_clip(Clip::new("talk.wav").trim(Duration::ZERO, secs(10.0)));
        let r = silence_cut_regions(
            &t,
            c,
            &[silence(6.0, 7.0), silence(1.0, 2.0), silence(1.5, 3.0)],
            &RAW,
        )
        .unwrap();
        assert_eq!(r, vec![secs(1.0)..secs(3.0), secs(6.0)..secs(7.0)]);
    }

    #[test]
    fn regions_of_a_clip_with_no_silence_should_be_empty() {
        let (t, c) = one_clip(Clip::new("talk.wav").trim(Duration::ZERO, secs(10.0)));
        let r = silence_cut_regions(&t, c, &[], &SilenceCut::default()).unwrap();
        assert!(r.is_empty());
        let out = crate::apply(&t, &silence_cut_command(c, &r)).unwrap();
        assert_eq!(out.audio_tracks()[0].clips.len(), 1);
        assert_eq!(out.audio_tracks()[0].clips[0].out_point, Some(secs(10.0)));
    }

    #[test]
    fn regions_of_an_unknown_clip_should_fail() {
        let (t, _) = one_clip(Clip::new("talk.wav").trim(Duration::ZERO, secs(10.0)));
        assert_eq!(
            silence_cut_regions(&t, ClipId::UNSET, &[], &RAW).unwrap_err(),
            EditError::ClipNotFound { id: ClipId::UNSET }
        );
    }

    #[test]
    fn command_should_remove_the_latest_region_first() {
        let c = ClipId::UNSET;
        let Command::Batch(steps) =
            silence_cut_command(c, &[secs(1.0)..secs(2.0), secs(5.0)..secs(6.0)])
        else {
            panic!("expected a batch");
        };
        let starts: Vec<Duration> = steps
            .iter()
            .map(|s| match s {
                Command::RippleDeleteRange { start, .. } => *start,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(starts, vec![secs(5.0), secs(1.0)]);
    }

    #[test]
    fn applying_a_cut_should_remove_every_region_and_be_one_undo_step() {
        let (t, c) = one_clip(Clip::new("talk.wav").trim(Duration::ZERO, secs(10.0)));
        let regions =
            silence_cut_regions(&t, c, &[silence(2.0, 4.0), silence(6.0, 7.0)], &RAW).unwrap();
        let mut ed = Editor::new(t.clone());
        ed.apply_labeled(&silence_cut_command(c, &regions), "Delete silences")
            .unwrap();
        let clips = &ed.current().audio_tracks()[0].clips;
        let spans: Vec<(Duration, Option<Duration>, Option<Duration>)> = clips
            .iter()
            .map(|c| (c.offset, c.in_point, c.out_point))
            .collect();
        // Source 0..2, 4..6 and 7..10 play back to back: 2 + 2 + 3 = 7 s.
        assert_eq!(
            spans,
            vec![
                (secs(0.0), Some(secs(0.0)), Some(secs(2.0))),
                (secs(2.0), Some(secs(4.0)), Some(secs(6.0))),
                (secs(4.0), Some(secs(7.0)), Some(secs(10.0))),
            ]
        );
        assert_eq!(ed.undo_label(), Some("Delete silences"));
        let shape = |t: &Timeline| -> Vec<(ClipId, Duration, Option<Duration>, Option<Duration>)> {
            t.audio_tracks()[0]
                .clips
                .iter()
                .map(|c| (c.id, c.offset, c.in_point, c.out_point))
                .collect()
        };
        let back = ed.undo().unwrap();
        assert_eq!(shape(back), shape(&t), "undo restores the clip exactly");
        assert!(!ed.can_undo(), "the whole cut was one step");
    }
}
