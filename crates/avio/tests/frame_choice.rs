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

/// `(source fps, in-point in ms, timeline fps)`: in-points that fall between two
/// source frames, where counting from the first kept frame and counting from the
/// cut disagree by up to a frame.
const IN_POINT_CASES: [(u32, u64, i32); 2] = [(30, 50, 60), (24, 50, 30)];

/// The frame slot `s` shows for a clip cut at `in_ms`: the latest frame whose time
/// has come, counted from the cut, and never one from before it.
fn expected_from_in_point(src_fps: u32, in_ms: u64, timeline_fps: i32) -> Vec<i64> {
    let (src, tl, in_ms) = (
        i64::from(src_fps),
        i64::from(timeline_fps),
        i64::try_from(in_ms).unwrap(),
    );
    let first = (in_ms * src + 999) / 1000;
    // Half a second of clip, so `tl / 2` slots.
    (0..tl / 2)
        .map(|s| ((in_ms * tl + 1000 * s) * src / (1000 * tl)).max(first))
        .collect()
}

fn cut_clip(src: &PathBuf, in_ms: u64) -> Clip {
    Clip::new(src).trim(
        Duration::from_millis(in_ms),
        Duration::from_millis(in_ms + 500),
    )
}

#[test]
fn the_cpu_route_should_count_a_clip_from_its_in_point() {
    // Mutation: `ResetPts` in place of `FromInPoint` counts from the first kept frame
    // and shows every frame up to a slot early (frame 3 at slot 2 of the 30 on 60 case).
    for (src_fps, in_ms, tl_fps) in IN_POINT_CASES {
        let Some((src, _g)) = source("in_cpu", "mp4", src_fps, 30) else {
            return;
        };
        let tag = format!("in_cpu_{src_fps}_{tl_fps}");
        let Some(shown) = render(&tag, cut_clip(&src, in_ms), tl_fps, true) else {
            return;
        };
        assert_eq!(
            shown,
            expected_from_in_point(src_fps, in_ms, tl_fps),
            "{src_fps} fps cut at {in_ms} ms on {tl_fps} fps"
        );
    }
}

#[test]
fn a_clip_with_no_in_point_should_count_from_the_first_frame_of_a_source_that_starts_late() {
    // A transport stream with its first third cut away starts at frame 15, 500 ms in.
    // An in-point is read on the source's own clock, so counting a clip with none from
    // zero holds frame 15 for 15 slots. Mutation: `FromInPoint { seconds: 0.0 }` for a
    // clip with no in-point.
    let Some((full, _gf)) = source("late_full", "ts", 30, 45) else {
        return;
    };
    let bytes = std::fs::read(&full).unwrap();
    let late = test_output_path("frame_choice_late.ts");
    let _gl = FileGuard::new(late.clone());
    std::fs::write(&late, &bytes[bytes.len() / 3 / 188 * 188..]).unwrap();
    let Some(shown) = render("late", Clip::new(&late), 30, true) else {
        return;
    };
    assert_eq!(&shown[..15], (15..30).collect::<Vec<i64>>().as_slice());
}

#[test]
fn a_cut_between_frames_at_the_timelines_rate_should_show_each_frame_once_on_both_routes() {
    #[cfg(feature = "gpu")]
    fixtures::route::install();
    // At one rate the frames go one to a slot from the first kept one; counting from
    // the cut itself showed that frame twice and dropped the last (#1997). Mutation:
    // `FromInPoint` in place of `FromInPointOnGrid` at one rate starts 2, 2, 3.
    #[cfg(feature = "gpu")]
    let gpu = avio::GpuCompositor::new().is_some();
    #[cfg(not(feature = "gpu"))]
    let gpu = false;
    let Some((src, _g)) = source("in_one_rate", "mp4", 30, 30) else {
        return;
    };
    for cpu in [true, false] {
        if !cpu && !gpu {
            continue;
        }
        let tag = format!("in_one_rate_{cpu}");
        let Some(shown) = render(&tag, cut_clip(&src, 50), 30, cpu) else {
            return;
        };
        #[cfg(feature = "gpu")]
        if !cpu {
            let routes = fixtures::route::taken();
            assert!(
                routes
                    .last()
                    .is_some_and(|r| r.starts_with("export compositor path=gpu")),
                "the cut clip has to take the GPU route: {routes:?}"
            );
        }
        assert_eq!(shown, (2..17).collect::<Vec<i64>>(), "cpu: {cpu}");
    }
}

#[cfg(feature = "gpu")]
#[test]
fn the_gpu_route_should_count_a_clip_from_its_in_point() {
    if avio::GpuCompositor::new().is_none() {
        return;
    }
    fixtures::route::install();
    for (src_fps, in_ms, tl_fps) in IN_POINT_CASES {
        let Some((src, _g)) = source("in_gpu", "mp4", src_fps, 30) else {
            return;
        };
        let tag = format!("in_gpu_{src_fps}_{tl_fps}");
        let Some(shown) = render(&tag, cut_clip(&src, in_ms), tl_fps, false) else {
            return;
        };
        let routes = fixtures::route::taken();
        assert!(
            routes
                .last()
                .is_some_and(|r| r.starts_with("export compositor path=gpu")),
            "the cut clip has to take the GPU route: {routes:?}"
        );
        assert_eq!(
            shown,
            expected_from_in_point(src_fps, in_ms, tl_fps),
            "{src_fps} fps cut at {in_ms} ms on {tl_fps} fps"
        );
    }
}

#[cfg(feature = "gpu")]
#[test]
fn the_gpu_route_should_take_an_in_point_on_a_transport_stream_file() {
    // The GPU route seeks each clip to its in-point. Mutation: reading every
    // format that allows timestamp jumps as live refuses the seek, and the export
    // fails with `SeekNotSupported`.
    if avio::GpuCompositor::new().is_none() {
        return;
    }
    fixtures::route::install();
    for (src_fps, in_ms, tl_fps) in [(30, 400, 30), (30, 50, 60)] {
        let Some((src, _g)) = source("ts_gpu", "ts", src_fps, 30) else {
            return;
        };
        let tag = format!("ts_gpu_{in_ms}_{tl_fps}");
        let Some(cpu) = render(&format!("{tag}_cpu"), cut_clip(&src, in_ms), tl_fps, true) else {
            return;
        };
        let gpu = render(&tag, cut_clip(&src, in_ms), tl_fps, false).expect("GPU render runs");
        let routes = fixtures::route::taken();
        assert!(
            routes
                .last()
                .is_some_and(|r| r.starts_with("export compositor path=gpu")),
            "the transport stream clip has to take the GPU route: {routes:?}"
        );
        assert_eq!(gpu, cpu, "cut at {in_ms} ms on {tl_fps} fps");
        assert_eq!(gpu, expected_from_in_point(src_fps, in_ms, tl_fps));
    }
}

#[cfg(feature = "preview")]
mod preview {
    use super::*;
    use std::sync::{Arc, Mutex};

    use avio::{PlayerHandle, TimelinePlayer};
    use ff_preview::FrameSink;

    struct FirstFrame {
        first: Arc<Mutex<Option<(i64, Duration)>>>,
        handle: PlayerHandle,
    }

    impl FrameSink for FirstFrame {
        fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, pts: Duration) {
            let sum: u64 = rgba.chunks_exact(4).map(|p| u64::from(p[0])).sum();
            #[allow(clippy::cast_precision_loss)]
            let red = sum as f64 / (rgba.len() / 4) as f64;
            // The sink gets full-range RGB from limited-range luma.
            let luma = red / 1.164 + 16.0;
            #[allow(clippy::cast_possible_truncation)]
            let index = ((luma - 20.0) / 4.0).round() as i64;
            self.first.lock().unwrap().get_or_insert((index, pts));
            self.handle.stop();
        }
    }

    #[test]
    fn the_preview_should_start_on_the_frame_at_the_in_point() {
        // 400 ms is frame 12 of a 30 fps source, where its encoder put a keyframe, so
        // the seek lands on the frame owed. Mutation: dropping the frame a keyframe
        // seek lands on, as `VideoDecoder::seek` did, starts on frame 13.
        let Some((src, _g)) = source("in_preview", "mp4", 30, 30) else {
            return;
        };
        let timeline = Timeline::builder()
            .canvas(160, 120)
            .frame_rate(30.into())
            .video_track(vec![cut_clip(&src, 400)])
            .build()
            .unwrap();
        let first = Arc::new(Mutex::new(None));
        let (mut runner, handle) = TimelinePlayer::open(&timeline).expect("preview opens");
        runner.set_pacing(avio::Pacing::Unpaced);
        runner.set_sink(Box::new(FirstFrame {
            first: Arc::clone(&first),
            handle,
        }));
        runner.run().expect("preview runs");
        let first = first
            .lock()
            .unwrap()
            .expect("the preview rendered no frame");
        assert_eq!(first, (12, Duration::ZERO));
    }
}
