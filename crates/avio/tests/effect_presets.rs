//! A captured preset renders on another clip as it did on the first (#1886).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{
    Clip, ClipEffect, Command, EffectKind, EffectPreset, EncoderConfig, Param, Timeline,
    TimelineError, apply,
};
use ff_filter::{AnimationTrack, Easing, FilterError, Keyframe};
use fixtures::{FileGuard, make_source_file, test_output_path, video_luma_per_frame};

fn secs(v: f64) -> Duration {
    Duration::from_secs_f64(v)
}

fn timeline(clip: Clip) -> Timeline {
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![clip])
        .build()
        .unwrap()
}

/// Per-frame luma of `t`'s CPU export, `None` where this build cannot build the graph.
fn luma(t: &Timeline, tag: &str) -> Option<Vec<f64>> {
    let out = test_output_path(&format!("effect_presets_{tag}.mp4"));
    let _g = FileGuard::new(out.clone());
    match t
        .clone()
        .render_forcing_cpu(&out, EncoderConfig::builder().build())
    {
        Ok(()) => Some(video_luma_per_frame(&out).unwrap().1),
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping {tag}: the graph could not be built here");
            None
        }
        Err(e) => panic!("{tag}: render failed: {e}"),
    }
}

#[test]
fn a_preset_should_render_on_another_clip_as_on_the_first() {
    // The first clip brightens over its first half second; the second clip, placed
    // half a second later, gets the same ramp from its own start. Mutation: keyframes
    // left on the first clip's clock play the ramp before the second clip appears.
    let src: PathBuf = test_output_path("effect_presets_src.mp4");
    let _gs = FileGuard::new(src.clone());
    if make_source_file(&src, 64, 64, 30.0, 60, 80, 128, 128).is_none() {
        return;
    }
    let ramp = AnimationTrack::new()
        .push(Keyframe::new(secs(0.0), 0.0, Easing::Linear))
        .push(Keyframe::new(secs(0.5), 0.4, Easing::Linear));
    let mut first = Clip::new(&src).trim(Duration::ZERO, secs(1.0));
    first
        .effects
        .push(ClipEffect::new(EffectKind::ColorCorrect {
            brightness: Param::Animated(ramp),
            contrast: Param::Const(1.0),
            saturation: Param::Const(1.0),
            temperature: Param::Const(6500.0),
            tint: Param::Const(0.0),
        }));
    let preset = EffectPreset::from_clip("ramp", &first);
    let second = timeline(
        Clip::new(&src)
            .trim(Duration::ZERO, secs(1.0))
            .offset(secs(0.5)),
    );
    let clip = second.video_tracks()[0].clips[0].id;
    let second = apply(
        &second,
        &Command::ApplyPreset {
            clip,
            preset: Box::new(preset),
        },
    )
    .unwrap();
    let (Some(a), Some(b)) = (luma(&timeline(first), "first"), luma(&second, "second")) else {
        return;
    };
    assert!(
        a[20] > a[0] + 20.0,
        "the ramp brightens the first clip: {a:?}"
    );
    for n in 0..30 {
        assert!(
            (a[n] - b[n + 15]).abs() < 2.0,
            "frame {n} of the clip: first {:.1}, second {:.1}",
            a[n],
            b[n + 15]
        );
    }
}
