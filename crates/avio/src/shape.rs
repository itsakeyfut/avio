//! A shape clip rendered as a still image (#1906).
//!
//! A shape is rasterised once, at canvas resolution, and written as an RGBA TIFF at a
//! path
//! fixed by its content and the canvas size, in a directory of this process's own. TIFF rather than PNG: this workspace's
//! image encoder does not write PNG (#2053). Every route then composites that file
//! as it does any still, so the CPU export, the GPU export and the preview agree pixel
//! for pixel. The derivation maps a shape to the path alone and reads nothing; the
//! render and the preview write the file before they derive.

use std::hash::{BuildHasher, Hash, Hasher};
use std::path::PathBuf;

use ff_format::{ShapeSpec, VideoFrame};

use crate::clip::ClipSource;
use crate::error::TimelineError;
use crate::timeline::Timeline;

/// Where the still of `spec` at `width` by `height` is kept. The same shape at the
/// same size is one file, so a second render in this process reuses it.
pub(crate) fn still_path(spec: &ShapeSpec, width: u32, height: u32) -> PathBuf {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{spec:?}").hash(&mut hasher);
    (width, height).hash(&mut hasher);
    cache_dir().join(format!("{:016x}_{width}x{height}.tiff", hasher.finish()))
}

/// This process's own directory for shape stills.
///
/// A directory under a fixed name in the shared temporary directory would let
/// another user place a file at a path this process trusts. This one has a name no
/// one can predict, is created exclusively (it must not exist yet), and on Unix is
/// readable and writable by its owner alone. If none can be made, the last name is
/// returned uncreated, so writing a still fails with an error rather than falling
/// back to a shared location.
fn cache_dir() -> &'static PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let base = std::env::temp_dir();
        let mut dir = base.clone();
        for attempt in 0u32..16 {
            let token = std::collections::hash_map::RandomState::new().hash_one((
                std::process::id(),
                attempt,
                std::time::SystemTime::now(),
            ));
            dir = base.join(format!("avio-shapes-{token:016x}"));
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            if builder.create(&dir).is_ok() {
                return dir;
            }
        }
        dir
    })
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
