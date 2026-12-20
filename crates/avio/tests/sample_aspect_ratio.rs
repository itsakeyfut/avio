//! A source whose pixels are not square is shown at its display shape (#1976).
//!
//! The sources are 720×576, the SD raster that carries 4:3 and 16:9 alike: tagged 64:45
//! it is displayed 1024×576 (16:9), tagged 16:15 it is 768×576 (4:3). Treated as square
//! pixels both are 5:4. The renders are read off the decoded frames: where the bright
//! picture starts and ends along a row, never the file's length or its header.
//!
//! An untagged file needs a format with nowhere to record the ratio, because an MPEG-4
//! bitstream always records one (1:1 when nothing is set). A PNG without a `pHYs` chunk
//! is that file.
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone (RK-002).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, FitMode, Timeline, TimelineError};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::{FilterError, FilterStep};
use ff_format::{PixelFormat, Rational};
use fixtures::{FileGuard, test_output_path, yuv420p_frame};

const BRIGHT: u8 = 200;

/// A 720×576 bright source tagged `sar` (`None` writes no ratio, which MPEG-4 records
/// as 1:1). `None` where this build cannot write or read it back.
fn sd_source(tag: &str, sar: Option<Rational>) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("sar_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut builder = VideoEncoder::create(&path)
        .video(720, 576, 30.0)
        .video_codec(VideoCodec::Mpeg4);
    if let Some(r) = sar {
        builder = builder.sample_aspect_ratio(r);
    }
    let mut encoder = match builder.build() {
        Ok(e) => e,
        Err(e) => {
            println!("Skipping: cannot build the encoder: {e}");
            return None;
        }
    };
    for _ in 0..30 {
        if let Err(e) = encoder.push_video(&yuv420p_frame(720, 576, BRIGHT, 128, 128)) {
            println!("Skipping: push_video failed: {e}");
            return None;
        }
    }
    if let Err(e) = encoder.finish() {
        println!("Skipping: finish failed: {e}");
        return None;
    }
    if let Err(e) = ff_decode::VideoDecoder::open(&path).build() {
        println!("Skipping: this build cannot read back the source it wrote: {e}");
        return None;
    }
    Some((path, guard))
}

/// A 720×576 PNG with no `pHYs` chunk: a video stream that records no ratio at all.
fn untagged_png(tag: &str) -> (PathBuf, FileGuard) {
    let path = test_output_path(&format!("sar_{tag}.png"));
    let guard = FileGuard::new(path.clone());
    image::RgbImage::from_pixel(720, 576, image::Rgb([BRIGHT, BRIGHT, BRIGHT]))
        .save(&path)
        .unwrap();
    (path, guard)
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

/// The first and last column of the first frame's middle row whose luma reads as the
/// bright source rather than the black canvas.
fn bright_columns(path: &PathBuf) -> (usize, usize) {
    let mut decoder = ff_decode::VideoDecoder::open(path)
        .output_format(PixelFormat::Yuv420p)
        .build()
        .expect("the render decodes");
    let frame = decoder.decode_one().expect("decode").expect("a frame");
    let stride = frame.stride(0).unwrap_or(frame.width() as usize);
    let row = frame.height() as usize / 2;
    let plane = frame.plane(0).expect("a luma plane");
    let line = &plane[row * stride..row * stride + frame.width() as usize];
    let lit: Vec<usize> = line
        .iter()
        .enumerate()
        .filter(|(_, v)| **v > 128)
        .map(|(i, _)| i)
        .collect();
    (*lit.first().expect("some picture"), *lit.last().unwrap())
}

fn one_clip(path: &PathBuf, canvas: (u32, u32), fit: FitMode) -> Timeline {
    Timeline::builder()
        .canvas(canvas.0, canvas.1)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(path)
                .trim(Duration::ZERO, Duration::from_millis(500))
                .with_fit(fit),
        ])
        .build()
        .expect("the timeline builds")
}

#[test]
fn the_probe_should_report_the_ratio_and_the_display_shape() {
    let Some((wide, _gw)) = sd_source("probe_wide", Some(Rational::new(64, 45))) else {
        return;
    };
    let Some((square, _gs)) = sd_source("probe_square", Some(Rational::new(1, 1))) else {
        return;
    };
    let (png, _gp) = untagged_png("probe_untagged");

    let info = ff_probe::open(&wide).unwrap();
    let v = &info.video_streams()[0];
    assert_eq!(v.sample_aspect_ratio(), Some(Rational::new(64, 45)));
    assert_eq!((v.width(), v.height(), v.display_width()), (720, 576, 1024));
    assert!((v.display_aspect_ratio() - 16.0 / 9.0).abs() < 1e-9);
    assert!(
        (v.aspect_ratio() - 1.25).abs() < 1e-9,
        "the coded shape is unchanged"
    );

    let info = ff_probe::open(&square).unwrap();
    assert_eq!(
        info.video_streams()[0].sample_aspect_ratio(),
        Some(Rational::new(1, 1))
    );

    let info = ff_probe::open(&png).unwrap();
    let v = &info.video_streams()[0];
    assert_eq!(
        v.sample_aspect_ratio(),
        None,
        "a PNG without pHYs records no ratio"
    );
    assert_eq!(v.display_width(), 720);
}

#[test]
fn a_fitted_anamorphic_clip_should_take_its_display_shape() {
    // A 640×360 (16:9) canvas: 16:9 material fills the width, 4:3 material is 480 wide
    // and pillarboxed to columns 80..559. Square pixels would make both 450 wide.
    let canvas = (640, 360);
    for (tag, sar, (left, right)) in [
        ("fit_wide", Rational::new(64, 45), (0, 639)),
        ("fit_four_three", Rational::new(16, 15), (80, 559)),
    ] {
        let Some((src, _g)) = sd_source(tag, Some(sar)) else {
            return;
        };
        let out = test_output_path(&format!("sar_{tag}_out.mp4"));
        let _go = FileGuard::new(out.clone());
        if render_or_skip(
            one_clip(&src, canvas, FitMode::Fit)
                .render_forcing_cpu(&out, EncoderConfig::builder().build()),
        )
        .is_none()
        {
            return;
        }
        let (l, r) = bright_columns(&out);
        assert!(
            l.abs_diff(left) <= 2 && r.abs_diff(right) <= 2,
            "{tag}: picture spans {l}..={r}, want about {left}..={right}"
        );
    }
}

#[test]
fn an_anamorphic_clip_at_native_size_should_be_drawn_at_its_display_width() {
    // At native size the picture starts at the canvas origin; 1024 wide at 64:45, where
    // square pixels would draw it 720 wide.
    let Some((src, _g)) = sd_source("native_wide", Some(Rational::new(64, 45))) else {
        return;
    };
    let out = test_output_path("sar_native_cpu.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(
        one_clip(&src, (1280, 720), FitMode::None)
            .render_forcing_cpu(&out, EncoderConfig::builder().build()),
    )
    .is_none()
    {
        return;
    }
    let (l, r) = bright_columns(&out);
    assert!(
        l <= 2 && r.abs_diff(1023) <= 2,
        "CPU: picture spans {l}..={r}, want 0..=1023"
    );
}

/// The GPU route takes a single unity-speed clip placed at its native size, and maps the
/// squaring `Scale` to its own scale node. Whether the route was really taken is checked
/// once by hand (RK-030): a timeline the GPU route declines would compare the CPU route
/// with itself.
#[cfg(feature = "gpu")]
#[test]
fn the_gpu_route_should_draw_an_anamorphic_clip_at_its_display_width_too() {
    if avio::GpuCompositor::new().is_none() {
        return; // no adapter: the GPU leg is unreachable here
    }
    let Some((src, _g)) = sd_source("native_wide_gpu", Some(Rational::new(64, 45))) else {
        return;
    };
    let out = test_output_path("sar_native_gpu.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(
        one_clip(&src, (1280, 720), FitMode::None).render(&out, EncoderConfig::builder().build()),
    )
    .is_none()
    {
        return;
    }
    let (l, r) = bright_columns(&out);
    assert!(
        l <= 2 && r.abs_diff(1023) <= 2,
        "GPU: picture spans {l}..={r}, want 0..=1023"
    );
}

#[test]
fn the_preview_should_square_an_anamorphic_clip_and_leave_a_square_one_alone() {
    let Some((wide, _gw)) = sd_source("preview_wide", Some(Rational::new(64, 45))) else {
        return;
    };
    let Some((square, _gs)) = sd_source("preview_square", Some(Rational::new(1, 1))) else {
        return;
    };
    let wide = Clip::new(&wide).realtime_layer_descriptor();
    assert!(
        matches!(
            wide.effects.first(),
            Some(FilterStep::Scale {
                width: 1024,
                height: 576,
                ..
            })
        ),
        "the preview layer starts with the squaring scale: {:?}",
        wide.effects
    );
    let square = Clip::new(&square).realtime_layer_descriptor();
    assert!(
        !square
            .effects
            .iter()
            .any(|s| matches!(s, FilterStep::Scale { .. })),
        "a square-pixel clip gets no extra step"
    );
}

#[test]
fn a_square_or_untagged_clip_should_render_at_its_coded_size_as_before() {
    let Some((square, _gs)) = sd_source("plain_square", Some(Rational::new(1, 1))) else {
        return;
    };
    let out = test_output_path("sar_plain_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(
        one_clip(&square, (1280, 720), FitMode::None)
            .render_forcing_cpu(&out, EncoderConfig::builder().build()),
    )
    .is_none()
    {
        return;
    }
    let (l, r) = bright_columns(&out);
    assert!(
        l <= 2 && r.abs_diff(719) <= 2,
        "square: picture spans {l}..={r}, want 0..=719"
    );
}

#[test]
fn an_out_of_range_ratio_should_be_ignored_rather_than_allocated() {
    // 255:1 is the widest ratio MPEG-4 can store; 720 coded pixels would become a
    // 183 600-pixel-wide frame. The file is trusted for its pictures, not for that.
    let Some((src, _g)) = sd_source("hostile", Some(Rational::new(255, 1))) else {
        return;
    };
    let info = ff_probe::open(&src).unwrap();
    assert_eq!(
        info.video_streams()[0].sample_aspect_ratio(),
        Some(Rational::new(255, 1)),
        "the probe still reports what the file says"
    );
    let layer = Clip::new(&src).realtime_layer_descriptor();
    assert!(
        !layer
            .effects
            .iter()
            .any(|s| matches!(s, FilterStep::Scale { .. })),
        "no squaring step for an out-of-range width: {:?}",
        layer.effects
    );
}
