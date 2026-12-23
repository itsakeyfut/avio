//! A zero-length clip plays nothing, and a trim that runs backwards is refused,
//! on both export routes (#1995).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; the source helper skips where the source cannot be written or decoded, and
//! the bounded wait below holds either way.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError, Track};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use fixtures::{FileGuard, test_output_path, video_luma_per_frame, yuv420p_frame};

fn source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("zero_length_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(160, 120, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .build()
        .ok()?;
    for n in 0..30u8 {
        encoder
            .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
            .ok()?;
    }
    encoder.finish().ok()?;
    // A build that can write the file may still lack its decoder, and the timeline
    // refuses a source it cannot decode when it is built.
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn timeline(clips: Vec<Clip>) -> Timeline {
    Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(clips)
        .build()
        .unwrap()
}

/// Renders on a worker thread and waits at most 60 s, so a render that never ends
/// fails the test instead of hanging the suite.
fn render_bounded(timeline: Timeline, out: PathBuf, cpu: bool) -> Result<(), TimelineError> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let config = EncoderConfig::builder().build();
        let result = if cpu {
            timeline.render_forcing_cpu(&out, config)
        } else {
            timeline.render(&out, config)
        };
        let _ = tx.send(result);
    });
    rx.recv_timeout(Duration::from_secs(60))
        .expect("the render did not finish within 60 s")
}

#[test]
fn a_lone_zero_length_clip_should_end_the_render_on_both_routes() {
    // Three ways to be zero-length: equal edges; an out-point of zero with no
    // in-point, which the trim reads as zero; and an in-point at the file's end with
    // no out-point, which the render bounds to that same end. Mutations: keeping
    // zero-length clips hangs the CPU route and reports success for an empty file on
    // the GPU route; matching only two set edges misses the second; leaving them out
    // before the file's end is read misses the third.
    let Some((src, _g)) = source("lone") else {
        return;
    };
    let ms = Duration::from_millis;
    let mut no_in = Clip::new(&src);
    no_in.out_point = Some(Duration::ZERO);
    let mut at_end = Clip::new(&src);
    at_end.in_point = Some(Duration::from_secs(1));
    for (name, clip) in [
        ("equal", Clip::new(&src).trim(ms(400), ms(400))),
        ("no_in", no_in),
        ("at_end", at_end),
    ] {
        for cpu in [true, false] {
            let out = test_output_path(&format!("zero_length_lone_{name}_{cpu}.mp4"));
            let _go = FileGuard::new(out.clone());
            let result = render_bounded(timeline(vec![clip.clone()]), out, cpu);
            assert!(
                matches!(
                    result,
                    Err(TimelineError::EmptyOutput {
                        video_frames: 0,
                        audio_samples: 0,
                        ..
                    })
                ),
                "nothing to render is refused as an empty output (#1918), {name}, cpu: {cpu}: {result:?}"
            );
        }
    }
}

#[test]
fn a_zero_length_clip_should_leave_the_rest_of_its_track_to_play() {
    // Leaving the zero-length clip out must not move or drop the clip after it.
    // Mutation: retaining every clip but the first drops this track's picture.
    let Some((src, _g)) = source("rest") else {
        return;
    };
    let ms = Duration::from_millis;
    for cpu in [true, false] {
        let out = test_output_path(&format!("zero_length_rest_{cpu}.mp4"));
        let _go = FileGuard::new(out.clone());
        let clips = vec![
            Clip::new(&src).trim(ms(100), ms(100)),
            Clip::new(&src).trim(ms(0), ms(500)),
        ];
        match render_bounded(timeline(clips), out.clone(), cpu) {
            Ok(()) => {}
            Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
                if reason.contains("filter not found") =>
            {
                println!("Skipping: this build lacks a filter the chain needs: {reason}");
                return;
            }
            Err(TimelineError::Filter(FilterError::BuildFailed)) => {
                println!("Skipping: the graph could not be built here");
                return;
            }
            Err(e) => panic!("render failed: {e}"),
        }
        let (_, luma) = video_luma_per_frame(&out).unwrap();
        #[allow(clippy::cast_possible_truncation)]
        let shown: Vec<i64> = luma
            .iter()
            .map(|&l| ((l - 20.0) / 4.0).round() as i64)
            .collect();
        assert_eq!(shown, (0..15).collect::<Vec<i64>>(), "cpu: {cpu}");
    }
}

#[test]
fn a_trim_that_runs_backwards_should_be_refused_naming_its_clip() {
    // Refused before any file is opened. Mutation: dropping the check lets the CPU
    // route write black frames and the GPU route source frames, both reported as
    // success.
    let ms = Duration::from_millis;
    let t = timeline(vec![
        Clip::new("a.mp4").trim(ms(0), ms(500)),
        Clip::new("a.mp4").trim(ms(400), ms(200)),
    ]);
    let err = t
        .render_forcing_cpu("unused.mp4", EncoderConfig::builder().build())
        .unwrap_err();
    assert!(
        matches!(
            err,
            TimelineError::TrimOutBeforeIn {
                kind: avio::TrackKind::Video,
                clip_index: 1,
                ..
            }
        ),
        "got {err:?}"
    );
}

#[test]
fn an_audio_track_of_only_zero_length_clips_should_leave_the_picture_to_render() {
    // The case an edit makes: a linked audio member clamped to nothing beside its
    // picture, with and without a track effect, which takes another mixing path.
    // Mutation: counting a track emptied by the filter as audio to mix hands the
    // mixer no input and fails the export.
    let Some((src, _g)) = source("audio") else {
        return;
    };
    let wav = test_output_path("zero_length_audio.wav");
    let _gw = FileGuard::new(wav.clone());
    fixtures::write_silence_wav(&wav, 48_000, 1.0);
    let ms = Duration::from_millis;
    for effect in [false, true] {
        for cpu in [true, false] {
            let mut audio = Track::new(vec![Clip::new(&wav).trim(ms(400), ms(400))]);
            if effect {
                audio = audio.audio_effects(vec![ff_filter::FilterStep::Volume(-3.0)]);
            }
            let t = Timeline::builder()
                .canvas(160, 120)
                .frame_rate(30.into())
                .video_track(vec![Clip::new(&src).trim(ms(0), ms(500))])
                .audio_track_with(audio)
                .build()
                .unwrap();
            let out = test_output_path(&format!("zero_length_audio_{effect}_{cpu}.mp4"));
            let _go = FileGuard::new(out.clone());
            match render_bounded(t, out.clone(), cpu) {
                Ok(()) => {}
                Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
                    if reason.contains("filter not found") =>
                {
                    println!("Skipping: this build lacks a filter the chain needs: {reason}");
                    return;
                }
                Err(TimelineError::Filter(FilterError::BuildFailed)) => {
                    println!("Skipping: the graph could not be built here");
                    return;
                }
                Err(e) => panic!("render failed, effect: {effect}, cpu: {cpu}: {e}"),
            }
            let (_, luma) = video_luma_per_frame(&out).unwrap();
            assert_eq!(luma.len(), 15, "effect: {effect}, cpu: {cpu}");
        }
    }
}

#[test]
fn a_trim_that_runs_backwards_on_an_inactive_track_should_not_be_refused() {
    // An inactive track contributes nothing, so its clips are not checked, like a
    // missing source on it. Mutation: checking every track refuses this one.
    let ms = Duration::from_millis;
    let t = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![Clip::new("missing.mp4").trim(ms(0), ms(500))])
        .video_track_with(
            Track::new(vec![Clip::new("missing.mp4").trim(ms(400), ms(200))]).muted(true),
        )
        .build()
        .unwrap();
    let err = t
        .render_forcing_cpu("unused.mp4", EncoderConfig::builder().build())
        .unwrap_err();
    // Past the trim check, the active track's missing source is what stops it.
    assert!(
        matches!(err, TimelineError::ClipNotFound { .. }),
        "got {err:?}"
    );
}
