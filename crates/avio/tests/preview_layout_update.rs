//! A live layout update that changes the structure of the scene is refused, and the
//! host is told; one that changes only timing still applies (#2021).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avio::{Clip, Command, Pacing, PlayerEvent, Timeline, TimelinePlayer, apply};
use fixtures::{FileGuard, make_source_file, test_output_path};

fn source(tag: &str, y: u8) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("layout_update_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, 64, 64, 30.0, 30, y, 128, 128)?;
    Some((path, guard))
}

/// A base and two overlay tracks, each one clip.
fn timeline(base: &PathBuf, a: &PathBuf, b: &PathBuf) -> Timeline {
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(base)])
        .video_track(vec![Clip::new(a).with_position(0.0, 0.0)])
        .video_track(vec![Clip::new(b).with_position(32.0, 32.0)])
        .build()
        .unwrap()
}

/// Opens `before`, sends `after` as a live update, plays a few frames, and returns
/// whether the player reported the update refused. `None` where the preview cannot
/// run here.
fn rejected(before: &Timeline, after: &Timeline) -> Option<bool> {
    let (mut runner, handle) = match TimelinePlayer::open_forcing_cpu(before) {
        Ok(opened) => opened,
        Err(e) => {
            println!("Skipping: the preview cannot run here: {e}");
            return None;
        }
    };
    runner.set_pacing(Pacing::Unpaced);
    handle.update_scene(after.to_scene());
    let stopper = handle.clone();
    let worker = std::thread::spawn(move || runner.run());
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut refused = false;
    while Instant::now() < deadline {
        match handle.poll_event() {
            Some(PlayerEvent::LayoutRejected { .. }) => refused = true,
            Some(PlayerEvent::Eof) => break,
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    stopper.stop();
    let _ = worker.join();
    Some(refused)
}

#[test]
fn a_structural_update_should_be_refused_and_reported() {
    // Mutation: matching overlay layers by position without comparing their sources
    // applies the swap as each layer taking the other's timing, and reports nothing.
    let (Some((base, _g0)), Some((a, _g1)), Some((b, _g2))) =
        (source("base", 60), source("a", 140), source("b", 220))
    else {
        return;
    };
    let before = timeline(&base, &a, &b);
    let ids: Vec<_> = before.video_tracks().iter().map(|t| t.id).collect();
    let swapped = apply(
        &before,
        &Command::MoveTrack {
            track: ids[2],
            index: 1,
        },
    )
    .unwrap();
    let muted = apply(
        &before,
        &Command::SetTrackMute {
            track: ids[1],
            mute: true,
        },
    )
    .unwrap();
    for (label, after) in [("swapped", swapped), ("muted", muted)] {
        let Some(refused) = rejected(&before, &after) else {
            return;
        };
        assert!(refused, "{label}: the update must be refused and reported");
    }
}

#[test]
fn a_timing_update_should_still_apply() {
    // Mutation: refusing every update reports this one as well.
    let (Some((base, _g0)), Some((a, _g1)), Some((b, _g2))) =
        (source("tbase", 60), source("ta", 140), source("tb", 220))
    else {
        return;
    };
    let before = timeline(&base, &a, &b);
    let mut later = before.clone();
    let clip = later.video_tracks()[1].clips[0].id;
    later = apply(
        &later,
        &Command::MoveClip {
            clip,
            offset: Duration::from_millis(100),
        },
    )
    .unwrap();
    let Some(refused) = rejected(&before, &later) else {
        return;
    };
    assert!(!refused, "a change of timing applies in place");
}

#[test]
fn an_update_should_apply_when_an_overlay_track_was_off_at_open() {
    // An overlay track muted at open holds no placements and no layer. Mutation:
    // comparing the update's overlay tracks with the layers alone counts that track
    // and refuses every update, an unchanged one included.
    let (Some((base, _g0)), Some((a, _g1)), Some((b, _g2))) =
        (source("obase", 60), source("oa", 140), source("ob", 220))
    else {
        return;
    };
    let full = timeline(&base, &a, &b);
    let ids: Vec<_> = full.video_tracks().iter().map(|t| t.id).collect();
    let before = apply(
        &full,
        &Command::SetTrackMute {
            track: ids[1],
            mute: true,
        },
    )
    .unwrap();
    let clip = before.video_tracks()[2].clips[0].id;
    let later = apply(
        &before,
        &Command::MoveClip {
            clip,
            offset: Duration::from_millis(100),
        },
    )
    .unwrap();
    for (label, after) in [("unchanged", before.clone()), ("timing", later)] {
        let Some(refused) = rejected(&before, &after) else {
            return;
        };
        assert!(!refused, "{label}: the update applies");
    }
}

#[test]
fn an_audio_track_reorder_or_mute_should_be_refused() {
    // Mutation: leaving the audio tracks out of the compared layout applies a swap as
    // each track taking the other's timing.
    let (Some((base, _g0)), Some((a, _g1)), Some((b, _g2))) =
        (source("abase", 60), source("aa", 140), source("ab", 220))
    else {
        return;
    };
    let before = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&base)])
        .audio_track(vec![Clip::new(&a)])
        .audio_track(vec![Clip::new(&b)])
        .build()
        .unwrap();
    let ids: Vec<_> = before.audio_tracks().iter().map(|t| t.id).collect();
    let swapped = apply(
        &before,
        &Command::MoveTrack {
            track: ids[1],
            index: 0,
        },
    )
    .unwrap();
    let muted = apply(
        &before,
        &Command::SetTrackMute {
            track: ids[0],
            mute: true,
        },
    )
    .unwrap();
    for (label, after) in [("swapped", swapped), ("muted", muted)] {
        let Some(refused) = rejected(&before, &after) else {
            return;
        };
        assert!(refused, "{label}: the update must be refused and reported");
    }
}

#[test]
fn swapping_overlays_of_one_file_should_be_refused() {
    // Both overlays play the same file at different positions. Mutation: comparing
    // only sources lets the swap through, and each layer keeps the other's position.
    let (Some((base, _g0)), Some((a, _g1))) = (source("sbase", 60), source("sa", 140)) else {
        return;
    };
    let before = timeline(&base, &a, &a);
    let ids: Vec<_> = before.video_tracks().iter().map(|t| t.id).collect();
    let swapped = apply(
        &before,
        &Command::MoveTrack {
            track: ids[2],
            index: 1,
        },
    )
    .unwrap();
    let Some(refused) = rejected(&before, &swapped) else {
        return;
    };
    assert!(refused, "the swap must be refused and reported");
}
