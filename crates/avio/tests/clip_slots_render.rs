//! A clip renders exactly the frames it occupies, on both routes (#1972, ADR-0030).
//!
//! A clip occupies the frames between its rounded start and its rounded end on the
//! timeline. Before this, what a layer delivered was left to the filters, and #1974
//! measured that it disagreed with the canvas in 36 of 54 cells: an extra slot rendered
//! as background, or the canvas cut the clip's last picture frame. These tests render
//! those 54 cells and read the decoded frames, never the length alone (RK-031).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot build;
//! they skip on that reason alone (RK-002).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_filter::FilterError;
use fixtures::{FileGuard, make_source_file, test_output_path, video_luma_per_frame};

const FPS: f64 = 30.0;
const DARK: u8 = 60;
const BRIGHT: u8 = 200;

fn s(v: f64) -> Duration {
    Duration::from_secs_f64(v)
}

/// The frame counts a span of `span` seconds may occupy from `offset`, worked out here
/// rather than read from the code: the frame its end rounds to minus the frame its start
/// does. An end that falls exactly half way between two frames is a tie that nanosecond
/// rounding in `Duration` decides, so either side is accepted there and nowhere else.
#[allow(clippy::cast_possible_truncation)]
fn expected_slots(offset: f64, span: f64) -> Vec<i64> {
    let end = (offset + span) * FPS;
    let start = (offset * FPS).round();
    let slots = |e: f64| (e - start).max(1.0) as i64;
    if (end.fract() - 0.5).abs() < 1e-6 {
        vec![slots(end.floor()), slots(end.ceil())]
    } else {
        vec![slots(end.round())]
    }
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

/// A solid source of `frames` frames at `fps` and luma `y`.
fn source(tag: &str, fps: f64, frames: usize, y: u8) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("slots_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, 160, 120, fps, frames, y, 128, 128)?;
    Some((path, guard))
}

/// Per-frame classification of a render: `'B'` bright (the clip), `'.'` anything else.
fn classify(path: &PathBuf) -> String {
    let (_, luma) = video_luma_per_frame(path).expect("the render has video");
    luma.iter()
        .map(|&y| {
            if y > (f64::from(BRIGHT) + f64::from(DARK)) / 2.0 {
                'B'
            } else {
                '.'
            }
        })
        .collect()
}

/// The test clip at `offset` over a 5 s dark clip, so the dark one keeps the canvas long
/// and the test clip alone decides where the bright frames are.
///
/// The GPU route only takes a track whose clips tile from zero (its decode loop does not
/// honour an offset), so the GPU comparisons pass `offset` 0: a clip placed later sends
/// the whole export to the CPU route, and a comparison of the CPU route with itself
/// passes whatever the GPU route does.
fn cell(dark: &PathBuf, bright: &PathBuf, i: f64, o: f64, speed: f64, offset: f64) -> Timeline {
    Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(dark).trim(Duration::ZERO, s(5.0))])
        .video_track(vec![
            Clip::new(bright)
                .trim(s(i), s(o))
                .offset(s(offset))
                .with_speed(speed),
        ])
        .build()
        .expect("the sources were read back, so the timeline builds")
}

/// The cells #1974 measured: speed × in-point phase × out-point phase × source rate.
fn cells() -> Vec<(f64, f64, f64, f64)> {
    let mut out = Vec::new();
    for rate in [30.0, 25.0] {
        for speed in [0.5, 1.0, 2.0] {
            for pin in [0.0, 0.5, 0.3] {
                for pout in [0.0, 0.5, 0.3] {
                    out.push((rate, speed, (6.0 + pin) / FPS, (24.0 + pout) / FPS));
                }
            }
        }
    }
    out
}

#[test]
fn every_measured_cell_should_render_exactly_its_slots_on_the_cpu_route() {
    let Some((dark, _gd)) = source("dark", 30.0, 150, DARK) else {
        return;
    };
    let mut sources = Vec::new();
    for rate in [30.0, 25.0] {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let Some(src) = source(
            &format!("bright_{rate}"),
            rate,
            (2.0 * rate) as usize,
            BRIGHT,
        ) else {
            return;
        };
        sources.push((rate, src));
    }
    let out = test_output_path("slots_cell_out.mp4");
    let _go = FileGuard::new(out.clone());
    let mut wrong = Vec::new();
    for (rate, speed, i, o) in cells() {
        let bright = &sources.iter().find(|(r, _)| *r == rate).unwrap().1.0;
        if render_or_skip(
            cell(&dark, bright, i, o, speed, 1.0)
                .render_forcing_cpu(&out, EncoderConfig::builder().build()),
        )
        .is_none()
        {
            return;
        }
        let frames = classify(&out);
        let want = expected_slots(1.0, (o - i) / speed);
        // The clip's frames are one contiguous run starting on frame 30, of a length
        // the span allows.
        let got = frames.get(30..).unwrap_or("");
        let run = got.chars().take_while(|&c| c == 'B').count();
        let fits = want.contains(&i64::try_from(run).unwrap());
        if !fits || got[run..].contains('B') || frames[..30].contains('B') {
            wrong.push(format!(
                "{rate} fps, {speed}x, in {:.1} out {:.1}: want {want:?} from 30, got {:?}",
                i * FPS,
                o * FPS,
                frames
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of 54 cells wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn a_cut_between_frames_should_render_the_timeline_length_with_no_background() {
    let Some((a, _ga)) = source("cut_a", 30.0, 30, DARK) else {
        return;
    };
    let Some((b, _gb)) = source("cut_b", 30.0, 30, BRIGHT) else {
        return;
    };
    // 0.75 s of A then 0.75 s of B: 1.5 s, exactly 45 frames, which rendered as 46
    // with the last one black.
    let t = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&a).trim(Duration::ZERO, s(0.75)),
            Clip::new(&b).trim(s(0.25), s(1.0)).offset(s(0.75)),
        ])
        .build()
        .expect("the timeline builds");
    let out = test_output_path("slots_cut_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(t.render_forcing_cpu(&out, EncoderConfig::builder().build())).is_none() {
        return;
    }
    let (_, luma) = video_luma_per_frame(&out).expect("the render has video");
    assert_eq!(luma.len(), 45, "the programme's 1.5 s");
    assert!(
        luma.iter().all(|&y| y > 30.0),
        "no slot is background: {:?}",
        luma.iter().map(|v| *v as u32).collect::<Vec<_>>()
    );
}

#[cfg(feature = "gpu")]
#[test]
fn the_gpu_route_should_render_the_same_frames_for_the_unity_speed_cells() {
    let Some((dark, _gd)) = source("gdark", 30.0, 150, DARK) else {
        return;
    };
    let mut sources = Vec::new();
    for rate in [30.0, 25.0] {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let Some(src) = source(
            &format!("gbright_{rate}"),
            rate,
            (2.0 * rate) as usize,
            BRIGHT,
        ) else {
            return;
        };
        sources.push((rate, src));
    }
    if avio::GpuCompositor::new().is_none() {
        return; // no adapter: the GPU leg is unreachable here
    }
    let (out_cpu, out_gpu) = (
        test_output_path("slots_gpu_cpu.mp4"),
        test_output_path("slots_gpu_gpu.mp4"),
    );
    let (_gc, _gg) = (
        FileGuard::new(out_cpu.clone()),
        FileGuard::new(out_gpu.clone()),
    );
    let mut wrong = Vec::new();
    for (rate, speed, i, o) in cells().into_iter().filter(|c| c.1 == 1.0) {
        let bright = &sources.iter().find(|(r, _)| *r == rate).unwrap().1.0;
        if render_or_skip(
            cell(&dark, bright, i, o, speed, 0.0)
                .render_forcing_cpu(&out_cpu, EncoderConfig::builder().build()),
        )
        .is_none()
        {
            return;
        }
        if render_or_skip(
            cell(&dark, bright, i, o, speed, 0.0)
                .render(&out_gpu, EncoderConfig::builder().build()),
        )
        .is_none()
        {
            return;
        }
        let (cpu, gpu) = (classify(&out_cpu), classify(&out_gpu));
        if cpu != gpu {
            wrong.push(format!(
                "{rate} fps in {:.1} out {:.1}:\n cpu {cpu}\n gpu {gpu}",
                i * FPS,
                o * FPS
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of 18 cells differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// A clip whose source file ends before its last slot holds its last frame. The clip runs
/// to the file's end, from 0.24 s, so the file has fewer frames than the clip's 23 slots:
/// 22 at 30 fps (8..29), 19 at 25 fps (6..24). Rendered with the clip at offset 0, so the
/// GPU comparison below can run the same timeline (see [`cell`]).
fn run_out(tag: &str, rate: f64) -> Option<(PathBuf, FileGuard, PathBuf, FileGuard)> {
    let (dark, gd) = source(&format!("{tag}_dark"), 30.0, 150, DARK)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (bright, gb) = source(&format!("{tag}_bright"), rate, rate as usize, BRIGHT)?;
    Some((dark, gd, bright, gb))
}

/// The expected classification: 23 slots of the clip from frame 0, then the dark clip.
fn held_23(len: usize) -> String {
    format!("{}{}", "B".repeat(23), ".".repeat(len - 23))
}

/// The CPU half needs no GPU, so it runs without the `gpu` feature: this is the black
/// slot #1972 reported, on the route every build has.
#[test]
fn a_source_ending_before_the_last_slot_should_be_held_on_the_cpu_route() {
    for rate in [30.0, 25.0] {
        let Some((dark, _gd, bright, _gb)) = run_out(&format!("cpu{rate}"), rate) else {
            return;
        };
        let out = test_output_path(&format!("slots_hold_cpu_{rate}.mp4"));
        let _go = FileGuard::new(out.clone());
        if render_or_skip(
            cell(&dark, &bright, 0.24, 1.0, 1.0, 0.0)
                .render_forcing_cpu(&out, EncoderConfig::builder().build()),
        )
        .is_none()
        {
            return;
        }
        let cpu = classify(&out);
        assert_eq!(
            cpu,
            held_23(cpu.len()),
            "{rate} fps: the last frame is held into slot 22"
        );
    }
}

/// The GPU reader holds through two branches: decoding one-to-one when the source's rate
/// is the timeline's (30 fps here), and conforming by timestamp when it is not (25 fps).
/// A source that only runs out where its file does is the one case the 54 cells cannot
/// reach on this route, because the reader decodes past the out-point.
#[cfg(feature = "gpu")]
#[test]
fn a_source_ending_before_the_last_slot_should_be_held_on_the_gpu_route_too() {
    if avio::GpuCompositor::new().is_none() {
        return; // no adapter: the GPU leg is unreachable here
    }
    for rate in [30.0, 25.0] {
        let Some((dark, _gd, bright, _gb)) = run_out(&format!("gpu{rate}"), rate) else {
            return;
        };
        let out = test_output_path(&format!("slots_hold_gpu_{rate}.mp4"));
        let _go = FileGuard::new(out.clone());
        if render_or_skip(
            cell(&dark, &bright, 0.24, 1.0, 1.0, 0.0)
                .render(&out, EncoderConfig::builder().build()),
        )
        .is_none()
        {
            return;
        }
        let gpu = classify(&out);
        assert_eq!(
            gpu,
            held_23(gpu.len()),
            "{rate} fps: the GPU route holds it the same way"
        );
    }
}

/// The undercount #1974 found was at 0.5x: the canvas ended before the layer and cut its
/// last picture frames off. The 54-cell test keeps a long dark clip underneath, so the
/// canvas is never the test clip's. Here the clip is alone, so the programme's own length
/// is the one being checked: the lead-in plus the clip's slots, every one of them lit.
#[test]
fn a_retimed_clip_alone_should_end_the_programme_on_its_last_slot() {
    let Some((bright, _gb)) = source("alone_bright", 30.0, 60, BRIGHT) else {
        return;
    };
    let out = test_output_path("slots_alone_out.mp4");
    let _go = FileGuard::new(out.clone());
    for pin in [0.0, 0.5, 0.3] {
        for pout in [0.0, 0.5, 0.3] {
            let (i, o) = ((6.0 + pin) / FPS, (24.0 + pout) / FPS);
            let t = Timeline::builder()
                .canvas(160, 120)
                .frame_rate(30.into())
                .video_track(vec![
                    Clip::new(&bright)
                        .trim(s(i), s(o))
                        .offset(s(1.0))
                        .with_speed(0.5),
                ])
                .build()
                .expect("the timeline builds");
            if render_or_skip(t.render_forcing_cpu(&out, EncoderConfig::builder().build()))
                .is_none()
            {
                return;
            }
            let frames = classify(&out);
            let want = expected_slots(1.0, (o - i) / 0.5);
            let lit = frames
                .len()
                .checked_sub(30)
                .map(|n| i64::try_from(n).unwrap());
            assert!(
                lit.is_some_and(|n| want.contains(&n))
                    && !frames[..30].contains('B')
                    && !frames[30..].contains('.'),
                "in {:.1} out {:.1}: want 30 + {want:?} frames, all lit after 30; got {frames:?}",
                i * FPS,
                o * FPS
            );
        }
    }
}
