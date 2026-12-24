//! A shape clip rendered as a still image (#1906).
//!
//! A shape is rasterised once, at canvas resolution, and written as an RGBA TIFF at a
//! path
//! fixed by its content and the canvas size. TIFF rather than PNG: this workspace's
//! image encoder does not write PNG (#2053). Every route then composites that file
//! as it does any still, so the CPU export, the GPU export and the preview agree pixel
//! for pixel. The derivation maps a shape to the path alone and reads nothing; the
//! render and the preview write the file before they derive.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use ff_format::{ShapeSpec, VideoFrame};

use crate::clip::ClipSource;
use crate::error::TimelineError;
use crate::timeline::Timeline;

/// Where the still of `spec` at `width` by `height` is kept. The same shape at the
/// same size is one file, so a second render reuses it.
pub(crate) fn still_path(spec: &ShapeSpec, width: u32, height: u32) -> PathBuf {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{spec:?}").hash(&mut hasher);
    (width, height).hash(&mut hasher);
    std::env::temp_dir()
        .join("avio-shapes")
        .join(format!("{:016x}_{width}x{height}.tiff", hasher.finish()))
}

/// Writes the still of every shape clip on `timeline`'s video tracks, unless it is
/// there already.
///
/// # Errors
///
/// [`TimelineError::Encode`] when a still cannot be written.
pub(crate) fn write_stills(timeline: &Timeline) -> Result<(), TimelineError> {
    let (width, height) = (timeline.canvas_width(), timeline.canvas_height());
    for clip in timeline.video_tracks().iter().flat_map(|t| &t.clips) {
        let ClipSource::Shape(spec) = &clip.source else {
            continue;
        };
        let path = still_path(spec, width, height);
        if path.exists() {
            continue;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| TimelineError::TimelineRenderFailed {
                reason: format!("cannot create the shape cache {}: {e}", dir.display()),
            })?;
        }
        let frame =
            VideoFrame::from_rgba(width, height, spec.rasterize(width, height)).map_err(|e| {
                TimelineError::TimelineRenderFailed {
                    reason: format!("shape raster invalid: {e}"),
                }
            })?;
        // RGBA: the TIFF default is RGB24, which would drop the shape's transparency.
        // Written under a name of this thread's own and moved into place, so a write
        // that fails leaves no half-written file for the next render to reuse, and two
        // renders drawing one shape at once do not write one file together.
        let partial = path.with_extension(format!(
            "{}-{:?}.partial.tiff",
            std::process::id(),
            std::thread::current().id()
        ));
        ff_encode::ImageEncoder::create(&partial)
            .width(width)
            .height(height)
            .pixel_format(ff_format::PixelFormat::Rgba)
            .build()
            .and_then(|enc| enc.encode(&frame))
            .map_err(TimelineError::Encode)?;
        // Another render may have placed the same still first; its file is as good.
        if let Err(e) = std::fs::rename(&partial, &path) {
            let _ = std::fs::remove_file(&partial);
            if !path.exists() {
                return Err(TimelineError::TimelineRenderFailed {
                    reason: format!("cannot place the shape still {}: {e}", path.display()),
                });
            }
        }
    }
    Ok(())
}
