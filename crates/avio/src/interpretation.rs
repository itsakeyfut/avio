//! How a clip reads its source, when the file's own tags are wrong (#1978).
//!
//! The override lives on the clip because the model has no source object yet (#1828);
//! [`Timeline::interpret_source`](crate::Timeline::interpret_source) sets it on every
//! clip of one file as one edit, so a correction is still made once per file.

use std::path::Path;

use ff_format::{ColorRange, FieldOrder, Rational};

use crate::clip::Clip;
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
        })
    }
}

#[derive(Default)]
struct FileTags {
    ratio: Option<Rational>,
    order: Option<FieldOrder>,
    range: Option<ColorRange>,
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
