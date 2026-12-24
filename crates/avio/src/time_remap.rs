//! A clip whose speed is keyframed: the map from its timeline time to its source
//! time (#1874).
//!
//! The curve is a rate over the clip's own timeline time, zero at the clip's start.
//! Clip-local rather than timeline-global, unlike the other automation tracks: the
//! clip's length is the time the curve takes to consume its source, so a curve read
//! at absolute positions would change the clip's length whenever the clip moved.
//!
//! The source in- and out-points stay fixed and the length follows the curve, the
//! rule a constant speed already follows. Every place that turns one clock into the
//! other reads [`RateMap`], so the edit path, the export and the preview cannot
//! disagree on where a clip ends.

use std::time::Duration;

use ff_filter::{AnimationTrack, Easing, Keyframe};

use crate::clip::MIN_SPEED;

/// How many pieces a segment between two keyframes is integrated in. The rate is
/// smooth inside a segment, so 32 Simpson pieces put the error far below a sample.
const PIECES_PER_SEGMENT: u32 = 32;

/// The integral of a clip's rate curve, tabulated: timeline seconds since the clip's
/// start against source seconds since its in-point, both increasing.
#[derive(Debug, Clone)]
pub(crate) struct RateMap {
    /// `(timeline, source)` pairs from `(0, 0)`. Between two points the rate is
    /// taken as linear; past the last the curve holds its final rate.
    points: Vec<(f64, f64)>,
    /// The rate past the last point.
    tail_rate: f64,
}

impl RateMap {
    /// The map of `track` (a speed multiplier over clip-local timeline time), each
    /// rate multiplied by `factor` (the frame-rate reinterpretation) and floored at
    /// [`MIN_SPEED`], as a constant speed is.
    pub(crate) fn new(track: &AnimationTrack<f64>, factor: f64) -> Self {
        let clean = |r: f64| {
            if r.is_finite() {
                r.max(MIN_SPEED)
            } else {
                MIN_SPEED
            }
        };
        let rate = |t: f64| clean(track.value_at(Duration::from_secs_f64(t.max(0.0))) * factor);
        // The rate just before `t`. A keyframe's value starts at its timestamp, so a
        // held segment's end read at the timestamp itself would take the next value.
        let rate_before = |t: f64| {
            let at = Duration::from_secs_f64(t.max(0.0)).saturating_sub(Duration::from_nanos(1));
            clean(track.value_at(at) * factor)
        };
        let mut breaks: Vec<f64> = track
            .keyframes()
            .iter()
            .map(|kf| kf.timestamp.as_secs_f64())
            .filter(|t| *t > 0.0)
            .collect();
        breaks.dedup();
        let mut points = vec![(0.0, 0.0)];
        let mut start = 0.0;
        for end in breaks {
            let step = (end - start) / f64::from(PIECES_PER_SEGMENT);
            for i in 0..PIECES_PER_SEGMENT {
                let (a, b) = (start + step * f64::from(i), start + step * f64::from(i + 1));
                let area = (b - a) / 6.0 * (rate(a) + 4.0 * rate(a.midpoint(b)) + rate_before(b));
                let last = points.last().map_or(0.0, |p| p.1);
                points.push((b, last + area));
            }
            start = end;
        }
        Self {
            points,
            tail_rate: rate(start),
        }
    }

    /// Source seconds consumed after `t` timeline seconds of the clip.
    pub(crate) fn source_at(&self, t: f64) -> f64 {
        let t = t.max(0.0);
        let i = self.points.partition_point(|p| p.0 <= t);
        if i >= self.points.len() {
            let (lt, ls) = self.points[self.points.len() - 1];
            return ls + (t - lt) * self.tail_rate;
        }
        let ((t0, s0), (t1, s1)) = (self.points[i - 1], self.points[i]);
        s0 + (s1 - s0) * (t - t0) / (t1 - t0)
    }

    /// Timeline seconds the clip takes to consume `s` source seconds.
    pub(crate) fn timeline_at(&self, s: f64) -> f64 {
        let s = s.max(0.0);
        let i = self.points.partition_point(|p| p.1 <= s);
        if i >= self.points.len() {
            let (lt, ls) = self.points[self.points.len() - 1];
            return lt + (s - ls) / self.tail_rate;
        }
        let ((t0, s0), (t1, s1)) = (self.points[i - 1], self.points[i]);
        t0 + (t1 - t0) * (s - s0) / (s1 - s0)
    }

    /// The map over the first `source` seconds as `(source, timeline)` corners of a
    /// piecewise-linear function, the form `ff_filter::FilterStep::Retime` takes. At
    /// most `max` pieces: neighbouring points are merged when there are more.
    pub(crate) fn retime_points(&self, source: f64, max: usize) -> Vec<(f64, f64)> {
        let end_t = self.timeline_at(source);
        let mut pts: Vec<(f64, f64)> = self
            .points
            .iter()
            .filter(|p| p.0 < end_t)
            .map(|&(t, s)| (s, t))
            .collect();
        let stride = pts.len().div_ceil(max.max(1)).max(1);
        pts = pts.into_iter().step_by(stride).collect();
        pts.push((source, end_t));
        pts
    }
}

/// The part of `track` from `by` on, moved to start at zero: the curve the right
/// half of a cut at `by` plays.
///
/// A linear or held segment crossing the cut is cut exactly by moving its keyframes.
/// An eased one is not, because its easing would restart at the cut, so the rest of
/// that segment is resampled into linear pieces that follow the original curve.
pub(crate) fn curve_from(track: &AnimationTrack<f64>, by: Duration) -> AnimationTrack<f64> {
    const RESAMPLE: u32 = 32;
    let keyframes = track.keyframes();
    let next = keyframes.iter().position(|kf| kf.timestamp > by);
    let crossing = next
        .and_then(|i| i.checked_sub(1))
        .map(|i| &keyframes[i])
        .filter(|kf| !matches!(kf.easing, Easing::Linear | Easing::Hold));
    let (Some(_), Some(i)) = (crossing, next) else {
        return crate::preset::moved(track, by, false);
    };
    let end = keyframes[i].timestamp;
    let span = end.saturating_sub(by);
    let mut out = AnimationTrack::new();
    for k in 0..RESAMPLE {
        let into = span.mul_f64(f64::from(k) / f64::from(RESAMPLE));
        out = out.push(Keyframe::new(
            into,
            track.value_at(by + into),
            Easing::Linear,
        ));
    }
    keyframes[i..].iter().fold(out, |t, kf| {
        t.push(Keyframe::new(
            kf.timestamp.saturating_sub(by),
            kf.value,
            kf.easing.clone(),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(from: f64, to: f64, over: f64) -> AnimationTrack<f64> {
        AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, from, Easing::Linear))
            .push(Keyframe::new(
                Duration::from_secs_f64(over),
                to,
                Easing::Linear,
            ))
    }

    #[test]
    fn a_linear_ramp_should_consume_its_integral() {
        // From 1x to 2x over 2 s consumes 1 + 2 = 3 s of source (the trapezoid), then
        // 2 s of source per second. Mutation: reading the rate as a position.
        let map = RateMap::new(&ramp(1.0, 2.0, 2.0), 1.0);
        assert!((map.source_at(2.0) - 3.0).abs() < 1e-9);
        assert!((map.source_at(1.0) - 1.25).abs() < 1e-3);
        assert!((map.source_at(3.0) - 5.0).abs() < 1e-9);
        assert!((map.timeline_at(3.0) - 2.0).abs() < 1e-9);
        assert!((map.timeline_at(5.0) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn the_two_directions_should_invert_each_other() {
        let map = RateMap::new(&ramp(0.5, 4.0, 1.5), 1.0);
        for s in [0.0, 0.1, 0.7, 1.9, 4.2, 9.0] {
            assert!((map.source_at(map.timeline_at(s)) - s).abs() < 1e-9, "{s}");
        }
    }

    #[test]
    fn a_held_segment_should_consume_its_held_rate_to_its_end() {
        // Held at 1x for 60 s, then 2x. Mutation: reading the segment's end at the
        // next keyframe's timestamp adds 60 / 32 / 6 s of source.
        let hold = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 1.0, Easing::Hold))
            .push(Keyframe::new(Duration::from_secs(60), 2.0, Easing::Hold));
        let map = RateMap::new(&hold, 1.0);
        assert!(
            (map.source_at(60.0) - 60.0).abs() < 1e-6,
            "{}",
            map.source_at(60.0)
        );
        assert!((map.source_at(61.0) - 62.0).abs() < 1e-6);
    }

    #[test]
    fn a_curve_cut_inside_an_eased_segment_should_keep_its_rates() {
        // Mutation: moving the keyframes restarts the easing at the cut.
        let eased = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 1.0, Easing::EaseIn))
            .push(Keyframe::new(Duration::from_secs(1), 2.0, Easing::Linear));
        let cut = Duration::from_millis(500);
        let rest = curve_from(&eased, cut);
        for ms in [0u64, 100, 250, 400, 600] {
            let t = Duration::from_millis(ms);
            let want = eased.value_at(cut + t);
            assert!(
                (rest.value_at(t) - want).abs() < 2e-3,
                "{ms} ms: {} vs {want}",
                rest.value_at(t)
            );
        }
    }

    #[test]
    fn a_reinterpretation_factor_should_scale_every_rate() {
        let map = RateMap::new(&ramp(1.0, 1.0, 1.0), 2.0);
        assert!((map.source_at(1.0) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn retime_points_should_end_on_the_source_span_and_respect_the_cap() {
        let map = RateMap::new(&ramp(1.0, 2.0, 2.0), 1.0);
        let pts = map.retime_points(3.0, 8);
        assert!(pts.len() <= 9);
        assert_eq!(pts.first().copied(), Some((0.0, 0.0)));
        let last = pts.last().unwrap();
        assert!((last.0 - 3.0).abs() < 1e-12 && (last.1 - 2.0).abs() < 1e-9);
    }
}
