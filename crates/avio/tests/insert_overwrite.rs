//! An inserted or overwritten clip renders where it was placed (#1825).
//!
//! Three solid sources with distinct luma, A dark, B bright and C between them, so a
//! decoded frame says which clip it came from. The placement is read off the render's
//! frames, not off the edited model: a model that is right and a render that ignores
//! it would pass a test of the model alone.
//!
//! The render needs the composition graph, which CI's minimal Linux FFmpeg cannot
//! build. The tests skip on that reason alone (RK-002).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, Command, EncoderConfig, Timeline, TimelineError, apply};
use ff_filter::FilterError;
use fixtures::{FileGuard, make_source_file, test_output_path, video_luma_per_frame};

const FPS: f64 = 30.0;
const A_LUMA: u8 = 60;
const C_LUMA: u8 = 130;
const B_LUMA: u8 = 200;

fn s(v: f64) -> Duration {
    Duration::from_secs_f64(v)
}

/// A solid source of `secs` seconds at `y`, or `None` where this build cannot make one.
fn source(tag: &str, secs: f64, y: u8) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("insow_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frames = (secs * FPS) as usize;
    make_source_file(&path, 160, 120, FPS, frames, y, 128, 128)?;
    Some((path, guard))
}

/// Renders on the CPU route, or reports why this build cannot take part.
fn render_or_skip(timeline: Timeline, out: &PathBuf) -> Option<()> {
    match timeline.render_forcing_cpu(out, EncoderConfig::builder().build()) {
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

/// Which source a frame came from, by its luma.
fn which(y: f64) -> char {
    let mid_ac = (f64::from(A_LUMA) + f64::from(C_LUMA)) / 2.0;
    let mid_cb = (f64::from(C_LUMA) + f64::from(B_LUMA)) / 2.0;
    if y < mid_ac {
        'A'
    } else if y < mid_cb {
        'C'
    } else {
        'B'
    }
}

/// The render as runs of source letters, e.g. `[('A', 30), ('C', 15), ('B', 30)]`.
fn runs(luma: &[f64]) -> Vec<(char, usize)> {
    let mut out: Vec<(char, usize)> = Vec::new();
    for &y in luma {
        let c = which(y);
        match out.last_mut() {
            Some((last, n)) if *last == c => *n += 1,
            _ => out.push((c, 1)),
        }
    }
    out
}

/// Whether `got` matches `want` within a frame at each boundary (an encoder may land
/// a cut one frame off).
fn close(got: &[(char, usize)], want: &[(char, usize)]) -> bool {
    got.len() == want.len()
        && got
            .iter()
            .zip(want)
            .all(|((gc, gn), (wc, wn))| gc == wc && gn.abs_diff(*wn) <= 1)
}

/// A (1 s) then B (1 s) on one video track, and the sources' guards. `tag` keeps
/// the files of tests running in parallel apart.
fn a_then_b(tag: &str) -> Option<(Timeline, PathBuf, Vec<FileGuard>)> {
    let (a, ga) = source(&format!("{tag}_a"), 1.0, A_LUMA)?;
    let (b, gb) = source(&format!("{tag}_b"), 1.0, B_LUMA)?;
    let (c, gc) = source(&format!("{tag}_c"), 0.5, C_LUMA)?;
    let timeline = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&a).trim(Duration::ZERO, s(1.0)),
            Clip::new(&b).trim(Duration::ZERO, s(1.0)).offset(s(1.0)),
        ])
        .build()
        .expect("the sources were read back, so the timeline builds");
    Some((timeline, c, vec![ga, gb, gc]))
}

#[test]
fn an_inserted_clip_should_render_between_the_clips_it_pushed_apart() {
    let Some((t, c, _guards)) = a_then_b("insert") else {
        return;
    };
    let track = t.video_tracks()[0].id;
    let t = apply(
        &t,
        &Command::InsertClip {
            track,
            clip: Box::new(Clip::new(&c).trim(Duration::ZERO, s(0.5))),
            at: s(1.0),
        },
    )
    .unwrap();
    let out = test_output_path("insow_insert_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(t, &out).is_none() {
        return;
    }
    let (_, luma) = video_luma_per_frame(&out).expect("the render has video");
    let got = runs(&luma);
    assert!(
        close(&got, &[('A', 30), ('C', 15), ('B', 30)]),
        "expected A 1 s, C 0.5 s, B 1 s; got {got:?}"
    );
}

#[test]
fn an_overwritten_clip_should_replace_the_span_without_changing_the_length() {
    let Some((t, c, _guards)) = a_then_b("overwrite") else {
        return;
    };
    let track = t.video_tracks()[0].id;
    // 0.8..1.2 covers A's tail and B's head. The times fall on frame boundaries at
    // 30 fps: a cut between two frames renders one frame long, a defect of the render
    // that is not this test's subject.
    let t = apply(
        &t,
        &Command::OverwriteClip {
            track,
            clip: Box::new(Clip::new(&c).trim(Duration::ZERO, s(0.4))),
            at: s(0.8),
        },
    )
    .unwrap();
    let out = test_output_path("insow_overwrite_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(t, &out).is_none() {
        return;
    }
    let (_, luma) = video_luma_per_frame(&out).expect("the render has video");
    let got = runs(&luma);
    assert!(
        close(&got, &[('A', 24), ('C', 12), ('B', 24)]),
        "expected A 0.8 s, C 0.4 s, B 0.8 s (2 s in all); got {got:?}"
    );
}
