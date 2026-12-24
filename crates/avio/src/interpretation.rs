//! How a clip reads its source, when the file's own tags are wrong (#1978).
//!
//! The override lives on the clip because the model has no source object yet (#1828);
//! [`Timeline::interpret_source`](crate::Timeline::interpret_source) sets it on every
//! clip of one file as one edit, so a correction is still made once per file.

use std::path::Path;

use ff_format::{
    AlphaMode, ColorPrimaries, ColorRange, ColorSpace, ColorTransfer, FieldOrder, Rational,
};

use crate::clip::Clip;
use crate::edit::EditError;
use crate::error::TimelineError;

/// Overrides for what a source's file records. `None` reads the file's own value.
///
/// One struct rather than a field per property on [`Clip`], so a later property is
/// added here and a caller copies "how this file is read" as one value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct Interpretation {
    /// The sample (pixel) aspect ratio to read the picture with. `1/1` shows the
    /// coded raster as is; any other ratio stretches it to its display width.
    pub pixel_aspect_ratio: Option<Rational>,
    /// The order of the fields a deinterlacer is told. It changes the render only for
    /// a clip with a `Yadif` effect: the order is retagged just before that effect,
    /// and [`FieldOrder::Progressive`] drops the effect instead, because `yadif`
    /// deinterlaces every frame whatever its tag says.
    pub field_order: Option<FieldOrder>,
    /// The range the source's YUV values are read in. Every route converts a full-range
    /// source to the limited range it works in; this decides which one a source is,
    /// for a file whose tag is wrong or missing (#1979).
    pub color_range: Option<ColorRange>,
    /// The rate the source's frames are read at, in place of the rate the file records
    /// (#1980). The frames are kept and their timing is scaled, so the clip's length on
    /// the timeline changes by `file / read_as` while its in- and out-points, which are
    /// in file time, select the same frames. Exact for a constant-rate source.
    pub frame_rate: Option<FrameRateOverride>,
    /// How the source's colour relates to its alpha. Every route composites straight
    /// colour, which is also what a file says nothing about; a source whose colour
    /// is already multiplied by its alpha is set to [`AlphaMode::Premultiplied`] and
    /// divided back at the head of its layer (#1981). `Straight` and `Unknown` change
    /// nothing.
    pub alpha_mode: Option<AlphaMode>,
    /// Which of the source's audio channels feed the clip's left and right. `None`
    /// plays the channels as the file orders them, mixed to stereo (#2004).
    pub channels: Option<ChannelRoute>,
    /// The YCbCr matrix the source's values were encoded with, for a file whose tag
    /// is wrong or missing (#1986). Every route converts a source from its matrix to
    /// BT.709, the matrix the export is written and tagged in; without an override
    /// the file's tag is used, and an untagged file is read as BT.601 below 720 lines
    /// and BT.709 from there. [`ColorSpace::Bt709`], [`ColorSpace::Bt470bg`] and
    /// [`ColorSpace::Smpte170m`] are accepted; the render refuses any other, and the
    /// preview, which reports no such error, reads it as no override.
    pub color_space: Option<ColorSpace>,
    /// The colour primaries the source was graded in, for a file whose tag is wrong
    /// or missing (#2015). A source whose primaries or transfer are not BT.709 is
    /// converted to BT.709, the gamut and curve the export is written in; without an
    /// override the file's tag is used, and an untagged file is taken as BT.709.
    pub color_primaries: Option<ColorPrimaries>,
    /// The transfer characteristic the source was encoded with; see
    /// [`color_primaries`](Self::color_primaries). An HDR transfer (PQ or HLG) needs
    /// tone mapping, which the render refuses on a build without `zscale`.
    pub color_transfer: Option<ColorTransfer>,
}

/// Two of a source's audio channels routed to stereo, each counted from zero.
///
/// A field recorder's lavalier on its third channel is `ChannelRoute { left: 2,
/// right: 2 }`: that channel alone, on both sides. Each side takes its channel at
/// full level, before the clip's volume, pan and fades. The render refuses a
/// channel the file does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChannelRoute {
    /// The source channel the left output plays.
    pub left: u16,
    /// The source channel the right output plays.
    pub right: u16,
}

impl ChannelRoute {
    /// One source channel on both sides.
    #[must_use]
    pub fn mono(channel: u16) -> Self {
        Self {
            left: channel,
            right: channel,
        }
    }
}

/// A source read at another frame rate than its file records.
///
/// Both rates are kept: the clip's length on the timeline depends on their ratio, and
/// the edit path computes lengths without reading files. The render checks `file`
/// against the source and refuses a clip whose source no longer has that rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FrameRateOverride {
    /// The rate the file records, captured when the override was made.
    pub file: Rational,
    /// The rate the clip reads the file's frames at.
    pub read_as: Rational,
    /// How the frames are timed before the rates apply. A project saved before this
    /// existed reads as [`FrameTiming::Timestamps`].
    #[cfg_attr(feature = "serde", serde(default))]
    pub timing: FrameTiming,
}

/// How a [`FrameRateOverride`] times a source's frames.
///
/// Chosen by the caller, not inferred from the probe: a file reported as variable
/// rate by mistake would otherwise have its picture silently re-timed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FrameTiming {
    /// Each frame keeps its timestamp, scaled by `read_as / file` (#1980). Exact
    /// for a constant-rate source; a variable-rate source keeps its uneven spacing.
    #[default]
    Timestamps,
    /// Frame `n` of the file is placed at `n / file`, where it would be had the file
    /// kept its recorded rate, and then plays at `read_as / file`, so a
    /// variable-rate source shows each frame once (#1988). In- and out-points are on
    /// that clock, which selects the same frames as [`Timestamps`](Self::Timestamps)
    /// for a constant-rate file. The sound is stretched so that it starts and ends
    /// with the picture. The GPU export declines such a clip.
    FrameIndex,
}

impl FrameRateOverride {
    /// An override reading a file recorded at `file` as if it were `read_as`.
    ///
    /// # Errors
    ///
    /// [`EditError::InvalidFrameRate`] when either rate is not positive.
    pub fn new(file: Rational, read_as: Rational) -> Result<Self, EditError> {
        for rate in [file, read_as] {
            if !rate.is_positive() {
                return Err(EditError::InvalidFrameRate(rate));
            }
        }
        Ok(Self {
            file,
            read_as,
            timing: FrameTiming::Timestamps,
        })
    }

    /// This override with its frames placed by index rather than by timestamp.
    #[must_use]
    pub fn by_frame_index(self) -> Self {
        Self {
            timing: FrameTiming::FrameIndex,
            ..self
        }
    }

    /// Whether frames are placed by their index in the file.
    #[must_use]
    pub fn by_index(&self) -> bool {
        self.timing == FrameTiming::FrameIndex
    }

    /// How much faster than recorded the frames play: `read_as / file`.
    #[must_use]
    pub fn factor(&self) -> f64 {
        self.read_as.as_f64() / self.file.as_f64()
    }
}

/// One property of a source: what its file records, and what the clip uses.
///
/// `used` is the override when there is one and the file's value otherwise; both are
/// `None` when neither says anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interpreted<T> {
    /// The value the file records.
    pub file: Option<T>,
    /// The value the clip renders with.
    pub used: Option<T>,
}

impl<T: Copy> Interpreted<T> {
    fn new(file: Option<T>, overridden: Option<T>) -> Self {
        Self {
            file,
            used: overridden.or(file),
        }
    }
}

/// A clip's source as its file describes it, next to how the clip reads it, so a wrong
/// tag can be seen before it is corrected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceInterpretation {
    /// The sample (pixel) aspect ratio.
    pub pixel_aspect_ratio: Interpreted<Rational>,
    /// The field order.
    pub field_order: Interpreted<FieldOrder>,
    /// The colour range.
    pub color_range: Interpreted<ColorRange>,
    /// The frame rate.
    pub frame_rate: Interpreted<Rational>,
}

impl Clip {
    /// Reports, per property, what this clip's source file records and what the clip
    /// renders with.
    ///
    /// Probes the file on each call: nothing caches probe results yet (#1828). A
    /// generated (`Text`/`Solid`) source has no file, so every `file` value is `None`.
    ///
    /// # Errors
    ///
    /// [`TimelineError::SourceUnusable`] when the file cannot be probed or holds no
    /// video stream.
    pub fn source_interpretation(&self) -> Result<SourceInterpretation, TimelineError> {
        let tags = match self.source_path() {
            Some(path) => file_tags(path)?,
            None => FileTags::default(),
        };
        Ok(SourceInterpretation {
            pixel_aspect_ratio: Interpreted::new(
                tags.ratio,
                self.interpretation.pixel_aspect_ratio,
            ),
            field_order: Interpreted::new(tags.order, self.interpretation.field_order),
            color_range: Interpreted::new(tags.range, self.interpretation.color_range),
            frame_rate: Interpreted::new(
                tags.rate,
                self.interpretation.frame_rate.map(|o| o.read_as),
            ),
        })
    }

    /// An override reading this clip's source at `read_as`, with the rate its file
    /// records filled in. Set it with [`Command::SetInterpretation`](crate::Command),
    /// or on every clip of the file with
    /// [`Timeline::interpret_source`](crate::Timeline::interpret_source).
    ///
    /// # Errors
    ///
    /// [`TimelineError::SourceUnusable`] when the source is not a file, cannot be
    /// probed, holds no video stream or reports no usable rate, and
    /// [`TimelineError::InvalidFrameRate`] when `read_as` is not positive.
    pub fn reinterpret_frame_rate(
        &self,
        read_as: Rational,
    ) -> Result<FrameRateOverride, TimelineError> {
        let path = self
            .source_path()
            .ok_or_else(|| TimelineError::SourceUnusable {
                path: String::new(),
                reason: "a generated source has no frame rate to reinterpret".to_string(),
            })?;
        let file = file_tags(path)?
            .rate
            .ok_or_else(|| TimelineError::SourceUnusable {
                path: path.display().to_string(),
                reason: "its video stream reports no frame rate".to_string(),
            })?;
        if !read_as.is_positive() {
            return Err(TimelineError::InvalidFrameRate { rate: read_as });
        }
        // `file` passed `is_positive` when it was read, so the pair is valid as built.
        Ok(FrameRateOverride {
            file,
            read_as,
            timing: FrameTiming::Timestamps,
        })
    }
}

#[derive(Default)]
struct FileTags {
    ratio: Option<Rational>,
    order: Option<FieldOrder>,
    range: Option<ColorRange>,
    rate: Option<Rational>,
}

fn file_tags(path: &Path) -> Result<FileTags, TimelineError> {
    let unusable = |reason: String| TimelineError::SourceUnusable {
        path: path.display().to_string(),
        reason,
    };
    let info = ff_probe::open(path).map_err(|e| unusable(e.to_string()))?;
    let video = info
        .video_streams()
        .first()
        .ok_or_else(|| unusable("it carries no video stream".to_string()))?;
    let range = video.color_range();
    Ok(FileTags {
        ratio: video.sample_aspect_ratio(),
        order: video.field_order(),
        range: (range != ColorRange::Unknown).then_some(range),
        rate: Some(video.frame_rate()).filter(|r| r.is_positive()),
    })
}

#[cfg(test)]
mod tests {

    #[cfg(feature = "serde")]
    #[test]
    fn a_channel_route_should_survive_save_and_reload() {
        // Mutation: dropping `ChannelRoute`'s serde derive fails to compile; leaving
        // the field out of the struct loses the route on reload.
        let interpretation = Interpretation {
            channels: Some(ChannelRoute { left: 2, right: 3 }),
            ..Interpretation::default()
        };
        let saved = serde_json::to_string(&interpretation).unwrap();
        let loaded: Interpretation = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.channels, Some(ChannelRoute { left: 2, right: 3 }));
        assert_eq!(ChannelRoute::mono(2), ChannelRoute { left: 2, right: 2 });
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_gamut_override_should_survive_save_and_reload() {
        // Mutation: leaving a field out of the struct loses its override on reload.
        let interpretation = Interpretation {
            color_primaries: Some(ColorPrimaries::Bt2020),
            color_transfer: Some(ColorTransfer::Bt2020_10),
            ..Interpretation::default()
        };
        let saved = serde_json::to_string(&interpretation).unwrap();
        let loaded: Interpretation = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.color_primaries, Some(ColorPrimaries::Bt2020));
        assert_eq!(loaded.color_transfer, Some(ColorTransfer::Bt2020_10));
        let older: Interpretation = serde_json::from_str("{}").unwrap();
        assert_eq!((older.color_primaries, older.color_transfer), (None, None));
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_matrix_override_should_survive_save_and_reload() {
        // Mutation: leaving the field out of the struct loses the override on reload.
        let interpretation = Interpretation {
            color_space: Some(ColorSpace::Bt709),
            ..Interpretation::default()
        };
        let saved = serde_json::to_string(&interpretation).unwrap();
        let loaded: Interpretation = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.color_space, Some(ColorSpace::Bt709));
        let older: Interpretation = serde_json::from_str("{}").unwrap();
        assert_eq!(older.color_space, None);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn an_alpha_mode_override_should_survive_save_and_reload() {
        // Mutation: dropping `AlphaMode`'s serde derive fails to compile; leaving the
        // field out of the struct loses the override on reload.
        let interpretation = Interpretation {
            alpha_mode: Some(AlphaMode::Premultiplied),
            ..Interpretation::default()
        };
        let saved = serde_json::to_string(&interpretation).unwrap();
        let loaded: Interpretation = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.alpha_mode, Some(AlphaMode::Premultiplied));
        // A project saved before the field existed loads with no override.
        let older: Interpretation = serde_json::from_str("{}").unwrap();
        assert_eq!(older.alpha_mode, None);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_frame_rate_override_saved_without_timing_should_read_by_timestamp() {
        // Projects saved before frame timing existed carry no `timing`. Mutation:
        // dropping the field's `serde(default)` refuses to load them.
        let o = FrameRateOverride::new(Rational::new(30, 1), Rational::new(24, 1))
            .unwrap()
            .by_frame_index();
        let mut saved = serde_json::to_value(o).unwrap();
        saved.as_object_mut().unwrap().remove("timing");
        let loaded: FrameRateOverride = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded.timing, FrameTiming::Timestamps);
        assert_eq!((loaded.file, loaded.read_as), (o.file, o.read_as));
    }
    use super::*;

    #[test]
    fn frame_rate_override_should_refuse_a_rate_that_is_not_positive() {
        let thirty = Rational::new(30, 1);
        for bad in [
            Rational::new(0, 1),
            Rational::new(-30, 1),
            Rational::new(30, 0),
        ] {
            assert!(FrameRateOverride::new(bad, thirty).is_err(), "file {bad}");
            assert!(
                FrameRateOverride::new(thirty, bad).is_err(),
                "read_as {bad}"
            );
        }
        let o = FrameRateOverride::new(Rational::new(60, 1), thirty).unwrap();
        assert!((o.factor() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn playback_rate_should_multiply_speed_by_the_reinterpretation() {
        let mut clip = Clip::new("a.mp4").with_speed(3.0);
        assert!((clip.playback_rate() - 3.0).abs() < 1e-12);
        clip.interpretation.frame_rate = Some(
            FrameRateOverride::new(Rational::new(24, 1), Rational::new(24_000, 1001)).unwrap(),
        );
        assert!((clip.playback_rate() - 3.0 * 1000.0 / 1001.0).abs() < 1e-12);
        assert!(
            (clip.speed - 3.0).abs() < 1e-12,
            "speed stays what the user set"
        );
    }

    #[test]
    fn playback_rate_should_be_floored_where_speed_and_override_multiply_below_it() {
        // The edit path floors `speed` alone; a reinterpretation multiplies after it, and
        // the counts divide by a floored rate, so the product has to be floored too.
        let mut clip = Clip::new("a.mp4").with_speed(crate::MIN_SPEED);
        clip.interpretation.frame_rate =
            Some(FrameRateOverride::new(Rational::new(60, 1), Rational::new(30, 1)).unwrap());
        assert!((clip.playback_rate() - crate::MIN_SPEED).abs() < 1e-12);
        clip.interpretation.frame_rate = Some(FrameRateOverride {
            file: Rational::new(30, 1),
            read_as: Rational::new(0, 1),
            timing: FrameTiming::Timestamps,
        });
        assert!(
            (clip.playback_rate() - crate::MIN_SPEED).abs() < 1e-12,
            "a zero rate"
        );
    }

    #[test]
    fn interpreted_should_use_the_override_before_the_file() {
        let wide = Rational::new(64, 45);
        let square = Rational::new(1, 1);
        assert_eq!(Interpreted::new(Some(square), Some(wide)).used, Some(wide));
        assert_eq!(Interpreted::new(Some(wide), None).used, Some(wide));
        assert_eq!(Interpreted::<Rational>::new(None, None).used, None);
    }

    #[test]
    fn a_generated_source_should_report_no_file_values() {
        let mut clip = Clip::solid(ff_format::Color::BLACK);
        clip.interpretation.field_order = Some(FieldOrder::TopFieldFirst);
        let report = clip.source_interpretation().unwrap();
        assert_eq!(report.field_order.file, None);
        assert_eq!(report.field_order.used, Some(FieldOrder::TopFieldFirst));
    }
}
