//! A clip whose speed is keyframed plays the integral of its curve (#1874).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::{AnimationTrack, Easing, FilterError, Keyframe};
use fixtures::{
    FileGuard, measure_audio, test_output_path, video_luma_per_frame, write_tone_wav, yuv420p_frame,
};

const FPS: f64 = 30.0;
/// Source frames, each a flat picture whose luma names its index.
const FRAMES: usize = 60;
const STEP: f64 = 3.0;
const BASE: f64 = 20.0;

/// From 1x to 2x over the first second, then held: 2 s of source take 1.25 s.
fn ramp() -> AnimationTrack<f64> {
    AnimationTrack::new()
        .push(Keyframe::new(Duration::ZERO, 1.0, Easing::Linear))
        .push(Keyframe::new(Duration::from_secs(1), 2.0, Easing::Linear))
}

/// The source seconds the ramp has consumed after `t` timeline seconds.
fn consumed(t: f64) -> f64 {
    if t <= 1.0 {
        t + t * t / 2.0
    } else {
        1.5 + (t - 1.0) * 2.0
    }
}

/// A 30 fps source whose frame `i` has luma `BASE + STEP * i`.
fn counting_source(tag: &str) -> Option<(std::path::PathBuf, FileGuard)> {
    let path = test_output_path(&format!("speed_ramp_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut enc = VideoEncoder::create(&path)
        .video(64, 64, FPS)
        .video_codec(VideoCodec::Mpeg4)
        .build()
        .map_err(|e| println!("Skipping: cannot build the source encoder: {e}"))
        .ok()?;
    for i in 0..FRAMES {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let y = (BASE + STEP * i as f64) as u8;
        enc.push_video(&yuv420p_frame(64, 64, y, 128, 128)).ok()?;
    }
    enc.finish().ok()?;
    ff_decode::VideoDecoder::open(&path)
        .build()
        .map_err(|e| println!("Skipping: this build cannot read the source back: {e}"))
        .ok()?;
    Some((path, guard))
}

/// The time of the last audio sample whose level clears `floor`, in seconds.
fn last_sound_secs(path: &std::path::Path, floor: f32) -> Option<f64> {
    let mut decoder = ff_decode::AudioDecoder::open(path)
        .output_format(ff_format::SampleFormat::F32)
        .build()
        .ok()?;
    let (mut at, mut last, mut rate) = (0usize, None, 0u32);
    while let Ok(Some(frame)) = decoder.decode_one() {
        rate = frame.sample_rate();
        let channels = frame.channels() as usize;
        let samples: Vec<f32> = frame.planes()[0]
            .chunks_exact(4)
            .map(|c| f32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        for (i, v) in samples.iter().enumerate() {
            if v.abs() > floor {
                last = Some(at + i / channels.max(1));
            }
        }
        at += frame.samples();
    }
    #[allow(clippy::cast_precision_loss)]
    last.filter(|_| rate > 0)
        .map(|n| n as f64 / f64::from(rate))
}

fn render(t: Timeline, tag: &str) -> Option<(std::path::PathBuf, FileGuard)> {
    let out = test_output_path(&format!("speed_ramp_{tag}_out.mp4"));
    let guard = FileGuard::new(out.clone());
    match t.render(&out, EncoderConfig::builder().build()) {
        Ok(()) => Some((out, guard)),
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping {tag}: the graph could not be built here");
            None
        }
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping {tag}: this build lacks a filter the composition needs: {reason}");
            None
        }
        Err(e) => panic!("{tag}: render failed: {e}"),
    }
}

#[test]
fn every_output_frame_should_show_the_source_frame_the_curve_has_reached() {
    // Mutations: the rate read as a position, or a clip that keeps its unramped
    // length (2 s, 60 frames), each fail the frame count or a frame's index.
    let Some((src, _g)) = counting_source("frames") else {
        return;
    };
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&src)
                .trim(Duration::ZERO, Duration::from_secs(2))
                .with_speed_track(ramp()),
        ])
        .build()
        .unwrap();
    let Some((out, _o)) = render(t, "frames") else {
        return;
    };
    let (_, luma) = video_luma_per_frame(&out).expect("the export decodes");
    // 1.25 s at 30 fps.
    assert!(
        (37..=38).contains(&luma.len()),
        "the clip lasts the time its curve takes: {} frames",
        luma.len()
    );
    for (n, l) in luma.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let t = n as f64 / FPS;
        let expected = (consumed(t) * FPS).floor().min((FRAMES - 1) as f64);
        let shown = ((l - BASE) / STEP).round();
        assert!(
            (shown - expected).abs() <= 1.0,
            "output frame {n} at {t:.3} s shows source frame {shown}, the curve is at {expected}"
        );
    }
}

#[test]
fn a_ramps_sound_should_last_as_long_as_its_picture() {
    // Measured off the decoded streams, not the container. Mutation: an audio path
    // that ignores the curve lasts 2 s against a 1.25 s picture.
    let Some((src, _g)) = counting_source("sync") else {
        return;
    };
    let wav = test_output_path("speed_ramp_sync_tone.wav");
    let _w = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 2.0);
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&src)
                .trim(Duration::ZERO, Duration::from_secs(2))
                .with_speed_track(ramp()),
        ])
        .audio_track(vec![
            Clip::new(&wav)
                .trim(Duration::ZERO, Duration::from_secs(2))
                .with_speed_track(ramp()),
        ])
        .build()
        .unwrap();
    let Some((out, _o)) = render(t, "sync") else {
        return;
    };
    let (_, luma) = video_luma_per_frame(&out).expect("the export decodes");
    #[allow(clippy::cast_precision_loss)]
    let picture = luma.len() as f64 / FPS;
    let (peak, _, sound) = measure_audio(&out).expect("the export has sound");
    assert!(peak > 0.1, "the tone survives the ramp: peak {peak}");
    // Sound is heard to the last sample the tone reaches; compare where it ends.
    let end = last_sound_secs(&out, 0.05).expect("the tone is heard");
    assert!(
        (end - 1.25).abs() < 0.06 && (picture - 1.25).abs() < 0.04,
        "sound ends at {end:.3} s (stream {sound:.3} s), picture lasts {picture:.3} s"
    ); // A ramp keeps the pitch (`atempo`); a constant speed's `asetrate` would move a
    // 440 Hz tone to 440 times the rate. Mutation: the mean rate as a constant speed
    // keeps the length but sounds at 704 Hz.
    let hz = fixtures::dominant_hz(&out, 0.3, 0.4).expect("a pitch is measured");
    assert!(
        (hz - 440.0).abs() < 25.0,
        "the tone stays at 440 Hz: {hz:.1}"
    );
}

#[test]
fn a_ramp_with_sound_should_be_refused_outside_the_range_atempo_follows() {
    let wav = test_output_path("speed_ramp_range_tone.wav");
    let _w = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 2.0);
    let fast = AnimationTrack::new()
        .push(Keyframe::new(Duration::ZERO, 1.0, Easing::Linear))
        .push(Keyframe::new(Duration::from_secs(1), 3.0, Easing::Linear));
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .audio_track(vec![
            Clip::new(&wav)
                .trim(Duration::ZERO, Duration::from_secs(2))
                .with_speed_track(fast),
        ])
        .build()
        .unwrap();
    let out = test_output_path("speed_ramp_range_out.mp4");
    let _o = FileGuard::new(out.clone());
    let err = t
        .render(&out, EncoderConfig::builder().build())
        .unwrap_err();
    assert!(
        matches!(err, TimelineError::SpeedRampOutOfRange { clip_index: 0, rate, .. } if rate > 2.0),
        "{err}"
    );
}

#[test]
fn a_short_spike_between_samples_should_still_be_refused() {
    // A curve over ten seconds with a 20 ms excursion to 3x. Mutation: sampling the
    // whole curve at 257 even points steps over it.
    let wav = test_output_path("speed_ramp_spike_tone.wav");
    let _w = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 2.0);
    let ms = Duration::from_millis;
    let spike = AnimationTrack::new()
        .push(Keyframe::new(Duration::ZERO, 1.0, Easing::Linear))
        .push(Keyframe::new(ms(5_010), 1.0, Easing::Linear))
        .push(Keyframe::new(ms(5_020), 3.0, Easing::Linear))
        .push(Keyframe::new(ms(5_030), 1.0, Easing::Linear))
        .push(Keyframe::new(Duration::from_secs(10), 1.0, Easing::Linear));
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .audio_track(vec![
            Clip::new(&wav)
                .trim(Duration::ZERO, Duration::from_secs(2))
                .with_speed_track(spike),
        ])
        .build()
        .unwrap();
    let out = test_output_path("speed_ramp_spike_out.mp4");
    let _o = FileGuard::new(out.clone());
    let err = t
        .render(&out, EncoderConfig::builder().build())
        .unwrap_err();
    assert!(
        matches!(err, TimelineError::SpeedRampOutOfRange { .. }),
        "{err}"
    );
}

#[test]
fn a_ramp_placed_later_should_retime_from_its_own_start() {
    // A ramp at 2 s ends its sound at 3.25 s: the curve runs in the clip's own time
    // and the tempo is moved to its offset. Mutation: a tempo left at timeline zero
    // has run its ramp before the clip starts and plays it all at 2x, ending at 3.0 s.
    let wav = test_output_path("speed_ramp_offset_tone.wav");
    let _w = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 2.0);
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .audio_track(vec![
            Clip::new(&wav)
                .trim(Duration::ZERO, Duration::from_secs(2))
                .offset(Duration::from_secs(2))
                .with_speed_track(ramp()),
        ])
        .build()
        .unwrap();
    let Some((out, _o)) = render(t, "offset") else {
        return;
    };
    let end = last_sound_secs(&out, 0.05).expect("the tone is heard");
    assert!((end - 3.25).abs() < 0.06, "sound ends at {end:.3} s");
}
