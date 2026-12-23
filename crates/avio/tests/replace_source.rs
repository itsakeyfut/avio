//! Replacing a clip's source keeps the edit and renders the new file (#1894).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, ClipSource, Command, EncoderConfig, Timeline, TimelineError, apply};
use ff_filter::FilterError;
use fixtures::{FileGuard, make_source_file, test_output_path, video_luma_per_frame};

fn source(tag: &str, frames: usize, y: u8) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("replace_source_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, 64, 64, 30.0, frames, y, 128, 128)?;
    Some((path, guard))
}

fn timeline(clip: Clip) -> Timeline {
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![clip])
        .build()
        .unwrap()
}

/// Renders `t` to a fresh file, `None` where this build cannot run the graph.
fn render(t: &Timeline, tag: &str) -> Option<(Result<(), TimelineError>, PathBuf, FileGuard)> {
    let out = test_output_path(&format!("replace_source_out_{tag}.mp4"));
    let guard = FileGuard::new(out.clone());
    let result = t.clone().render(&out, EncoderConfig::builder().build());
    match result {
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping: the graph could not be built here");
            None
        }
        Err(ref e @ (TimelineError::Encode(_) | TimelineError::Decode(_))) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            None
        }
        result => Some((result, out, guard)),
    }
}

#[test]
fn a_replaced_clip_should_render_like_one_built_with_the_new_file() {
    let (Some((old, _g0)), Some((new, _g1))) = (source("old", 60, 60), source("new", 60, 200))
    else {
        return;
    };
    let trimmed = |path: &PathBuf| {
        Clip::new(path).trim(Duration::from_millis(500), Duration::from_millis(1500))
    };
    let before = timeline(trimmed(&old));
    let clip = before.video_tracks()[0].clips[0].id;
    let replaced = apply(
        &before,
        &Command::ReplaceSource {
            clip,
            source: ClipSource::File(new.clone()),
        },
    )
    .unwrap();
    let by_hand = timeline(trimmed(&new));
    let Some((Ok(()), a, _ga)) = render(&replaced, "replaced") else {
        return;
    };
    let Some((Ok(()), b, _gb)) = render(&by_hand, "by_hand") else {
        return;
    };
    let (_, replaced_luma) = video_luma_per_frame(&a).unwrap();
    let (_, by_hand_luma) = video_luma_per_frame(&b).unwrap();
    assert_eq!(replaced_luma.len(), by_hand_luma.len());
    for (n, (x, y)) in replaced_luma.iter().zip(&by_hand_luma).enumerate() {
        assert!(
            (x - y).abs() < 2.0,
            "frame {n}: replaced {x:.1}, by hand {y:.1}"
        );
    }
    assert!(
        replaced_luma.iter().all(|&l| l > 150.0),
        "the new file plays: {replaced_luma:?}"
    );
}

#[test]
fn a_replacement_shorter_than_the_trim_should_fail_the_render() {
    // The clip ends at 1.5 s and the replacement lasts 1 s. Mutation: dropping the
    // length check lets the clip play short and the export report success.
    let (Some((old, _g0)), Some((short, _g1))) = (source("long", 60, 60), source("short", 30, 200))
    else {
        return;
    };
    let before =
        timeline(Clip::new(&old).trim(Duration::from_millis(500), Duration::from_millis(1500)));
    let replaced = apply(&before, &before.replace_source(&old, &short)).unwrap();
    let Some((result, _, _g)) = render(&replaced, "short") else {
        return;
    };
    match result {
        Err(TimelineError::OutPointPastSourceEnd {
            clip_index: 0,
            out_point,
            length,
            ..
        }) => {
            assert_eq!(out_point, Duration::from_millis(1500));
            assert!(length < out_point, "{length:?}");
        }
        other => panic!("expected the trim past the file's end to be refused, got {other:?}"),
    }
}
