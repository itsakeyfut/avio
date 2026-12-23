//! A render that wrote nothing usable is an error, on both routes (#1918).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use fixtures::{FileGuard, make_source_file, test_output_path, write_silence_wav, write_tone_wav};

fn secs(v: f64) -> Duration {
    Duration::from_secs_f64(v)
}

/// A picture, and a sound whose file holds no samples, so the audio graph yields
/// none. A trim past the end of a file with sound is refused before the render
/// starts (#1894), so the file is empty rather than short.
fn soundless(video: &std::path::Path, wav: &std::path::Path) -> Timeline {
    Timeline::builder()
        .video_track(vec![Clip::new(video).trim(secs(0.0), secs(1.0))])
        .audio_track(vec![Clip::new(wav).trim(secs(5.0), secs(6.0))])
        .build()
        .unwrap()
}

/// A WAV file that holds no samples.
fn empty_wav(tag: &str) -> (std::path::PathBuf, FileGuard) {
    let wav = test_output_path(&format!("render_empty_output_{tag}_empty.wav"));
    let guard = FileGuard::new(wav.clone());
    write_silence_wav(&wav, 48_000, 0.0);
    (wav, guard)
}

fn render(t: Timeline, tag: &str, cpu: bool) -> Result<(), TimelineError> {
    let out = test_output_path(&format!("render_empty_output_{tag}_{cpu}.mp4"));
    let _g = FileGuard::new(out.clone());
    let config = EncoderConfig::builder().build();
    if cpu {
        t.render_forcing_cpu(&out, config)
    } else {
        t.render(&out, config)
    }
}

fn sources(tag: &str) -> Option<[(std::path::PathBuf, FileGuard); 2]> {
    let video = test_output_path(&format!("render_empty_output_{tag}.mp4"));
    let gv = FileGuard::new(video.clone());
    make_source_file(&video, 64, 64, 25.0, 25, 128, 128, 128)?;
    let wav = test_output_path(&format!("render_empty_output_{tag}.wav"));
    let gw = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 1.0);
    Some([(video, gv), (wav, gw)])
}

#[test]
fn a_render_whose_sound_produced_nothing_should_fail_on_the_cpu_route() {
    // Mutation: removing the check writes a file with an empty audio stream and
    // returns Ok.
    let Some([(video, _gv), _]) = sources("cpu") else {
        return;
    };
    let (wav, _gw) = empty_wav("cpu");
    match render(soundless(&video, &wav), "soundless", true) {
        Err(TimelineError::EmptyOutput {
            audio_samples: 0,
            video_frames,
            ..
        }) => {
            assert!(video_frames > 0);
        }
        other => panic!("expected EmptyOutput, got {other:?}"),
    }
}

#[cfg(feature = "gpu")]
#[test]
fn a_render_whose_sound_produced_nothing_should_fail_on_the_gpu_route() {
    if avio::GpuCompositor::new().is_none() {
        return; // no adapter: the GPU leg is unreachable here
    }
    fixtures::route::install();
    let Some([(video, _gv), _]) = sources("gpu") else {
        return;
    };
    let (wav, _gw) = empty_wav("gpu");
    let result = render(soundless(&video, &wav), "soundless", false);
    let routes = fixtures::route::taken();
    assert!(
        routes
            .last()
            .is_some_and(|r| r.starts_with("export compositor path=gpu")),
        "the picture has to take the GPU route: {routes:?}"
    );
    assert!(
        matches!(
            result,
            Err(TimelineError::EmptyOutput {
                audio_samples: 0,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn a_timeline_whose_tracks_hold_no_clips_should_be_refused() {
    let t = Timeline::builder()
        .video_track(vec![])
        .audio_track(vec![])
        .build()
        .unwrap();
    assert!(
        matches!(
            render(t, "empty", true),
            Err(TimelineError::EmptyOutput {
                video_frames: 0,
                audio_samples: 0,
                ..
            })
        ),
        "an empty timeline is refused, not written as an empty file"
    );
}

#[test]
fn an_audio_only_timeline_should_still_render() {
    let Some([(_video, _gv), (wav, _gw)]) = sources("audio_only") else {
        return;
    };
    let t = Timeline::builder()
        .audio_track(vec![Clip::new(&wav)])
        .build()
        .unwrap();
    render(t, "audio_only", true).expect("an audio-only timeline renders");
}

#[test]
fn a_sound_shorter_than_a_codec_frame_should_still_render() {
    // 10 ms is 480 samples, under AAC's 1024-sample frame, so they wait in the
    // encoder's FIFO until `finish`. Mutation: counting what was encoded rather
    // than what was accepted refuses this render as soundless.
    let Some([(video, _gv), (wav, _gw)]) = sources("short") else {
        return;
    };
    let t = Timeline::builder()
        .video_track(vec![Clip::new(&video).trim(secs(0.0), secs(0.4))])
        .audio_track(vec![Clip::new(&wav).trim(secs(0.0), secs(0.01))])
        .build()
        .unwrap();
    render(t, "short", true).expect("a short sound renders");
}
