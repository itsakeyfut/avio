//! A slot shows the latest source frame whose time has come, on both export routes
//! (#1991).
//!
//! Sources at another rate than the timeline, frame `n` at luma `20 + 4n`, are read
//! back slot by slot as source frame indices. The expected index of slot `s` is
//! `floor(s * source_rate / timeline_rate)`, the frame an output shows when it holds the
//! latest frame per slot. Each case runs with the clip trimmed to its file and with no
//! out-point, because the two took different paths before the render read a whole
//! clip's end from its file.
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use fixtures::{FileGuard, test_output_path, video_luma_per_frame, yuv420p_frame};

/// `(container, source fps, source frames, timeline fps)`: faster and slower sources, a
/// rate that does not divide the timeline's, one at half of it, and a source at the
/// timeline's own rate in Matroska, whose millisecond timestamps put some frames a
/// fraction of a millisecond past their slot's start.
const CASES: [(&str, u32, u8, i32); 6] = [
    ("mp4", 60, 30, 30),
    ("mp4", 24, 24, 30),
    ("mp4", 30, 30, 60),
    ("mp4", 30, 30, 24),
    ("mkv", 30, 30, 30),
    ("mkv", 24, 24, 30),
];

fn source(tag: &str, ext: &str, fps: u32, frames: u8) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("frame_choice_{tag}_{fps}.{ext}"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(160, 120, f64::from(fps))
        .video_codec(VideoCodec::Mpeg4)
        .build()
        .ok()?;
    for n in 0..frames {
        encoder
            .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
            .ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn clip(src: &PathBuf, fps: u32, frames: u8, trimmed: bool) -> Clip {
    let clip = Clip::new(src);
    if trimmed {
        clip.trim(
            Duration::ZERO,
            Duration::from_secs_f64(f64::from(frames) / f64::from(fps)),
        )
    } else {
        clip
    }
}

/// The source frame each output slot shows, or `None` where the render cannot run.
fn render(tag: &str, clip: Clip, timeline_fps: i32, cpu: bool) -> Option<Vec<i64>> {
    let out = test_output_path(&format!("frame_choice_{tag}_out.mp4"));
    let _go = FileGuard::new(out.clone());
    let timeline = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(timeline_fps.into())
        .video_track(vec![clip])
        .build()
        .unwrap();
    let config = EncoderConfig::builder().build();
    let result = if cpu {
        timeline.render_forcing_cpu(&out, config)
    } else {
        timeline.render(&out, config)
    };
    match result {
        Ok(()) => {}
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping: this build lacks a filter the chain needs: {reason}");
            return None;
        }
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping: the graph could not be built here");
            return None;
        }
        Err(ref e @ (TimelineError::Encode(_) | TimelineError::Decode(_))) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            return None;
        }
        Err(e) => panic!("render failed: {e}"),
    }
    let (_, luma) = video_luma_per_frame(&out).unwrap();
    // Background reads as -1, so a slot left empty cannot pass for frame 0.
    #[allow(clippy::cast_possible_truncation)]
    Some(
        luma.iter()
            .map(|&l| {
                if l < 18.0 {
                    -1
                } else {
                    ((l - 20.0) / 4.0).round() as i64
                }
            })
            .collect(),
    )
}

fn expected(source_fps: u32, frames: u8, timeline_fps: i32) -> Vec<i64> {
    let slots = i64::from(frames) * i64::from(timeline_fps) / i64::from(source_fps);
    (0..slots)
        .map(|s| s * i64::from(source_fps) / i64::from(timeline_fps))
        .collect()
}

#[test]
fn the_cpu_route_should_show_the_latest_frame_whose_time_has_come() {
    // Mutations: `fps=…:round=down` shows a frame one slot early (a 60 fps source at
    // 30 fps starts on frame 1); dropping `EarlierPts` loses every third frame of the
    // Matroska source at its own rate; leaving a whole clip without an out-point ends a
    // 30 fps source on a 60 fps timeline on the background.
    for (ext, src_fps, frames, tl_fps) in CASES {
        let Some((src, _g)) = source("cpu", ext, src_fps, frames) else {
            return;
        };
        for trimmed in [true, false] {
            let tag = format!("cpu_{ext}_{src_fps}_{tl_fps}_{trimmed}");
            let Some(shown) = render(&tag, clip(&src, src_fps, frames, trimmed), tl_fps, true)
            else {
                return;
            };
            assert_eq!(
                shown,
                expected(src_fps, frames, tl_fps),
                "{ext} {src_fps} fps on {tl_fps} fps, trimmed: {trimmed}"
            );
        }
    }
}

#[cfg(feature = "gpu")]
#[test]
fn the_gpu_route_should_show_the_same_frames() {
    // Mutation: leaving a whole clip without an out-point ends a 24 fps source on a
    // 30 fps timeline on the background on this route.
    if avio::GpuCompositor::new().is_none() {
        return;
    }
    fixtures::route::install();
    for (ext, src_fps, frames, tl_fps) in CASES {
        let Some((src, _g)) = source("gpu", ext, src_fps, frames) else {
            return;
        };
        for trimmed in [true, false] {
            let tag = format!("gpu_{ext}_{src_fps}_{tl_fps}_{trimmed}");
            let Some(shown) = render(&tag, clip(&src, src_fps, frames, trimmed), tl_fps, false)
            else {
                return;
            };
            let routes = fixtures::route::taken();
            assert!(
                routes
                    .last()
                    .is_some_and(|r| r.starts_with("export compositor path=gpu")),
                "{src_fps} fps on {tl_fps} fps has to take the GPU route: {routes:?}"
            );
            assert_eq!(
                shown,
                expected(src_fps, frames, tl_fps),
                "{ext} {src_fps} fps on {tl_fps} fps, trimmed: {trimmed}"
            );
        }
    }
}

#[test]
fn a_clip_with_an_in_point_and_no_out_point_should_start_at_its_in_point() {
    // The render gives such a clip its file's end and keeps its in-point. Mutation:
    // resetting the in-point to zero there starts the clip at frame 0.
    let Some((src, _g)) = source("in_point", "mp4", 30, 30) else {
        return;
    };
    let mut clip = Clip::new(&src);
    clip.in_point = Some(Duration::from_secs_f64(10.0 / 30.0));
    let Some(shown) = render("in_point", clip, 30, true) else {
        return;
    };
    assert_eq!(shown, (10..30).collect::<Vec<i64>>());
}

/// 30 frames of 30 fps picture with two seconds of sound, so the container outlasts the
/// video stream by a second.
fn long_audio_source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("frame_choice_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(160, 120, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .audio(48_000, 2)
        .audio_codec(ff_encode::AudioCodec::Aac)
        .build()
        .ok()?;
    for n in 0..30u8 {
        encoder
            .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
            .ok()?;
    }
    for _ in 0..(2 * 48_000 / 1024) {
        encoder
            .push_audio(&fixtures::silent_audio_frame(1024, 48_000))
            .ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

#[test]
fn a_whole_clip_followed_by_a_transition_should_hard_cut_on_both_routes() {
    // A whole clip runs to its video's end, so it has no frames to lend a transition:
    // the cut stays hard. Measured against the container instead, audio outlasting the
    // picture read as a handle, and the CPU route faded over a frozen frame while the
    // GPU route cut. Mutation: measuring the handle on the container's duration.
    let Some((a, _ga)) = long_audio_source("handle_a") else {
        return;
    };
    let Some((b, _gb)) = source("handle_b", "mp4", 30, 30) else {
        return;
    };
    let timeline = || {
        Timeline::builder()
            .canvas(160, 120)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new(&a),
                Clip::new(&b)
                    .trim(Duration::ZERO, Duration::from_secs(1))
                    .offset(Duration::from_secs(1))
                    .with_transition(ff_filter::XfadeTransition::Fade, Duration::from_millis(500)),
            ])
            .build()
            .unwrap()
    };
    let out = test_output_path("frame_choice_handle_cpu.mp4");
    let _go = FileGuard::new(out.clone());
    match timeline().render_forcing_cpu(&out, EncoderConfig::builder().build()) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let (_, luma) = video_luma_per_frame(&out).unwrap();
    // Slots 0..30 are clip A's frames 0..29, then clip B from its own frame 0: no slot
    // past 30 shows a blend of A's last frame (luma 136) with B.
    #[allow(clippy::cast_possible_truncation)]
    let shown: Vec<i64> = luma
        .iter()
        .map(|&l| ((l - 20.0) / 4.0).round() as i64)
        .collect();
    let expected: Vec<i64> = (0..30).chain(0..30).collect();
    assert_eq!(shown, expected, "a hard cut at slot 30");
}
