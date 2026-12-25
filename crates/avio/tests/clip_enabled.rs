//! A disabled clip contributes nothing and moves nothing (#1878).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::cast_precision_loss)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError, XfadeTransition};
use fixtures::{
    FileGuard, make_source_file, measure_audio, test_output_path, video_luma_per_frame,
    write_tone_wav,
};

const BRIGHT: u8 = 200;
const GREY: u8 = 120;
const FPS: f64 = 30.0;

fn secs(v: f64) -> Duration {
    Duration::from_secs_f64(v)
}

/// A two-second solid source at `y`, so a clip trimmed to its first second has
/// the handle a transition out of it needs.
fn source(tag: &str, y: u8) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("clip_enabled_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, 160, 120, FPS, 60, y, 128, 128)?;
    Some((path, guard))
}

/// A bright second, then a grey one, the grey clip enabled or not.
fn timeline(bright: &PathBuf, grey: &PathBuf, grey_enabled: bool) -> Timeline {
    let mut second = Clip::new(grey).trim(secs(0.0), secs(1.0)).offset(secs(1.0));
    second.enabled = grey_enabled;
    Timeline::builder()
        .video_track(vec![Clip::new(bright).trim(secs(0.0), secs(1.0)), second])
        .build()
        .unwrap()
}

/// Per-frame luma of a render, or `None` where this build cannot run it.
fn rendered(t: Timeline, tag: &str, cpu: bool) -> Option<Vec<f64>> {
    let out = test_output_path(&format!("clip_enabled_out_{tag}_{cpu}.mp4"));
    let _g = FileGuard::new(out.clone());
    let config = EncoderConfig::builder().build();
    let result = if cpu {
        t.render_forcing_cpu(&out, config)
    } else {
        t.render(&out, config)
    };
    match result {
        Ok(()) => {}
        Err(
            ref
            e @ (TimelineError::Encode(_) | TimelineError::Decode(_) | TimelineError::Filter(_)),
        ) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            return None;
        }
        Err(e) => panic!("render failed: {e}"),
    }
    video_luma_per_frame(&out).map(|(_, luma)| luma)
}

fn assert_disabled_render(cpu: bool) {
    // The CPU and GPU tests run this in parallel, so each writes its own sources:
    // with shared names, the first to finish deleted the files the other still read.
    let route = if cpu { "cpu" } else { "gpu" };
    let (Some((bright, _gb)), Some((grey, _gg))) = (
        source(&format!("bright_{route}"), BRIGHT),
        source(&format!("grey_{route}"), GREY),
    ) else {
        return;
    };
    let Some(enabled) = rendered(timeline(&bright, &grey, true), "on", cpu) else {
        return;
    };
    let Some(disabled) = rendered(timeline(&bright, &grey, false), "off", cpu) else {
        return;
    };
    // Mutation: dropping the clip before the length is resolved shortens the
    // programme to its first second.
    assert_eq!(
        disabled.len(),
        enabled.len(),
        "cpu: {cpu}: the length is unchanged"
    );
    for (i, (on, off)) in enabled.iter().zip(&disabled).enumerate() {
        if (i as f64) < FPS - 1.0 {
            // The frames before the disabled clip are unchanged.
            assert!(
                (on - off).abs() < 2.0,
                "cpu: {cpu}: frame {i}: {on} vs {off}"
            );
        } else if (i as f64) > FPS {
            // Mutation: ignoring the flag shows the grey clip here.
            assert!(
                (on - f64::from(GREY)).abs() < 8.0,
                "cpu: {cpu}: frame {i} enabled: {on}"
            );
            assert!(*off < 40.0, "cpu: {cpu}: frame {i} disabled shows {off}");
        }
    }
    // Re-enabled, the render is the original one.
    let again = rendered(timeline(&bright, &grey, true), "again", cpu).unwrap();
    assert_eq!(again.len(), enabled.len());
    for (a, b) in again.iter().zip(&enabled) {
        assert!((a - b).abs() < 1.0, "cpu: {cpu}: {a} vs {b}");
    }
}

#[test]
fn a_disabled_clip_should_show_nothing_and_keep_its_place_on_the_cpu_route() {
    assert_disabled_render(true);
}

#[cfg(feature = "gpu")]
#[test]
fn a_disabled_clip_should_show_nothing_and_keep_its_place_on_the_gpu_route() {
    if avio::GpuCompositor::new().is_none() {
        return; // no adapter: the GPU leg is unreachable here
    }
    fixtures::route::install();
    assert_disabled_render(false);
    let routes = fixtures::route::taken();
    assert!(
        !routes.is_empty()
            && routes
                .iter()
                .all(|r| r.starts_with("export compositor path=gpu")),
        "every render has to take the GPU route: {routes:?}"
    );
}

#[test]
fn a_disabled_audio_clip_should_be_silent() {
    // Mutation: ignoring the flag on the audio path keeps the tone.
    let (Some((bright, _gb)), Some((grey, _gg))) =
        (source("abright", BRIGHT), source("agrey", GREY))
    else {
        return;
    };
    let tone = test_output_path("clip_enabled_tone.wav");
    let _gt = FileGuard::new(tone.clone());
    write_tone_wav(&tone, 48_000, 2, 16, 2.0);
    for enabled in [true, false] {
        let mut sound = Clip::new(&tone).trim(secs(0.0), secs(2.0));
        sound.enabled = enabled;
        let t = Timeline::builder()
            .video_track(vec![
                Clip::new(&bright).trim(secs(0.0), secs(1.0)),
                Clip::new(&grey)
                    .trim(secs(0.0), secs(1.0))
                    .offset(secs(1.0)),
            ])
            .audio_track(vec![sound])
            .build()
            .unwrap();
        let out = test_output_path(&format!("clip_enabled_audio_{enabled}.mp4"));
        let _g = FileGuard::new(out.clone());
        match t.render_forcing_cpu(&out, EncoderConfig::builder().build()) {
            Ok(()) => {}
            Err(
                ref e @ (TimelineError::Encode(_)
                | TimelineError::Decode(_)
                | TimelineError::Filter(_)),
            ) => {
                println!("Skipping: this build cannot run the pipeline: {e}");
                return;
            }
            Err(e) => panic!("render failed: {e}"),
        }
        let Some((peak, _, _)) = measure_audio(&out) else {
            println!("Skipping: this build cannot decode the render's sound");
            return;
        };
        if enabled {
            assert!(peak > 0.1, "the enabled tone plays: {peak}");
        } else {
            assert!(peak < 0.01, "the disabled tone is silent: {peak}");
        }
    }
}

/// Bright, then grey, then bright again entering on a fade, a second each, the
/// grey clip enabled or not.
fn with_a_later_transition(bright: &PathBuf, grey: &PathBuf, grey_enabled: bool) -> Timeline {
    let mut second = Clip::new(grey).trim(secs(0.0), secs(1.0)).offset(secs(1.0));
    second.enabled = grey_enabled;
    let third = Clip::new(bright)
        .trim(secs(0.0), secs(1.0))
        .offset(secs(2.0))
        .with_transition(XfadeTransition::Fade, secs(0.3));
    Timeline::builder()
        .video_track(vec![
            Clip::new(bright).trim(secs(0.0), secs(1.0)),
            second,
            third,
        ])
        .build()
        .unwrap()
}

#[test]
fn a_disabled_clip_joined_by_a_transition_should_be_refused() {
    // Inside the base track's transition chain a clip's opacity does not apply, so
    // the clip cannot be turned off yet (#2024). Mutation: rendering it anyway showed
    // the clip, or, removed, moved the third clip into its slot.
    let (Some((bright, _gb)), Some((grey, _gg))) =
        (source("tbright", BRIGHT), source("tgrey", GREY))
    else {
        return;
    };
    let out = test_output_path("clip_enabled_out_transition.mp4");
    let _g = FileGuard::new(out.clone());
    let result = with_a_later_transition(&bright, &grey, false)
        .render_forcing_cpu(&out, EncoderConfig::builder().build());
    assert!(
        matches!(
            result,
            Err(TimelineError::DisabledClipInTransition { clip_index: 1, .. })
        ),
        "{result:?}"
    );
}

#[test]
fn a_timeline_whose_clips_are_all_disabled_should_render_its_length_in_black() {
    // Mutation: removing every clip left the composition with no layers, and the
    // render failed.
    let Some((grey, _gg)) = source("only", GREY) else {
        return;
    };
    let build = |enabled| {
        let mut clip = Clip::new(&grey).trim(secs(0.0), secs(1.0));
        clip.enabled = enabled;
        Timeline::builder().video_track(vec![clip]).build().unwrap()
    };
    let Some(on) = rendered(build(true), "only_on", true) else {
        return;
    };
    let off = rendered(build(false), "only_off", true).expect("the disabled timeline renders");
    assert_eq!(off.len(), on.len());
    assert!(off.iter().all(|v| *v < 40.0), "{off:?}");
}
