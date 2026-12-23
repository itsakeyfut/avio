//! Replacing a clip's source keeps the edit and renders the new file (#1894).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::TrackKind;
use avio::{Clip, ClipSource, Command, EncoderConfig, Timeline, TimelineError, apply};
use ff_encode::{AudioCodec, VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use fixtures::{
    FileGuard, make_source_file, silent_audio_frame, test_output_path, video_luma_per_frame,
    write_tone_wav, yuv420p_frame,
};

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
    let Some((result, a, _ga)) = render(&replaced, "replaced") else {
        return;
    };
    result.expect("the replaced clip renders");
    let Some((result, b, _gb)) = render(&by_hand, "by_hand") else {
        return;
    };
    result.expect("the clip built with the new file renders");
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

/// A 64x64 file whose picture lasts `video_secs` and whose sound lasts `audio_secs`.
fn uneven_source(tag: &str, video_secs: f64, audio_secs: f64) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("replace_source_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .audio(48_000, 2)
        .audio_codec(AudioCodec::Aac)
        .build()
        .ok()?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frames = (video_secs * 30.0) as usize;
    for _ in 0..frames {
        encoder
            .push_video(&yuv420p_frame(64, 64, 200, 128, 128))
            .ok()?;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let chunks = (audio_secs * 48_000.0 / 1024.0).ceil() as usize;
    for _ in 0..chunks {
        encoder.push_audio(&silent_audio_frame(1024, 48_000)).ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn with_sound(picture: &PathBuf, sound: Clip) -> Timeline {
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(picture).trim(Duration::ZERO, Duration::from_secs(1)),
        ])
        .audio_track(vec![sound])
        .build()
        .unwrap()
}

#[test]
fn a_sound_trim_should_be_measured_against_the_sound_not_the_picture() {
    // The file's picture lasts 1 s and its sound 3 s, so a sound trimmed to 2.5 s
    // fits. Mutation: measuring an audio clip by its video stream refuses it.
    let Some((file, _g)) = uneven_source("long_sound", 1.0, 3.0) else {
        return;
    };
    let t = with_sound(
        &file,
        Clip::new(&file).trim(Duration::ZERO, Duration::from_millis(2500)),
    );
    let Some((result, _, _go)) = render(&t, "long_sound") else {
        return;
    };
    result.expect("a sound trim within the sound renders");
}

#[test]
fn a_sound_trim_past_a_short_sound_should_fail_the_render() {
    // The reverse: a 3 s picture with 1 s of sound, and a sound trimmed to 2.5 s.
    let Some((file, _g)) = uneven_source("short_sound", 3.0, 1.0) else {
        return;
    };
    let t = with_sound(
        &file,
        Clip::new(&file).trim(Duration::ZERO, Duration::from_millis(2500)),
    );
    let Some((result, _, _go)) = render(&t, "short_sound") else {
        return;
    };
    assert!(
        matches!(
            result,
            Err(TimelineError::OutPointPastSourceEnd {
                kind: TrackKind::Audio,
                clip_index: 0,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn a_trim_past_the_end_of_a_sound_file_should_fail_the_render() {
    // A file with no picture is measured through its probed length. Mutation: no
    // fallback for a file the video decoder cannot open lets this play short.
    let Some((picture, _g0)) = source("picture", 30, 120) else {
        return;
    };
    let wav = test_output_path("replace_source_tone.wav");
    let _g1 = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 1.0);
    let t = with_sound(
        &picture,
        Clip::new(&wav).trim(Duration::ZERO, Duration::from_secs(3)),
    );
    let Some((result, _, _go)) = render(&t, "tone") else {
        return;
    };
    assert!(
        matches!(
            result,
            Err(TimelineError::OutPointPastSourceEnd {
                kind: TrackKind::Audio,
                clip_index: 0,
                ..
            })
        ),
        "{result:?}"
    );
}
