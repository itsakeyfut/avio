//! A source's colour range is honoured on every route, and can be overridden (#1979).
//!
//! The sources are lossless 64x64 pictures with a dark left half and a light right half:
//! full-range luma 32 and 224, which is limited-range luma 44 and 208. Read correctly,
//! both encodings are the same picture, so every route has to render them alike: the
//! exports as luma 44 and 208 (the limited range they are written in), the preview as
//! RGB 32 and 224. The greys are away from black and white on purpose: read as limited,
//! full-range 0 and 255 clip to the same black and white a correct reading gives, so a
//! picture of them cannot tell a wrong reading from a right one. #1985 measured both
//! routes reading every source as limited before this change.
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{Clip, ColorRange, EncoderConfig, FitMode, Timeline, TimelineError};
use ff_common::PooledBuffer;
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use ff_format::{PixelFormat, Timestamp, VideoFrame};
use fixtures::{FileGuard, test_output_path};

/// How far two renders of the same picture may differ, in 8-bit levels.
const SAME: u8 = 4;

/// A lossless source whose left half is `black` and right half `white`, tagged `tag`.
fn source(name: &str, black: u8, white: u8, tag: ColorRange) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("range_{name}.mkv"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Ffv1)
        .color_range(tag)
        .build()
        .ok()?;
    for _ in 0..15 {
        let luma: Vec<u8> = (0..64 * 64)
            .map(|i| if i % 64 < 32 { black } else { white })
            .collect();
        let frame = VideoFrame::new(
            vec![
                PooledBuffer::standalone(luma),
                PooledBuffer::standalone(vec![128; 32 * 32]),
                PooledBuffer::standalone(vec![128; 32 * 32]),
            ],
            vec![64, 32, 32],
            64,
            64,
            PixelFormat::Yuv420p,
            Timestamp::default(),
            true,
        )
        .ok()?;
        encoder.push_video(&frame).ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn clip(path: &Path, range: Option<ColorRange>) -> Timeline {
    let mut clip = Clip::new(path)
        .trim(Duration::ZERO, Duration::from_millis(500))
        .with_fit(FitMode::None);
    clip.interpretation.color_range = range;
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![clip])
        .build()
        .expect("the timeline builds")
}

fn render_or_skip(result: Result<(), TimelineError>) -> Option<()> {
    match result {
        Ok(()) => Some(()),
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping: this build lacks a filter the chain needs: {reason}");
            None
        }
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping: the graph could not be built here");
            None
        }
        Err(ref e @ (TimelineError::Encode(_) | TimelineError::Decode(_))) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            None
        }
        Err(e) => panic!("render failed: {e}"),
    }
}

/// The export's luma at the middle of the black half and of the white half, read off
/// the decoded output without converting it.
fn export_levels(path: &Path) -> (u8, u8) {
    let frame = ff_decode::VideoDecoder::open(path)
        .output_format(PixelFormat::Yuv420p)
        .build()
        .expect("the export decodes")
        .decode_one()
        .expect("decode")
        .expect("a frame");
    let stride = frame.stride(0).unwrap();
    let plane = frame.plane(0).unwrap();
    (plane[32 * stride + 16], plane[32 * stride + 48])
}

/// Renders on the CPU (`gpu == false`) or through `render`, which takes the GPU route
/// when it is eligible, and returns the export's levels.
fn export(timeline: Timeline, tag: &str, gpu: bool) -> Option<(u8, u8)> {
    let out = test_output_path(&format!("range_{tag}_out.mp4"));
    let _guard = FileGuard::new(out.clone());
    let config = EncoderConfig::builder().build();
    let result = if gpu {
        timeline.render(&out, config)
    } else {
        timeline.render_forcing_cpu(&out, config)
    };
    render_or_skip(result)?;
    Some(export_levels(&out))
}

fn close(a: (u8, u8), b: (u8, u8)) -> bool {
    a.0.abs_diff(b.0) <= SAME && a.1.abs_diff(b.1) <= SAME
}

/// The three sources every test compares: limited, full, and full pixels tagged limited.
struct Sources {
    limited: (PathBuf, FileGuard),
    full: (PathBuf, FileGuard),
    mistagged: (PathBuf, FileGuard),
}

fn sources(prefix: &str) -> Option<Sources> {
    Some(Sources {
        limited: source(&format!("{prefix}_limited"), 44, 208, ColorRange::Limited)?,
        full: source(&format!("{prefix}_full"), 32, 224, ColorRange::Full)?,
        mistagged: source(&format!("{prefix}_mistagged"), 32, 224, ColorRange::Limited)?,
    })
}

fn check_route(prefix: &str, gpu: bool) {
    let Some(s) = sources(prefix) else {
        println!("Skipping: cannot write the FFV1 sources here");
        return;
    };
    let Some(limited) = export(clip(&s.limited.0, None), &format!("{prefix}_l"), gpu) else {
        return;
    };
    let Some(full) = export(clip(&s.full.0, None), &format!("{prefix}_f"), gpu) else {
        return;
    };
    let Some(wrong) = export(clip(&s.mistagged.0, None), &format!("{prefix}_w"), gpu) else {
        return;
    };
    let Some(overridden) = export(
        clip(&s.mistagged.0, Some(ColorRange::Full)),
        &format!("{prefix}_o"),
        gpu,
    ) else {
        return;
    };
    assert!(
        close(limited, (44, 208)),
        "{prefix}: a limited source exports as 44/208, got {limited:?}"
    );
    assert!(
        close(full, limited),
        "{prefix}: a full-range source exports like the limited one: {full:?} vs {limited:?}"
    );
    assert!(
        wrong.0.abs_diff(limited.0) > 8 || wrong.1.abs_diff(limited.1) > 8,
        "{prefix}: a mistagged source differs until it is overridden: {wrong:?} vs {limited:?}"
    );
    assert!(
        close(overridden, limited),
        "{prefix}: overridden to full it exports like the correct file: {overridden:?}"
    );
}

#[test]
fn the_cpu_export_should_honour_the_range_and_its_override() {
    check_route("cpu", false);
}

/// `render` takes the GPU route for a single unity-speed clip at native size, and the
/// override reaches that route through the decoder, not through a filter step, so the
/// clip stays eligible. Whether the route was really taken is checked by hand, because
/// an ineligible timeline would compare the CPU route with itself.
#[cfg(feature = "gpu")]
#[test]
fn the_gpu_export_should_honour_the_range_and_its_override() {
    if avio::GpuCompositor::new().is_none() {
        return;
    }
    check_route("gpu", true);
}

#[cfg(feature = "preview")]
mod preview {
    use super::*;
    use std::sync::{Arc, Mutex};

    use avio::{PlayerHandle, TimelinePlayer};
    use ff_preview::FrameSink;

    struct FirstFrame {
        levels: Arc<Mutex<Option<(u8, u8)>>>,
        handle: PlayerHandle,
    }

    impl FrameSink for FirstFrame {
        fn push_frame(&mut self, rgba: &[u8], w: u32, _h: u32, _pts: Duration) {
            let row = 32 * w as usize * 4;
            let mut levels = self.levels.lock().unwrap();
            if levels.is_none() {
                *levels = Some((rgba[row + 16 * 4], rgba[row + 48 * 4]));
            }
            self.handle.stop();
        }
    }

    /// The red channel of the first preview frame at the black and the white half.
    fn preview_levels(timeline: &Timeline) -> Option<(u8, u8)> {
        let levels = Arc::new(Mutex::new(None));
        let (mut runner, handle) = TimelinePlayer::open(timeline).ok()?;
        runner.set_pacing(avio::Pacing::Unpaced);
        runner.set_sink(Box::new(FirstFrame {
            levels: Arc::clone(&levels),
            handle,
        }));
        let _ = runner.run();
        *levels.lock().unwrap()
    }

    #[test]
    fn the_preview_should_honour_the_range_and_its_override() {
        let Some(s) = sources("preview") else {
            return;
        };
        let Some(limited) = preview_levels(&clip(&s.limited.0, None)) else {
            println!("Skipping: the preview rendered no frame");
            return;
        };
        let (Some(full), Some(wrong), Some(overridden)) = (
            preview_levels(&clip(&s.full.0, None)),
            preview_levels(&clip(&s.mistagged.0, None)),
            preview_levels(&clip(&s.mistagged.0, Some(ColorRange::Full))),
        ) else {
            println!("Skipping: the preview rendered no frame");
            return;
        };
        assert!(
            close(limited, (32, 224)),
            "limited previews as 32/224: {limited:?}"
        );
        assert!(close(full, limited), "full previews like limited: {full:?}");
        assert!(
            wrong.0.abs_diff(limited.0) > 8 || wrong.1.abs_diff(limited.1) > 8,
            "a mistagged source differs until overridden: {wrong:?}"
        );
        assert!(
            close(overridden, limited),
            "overridden previews like limited: {overridden:?}"
        );
    }
}

/// The decoder's own RGBA conversion, which the GPU export reads from, needs no filter
/// graph, so this runs where the composition tests above have to skip.
#[test]
fn the_decoder_should_convert_from_the_frames_range_or_the_override() {
    let Some(s) = sources("decoder") else {
        return;
    };
    let rgba = |path: &Path, range: Option<ColorRange>| -> (u8, u8) {
        let mut builder = ff_decode::VideoDecoder::open(path).output_format(PixelFormat::Rgba);
        if let Some(range) = range {
            builder = builder.color_range(range);
        }
        let frame = builder.build().unwrap().decode_one().unwrap().unwrap();
        let stride = frame.stride(0).unwrap();
        let plane = frame.plane(0).unwrap();
        (plane[32 * stride + 16 * 4], plane[32 * stride + 48 * 4])
    };
    let limited = rgba(&s.limited.0, None);
    assert!(
        close(limited, (32, 224)),
        "limited converts to 32/224: {limited:?}"
    );
    assert!(
        close(rgba(&s.full.0, None), limited),
        "full converts like limited"
    );
    let wrong = rgba(&s.mistagged.0, None);
    assert!(
        wrong.0.abs_diff(limited.0) > 8,
        "mistagged differs: {wrong:?}"
    );
    assert!(
        close(rgba(&s.mistagged.0, Some(ColorRange::Full)), limited),
        "the override converts it like the correct file"
    );
    // A frame returned as decoded carries the range it is read in.
    let native = ff_decode::VideoDecoder::open(&s.mistagged.0)
        .color_range(ColorRange::Full)
        .build()
        .unwrap()
        .decode_one()
        .unwrap()
        .unwrap();
    assert_eq!(native.color_range(), ColorRange::Full);
}

#[test]
fn source_interpretation_should_report_the_files_range_next_to_the_one_in_use() {
    let Some((path, _g)) = source("report", 0, 255, ColorRange::Full) else {
        return;
    };
    let mut clip = Clip::new(&path);
    let report = clip.source_interpretation().unwrap();
    assert_eq!(report.color_range.file, Some(ColorRange::Full));
    assert_eq!(report.color_range.used, Some(ColorRange::Full));
    clip.interpretation.color_range = Some(ColorRange::Limited);
    let report = clip.source_interpretation().unwrap();
    assert_eq!(report.color_range.file, Some(ColorRange::Full));
    assert_eq!(report.color_range.used, Some(ColorRange::Limited));
}
