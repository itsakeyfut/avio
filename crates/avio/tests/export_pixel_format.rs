//! The export's pixel format can be chosen, and a codec that cannot take the
//! default gets one it accepts (#1808).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError, VideoCodec};
use ff_format::PixelFormat;
use fixtures::{FileGuard, make_source_file, test_output_path};

fn source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("export_pixel_format_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, 64, 64, 25.0, 10, 128, 128, 128)?;
    Some((path, guard))
}

fn timeline(src: &PathBuf) -> Timeline {
    Timeline::builder()
        .video_track(vec![
            Clip::new(src).trim(Duration::ZERO, Duration::from_millis(400)),
        ])
        .build()
        .unwrap()
}

/// The pixel format `path`'s video stream is recorded in.
fn recorded_format(path: &PathBuf) -> PixelFormat {
    ff_probe::open(path).unwrap().video_streams()[0].pixel_format()
}

#[test]
fn a_prores_export_should_open_in_a_format_prores_accepts() {
    // Mutation: dropping the codec-driven default leaves yuv420p, which ProRes
    // refuses when the encoder opens.
    let Some((src, _g)) = source("prores") else {
        return;
    };
    let out = test_output_path("export_pixel_format_prores.mov");
    let _o = FileGuard::new(out.clone());
    let config = EncoderConfig::builder()
        .video_codec(VideoCodec::ProRes)
        .build();
    match timeline(&src).render_forcing_cpu(&out, config) {
        Ok(()) => {}
        Err(TimelineError::Encode(ff_encode::EncodeError::NoSuitableEncoder { .. })) => {
            println!("Skipping: this build has no ProRes encoder");
            return;
        }
        Err(e) => panic!("the ProRes export failed: {e}"),
    }
    assert_eq!(recorded_format(&out), PixelFormat::Yuv422p10le);
}

#[test]
fn a_format_the_codec_refuses_should_be_named_in_the_error() {
    // Mutation: dropping the check reaches `avcodec_open2` and its bare EINVAL.
    let Some((src, _g)) = source("refused") else {
        return;
    };
    let out = test_output_path("export_pixel_format_refused.mov");
    let _o = FileGuard::new(out.clone());
    let config = EncoderConfig::builder()
        .video_codec(VideoCodec::ProRes)
        .pixel_format(PixelFormat::Yuv420p)
        .build();
    match timeline(&src).render_forcing_cpu(&out, config) {
        Err(TimelineError::Encode(ff_encode::EncodeError::NoSuitableEncoder { .. })) => {
            println!("Skipping: this build has no ProRes encoder");
        }
        Err(TimelineError::Encode(ff_encode::EncodeError::PixelFormatUnsupported {
            format,
            ..
        })) => assert!(format.contains("Yuv420p"), "{format}"),
        other => panic!("expected PixelFormatUnsupported, got {other:?}"),
    }
}

#[test]
fn a_requested_format_should_reach_the_file() {
    // FFV1 records the format it is given, which reads back as itself. Mutation: not
    // passing the setting to the encoder writes yuv420p.
    let Some((src, _g)) = source("requested") else {
        return;
    };
    let out = test_output_path("export_pixel_format_444.mkv");
    let _o = FileGuard::new(out.clone());
    let config = EncoderConfig::builder()
        .video_codec(VideoCodec::Ffv1)
        .pixel_format(PixelFormat::Yuv444p)
        .build();
    match timeline(&src).render_forcing_cpu(&out, config) {
        Ok(()) => {}
        Err(TimelineError::Encode(ff_encode::EncodeError::NoSuitableEncoder { .. })) => {
            println!("Skipping: this build has no FFV1 encoder");
            return;
        }
        Err(e) => panic!("the export failed: {e}"),
    }
    assert_eq!(recorded_format(&out), PixelFormat::Yuv444p);
}
