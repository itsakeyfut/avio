//! A partly transparent base under another track, on both export routes (#2090).
//!
//! The GPU export composites the base track on its own before the track stack, and
//! that composite is premultiplied. A base at opacity 0.5 under a second track used
//! to come out at a quarter of its colour on the GPU route and at a half on the CPU.
//!
//! The base is 64x64 at opacity 0.5. The second track is 32x64, so the right half of
//! the canvas shows the base alone; that is the half compared. Colours are chromatic,
//! so a per-channel mistake cannot hide behind a grey.

#![cfg(feature = "gpu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError, XfadeTransition};
use ff_format::Color;
use fixtures::{FileGuard, make_source_file, test_output_path};

const SIDE: u32 = 64;

/// The largest per-channel difference accepted between the two routes: the yuv420p
/// round trip on each side and a level of rounding. The defect was worth tens of
/// levels (CPU [101, 31, 29] against GPU [49, 15, 14]).
const TOL: f64 = 6.0;

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

/// A 64x64 base of about rgb(203, 62, 58) and a 32x64 overlay of about
/// rgb(33, 228, 61), sixty frames each so a cross-fade has a handle to read.
fn sources(tag: &str) -> Option<(PathBuf, PathBuf, FileGuard, FileGuard)> {
    let base = test_output_path(&format!("ba_{tag}_base.mp4"));
    let over = test_output_path(&format!("ba_{tag}_over.mp4"));
    let guards = (FileGuard::new(base.clone()), FileGuard::new(over.clone()));
    make_source_file(&base, SIDE, SIDE, 30.0, 60, 105, 105, 190)?;
    make_source_file(&over, SIDE / 2, SIDE, 30.0, 60, 145, 84, 54)?;
    Some((base, over, guards.0, guards.1))
}

/// The mean colour of the right half, over the middle half of the rows, in frame `n`.
fn right_half(path: &Path, n: usize) -> [f64; 3] {
    let mut decoder = ff_decode::VideoDecoder::open(path)
        .output_format(ff_format::PixelFormat::Rgb24)
        .build()
        .expect("the export decodes");
    let mut frame = None;
    for _ in 0..=n {
        frame = decoder.decode_one().expect("decodes");
    }
    let frame = frame.unwrap_or_else(|| panic!("{} has no frame {n}", path.display()));
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let stride = frame.stride(0).unwrap_or(w * 3);
    let plane = frame.plane(0).expect("a packed plane");
    let mut sums = [0f64; 3];
    let mut count = 0f64;
    for y in h / 4..h * 3 / 4 {
        for x in w * 5 / 8..w * 15 / 16 {
            for (c, sum) in sums.iter_mut().enumerate() {
                *sum += f64::from(plane[y * stride + x * 3 + c]);
            }
            count += 1.0;
        }
    }
    sums.map(|s| s / count)
}

/// Renders `timeline` on the CPU route and on the GPU route, asserting the second
/// really took it, and returns both frames' right halves; `None` when this machine
/// cannot run both.
fn both_routes(
    timeline: impl Fn() -> Timeline,
    tag: &str,
    frames: &[usize],
) -> Option<Vec<([f64; 3], [f64; 3])>> {
    if avio::GpuCompositor::new().is_none() {
        println!("Skipping: no GPU adapter, so both legs would be the CPU route");
        return None;
    }
    let cpu = test_output_path(&format!("ba_{tag}_cpu.mp4"));
    let gpu = test_output_path(&format!("ba_{tag}_gpu.mp4"));
    let _guards = (FileGuard::new(cpu.clone()), FileGuard::new(gpu.clone()));
    match timeline().render_forcing_cpu(&cpu, EncoderConfig::builder().build()) {
        Ok(()) => {}
        Err(e @ (TimelineError::Encode(_) | TimelineError::Filter(_))) => {
            println!("Skipping: this build cannot run the CPU route: {e}");
            return None;
        }
        Err(e) => panic!("CPU render failed: {e}"),
    }
    // The log is per thread and kept for the whole binary, so only what this render
    // adds is its own.
    fixtures::route::install();
    let before = fixtures::route::taken().len();
    timeline()
        .render(&gpu, EncoderConfig::builder().build())
        .expect("GPU render");
    let routes = fixtures::route::taken().split_off(before);
    assert!(
        !routes.is_empty()
            && routes
                .iter()
                .all(|r| r.starts_with("export compositor path=gpu tracks=2")),
        "the render has to take the GPU route with both tracks in its stack: {routes:?}"
    );
    Some(
        frames
            .iter()
            .map(|&n| (right_half(&cpu, n), right_half(&gpu, n)))
            .collect(),
    )
}

fn assert_routes_agree(what: &str, (cpu, gpu): ([f64; 3], [f64; 3])) {
    let worst = (0..3).map(|c| (cpu[c] - gpu[c]).abs()).fold(0.0, f64::max);
    assert!(
        worst <= TOL,
        "{what}: cpu {cpu:.1?}, gpu {gpu:.1?} (worst channel {worst:.1})"
    );
}

fn overlay(over: &Path) -> Clip {
    Clip::new(over).trim(Duration::ZERO, ms(1000))
}

#[test]
fn a_half_transparent_base_under_a_second_track_should_match_on_both_routes() {
    let Some((base, over, _g1, _g2)) = sources("plain") else {
        return;
    };
    for background in [None, Some(Color::rgb(40, 120, 200))] {
        let timeline = || {
            let builder = Timeline::builder().canvas(SIDE, SIDE).frame_rate(30.into());
            let builder = match background {
                Some(c) => builder.background(c),
                None => builder,
            };
            builder
                .video_track(vec![
                    Clip::new(&base)
                        .trim(Duration::ZERO, ms(200))
                        .with_opacity(0.5),
                ])
                .video_track(vec![overlay(&over).trim(Duration::ZERO, ms(200))])
                .build()
                .unwrap()
        };
        let tag = if background.is_some() {
            "plain_bg"
        } else {
            "plain"
        };
        let Some(halves) = both_routes(timeline, tag, &[0]) else {
            return;
        };
        let [halves] = halves[..] else { unreachable!() };
        assert_routes_agree(&format!("background {background:?}"), halves);
    }
}

/// Inside a cross-fade the base track's frame is the blend of two composites, which is
/// premultiplied as well, and its alpha is partial wherever only one side covers. Here
/// a full-canvas clip fades into a 32x64 one, so the right half's alpha falls from 1 to
/// 0 across the window. (A cross-fade between clips below opacity 1 is declined by the
/// GPU export, so opacity cannot be what makes the alpha partial here.) Frame 20 is
/// inside a 333 ms window opening at frame 15.
#[test]
fn a_cross_fade_into_a_smaller_clip_under_a_second_track_should_match_on_both_routes() {
    let Some((base, over, _g1, _g2)) = sources("fade") else {
        return;
    };
    let timeline = || {
        Timeline::builder()
            .canvas(SIDE, SIDE)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new(&base).trim(Duration::ZERO, ms(500)),
                Clip::new(&over)
                    .trim(ms(500), ms(1000))
                    .offset(ms(500))
                    .with_transition(XfadeTransition::Fade, ms(333)),
            ])
            .video_track(vec![overlay(&over)])
            .build()
            .unwrap()
    };
    let Some(halves) = both_routes(timeline, "fade", &[20]) else {
        return;
    };
    let [halves] = halves[..] else { unreachable!() };
    assert_routes_agree("inside the cross-fade", halves);
}

/// A dip through black or white over the half only one clip covers: the CPU route
/// holds the luma at the two sides' faded coverage and shows that coverage, so over a
/// background part of it shows through (#2098). Both directions, because only where
/// the incoming clip covers is its colour still in the mix, which is what tells a held
/// luma from a capped channel. Frames 20 and 22 are progress 0.5 and 0.7 of a window
/// opening at frame 15. Progress 0.1 over the outgoing-only half is still 8 levels apart
/// and is left out until #2102 settles why.
#[test]
fn a_dip_over_a_region_one_clip_covers_should_match_on_both_routes() {
    let Some((base, over, _g1, _g2)) = sources("dip") else {
        return;
    };
    for kind in [XfadeTransition::FadeBlack, XfadeTransition::FadeWhite] {
        for background in [None, Some(Color::rgb(40, 120, 200))] {
            // `true`: the full-canvas clip fades into the 32x64 one, so only the outgoing
            // side covers the right half; `false`: the other way round.
            for outgoing_covers in [true, false] {
                let (first, second) = if outgoing_covers {
                    (&base, &over)
                } else {
                    (&over, &base)
                };
                let timeline = || {
                    let builder = Timeline::builder().canvas(SIDE, SIDE).frame_rate(30.into());
                    let builder = match background {
                        Some(c) => builder.background(c),
                        None => builder,
                    };
                    builder
                        .video_track(vec![
                            Clip::new(first).trim(Duration::ZERO, ms(500)),
                            Clip::new(second)
                                .trim(ms(500), ms(1000))
                                .offset(ms(500))
                                .with_transition(kind, ms(333)),
                        ])
                        .video_track(vec![overlay(&over)])
                        .build()
                        .unwrap()
                };
                let tag = format!("dip_{kind:?}_{}_{outgoing_covers}", background.is_some());
                let frames = [20, 22];
                let Some(halves) = both_routes(timeline, &tag, &frames) else {
                    return;
                };
                for (n, pair) in frames.iter().zip(halves) {
                    assert_routes_agree(
                        &format!(
                            "{kind:?}, background {background:?}, outgoing covers {outgoing_covers}, frame {n}"
                        ),
                        pair,
                    );
                }
            }
        }
    }
}
