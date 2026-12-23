//! A clip's sound plays the source channels its route names (#2004).
//!
//! The source is a four-channel WAV whose channel `k` is a steady tone at
//! `300 + 200k` Hz, so each output channel's frequency says which source channel
//! it plays. The renders need the audio graph, which CI's minimal Linux FFmpeg
//! cannot build; they skip on that alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{ChannelRoute, Clip, EncoderConfig, Timeline, TimelineError};
use ff_filter::FilterError;
use ff_format::{Color, SampleFormat};
use fixtures::{FileGuard, test_output_path};

/// The tone on source channel `k`.
fn tone_hz(k: u16) -> f64 {
    300.0 + 200.0 * f64::from(k)
}

/// A four-channel, 16-bit, 48 kHz WAV of `secs` with channel `k` at `tone_hz(k)`.
fn write_four_channel_wav(path: &Path, secs: f64) {
    let (rate, channels) = (48_000u32, 4u16);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frames = (f64::from(rate) * secs) as u32;
    let block = u32::from(channels) * 2;
    let data_len = frames * block;
    let mut b: Vec<u8> = Vec::with_capacity(44 + data_len as usize);
    b.extend(b"RIFF");
    b.extend((36 + data_len).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(channels.to_le_bytes());
    b.extend(rate.to_le_bytes());
    b.extend((rate * block).to_le_bytes());
    b.extend(u16::try_from(block).unwrap().to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(data_len.to_le_bytes());
    for i in 0..frames {
        let t = f64::from(i) / f64::from(rate);
        for k in 0..channels {
            let v = (t * tone_hz(k) * std::f64::consts::TAU).sin() * 0.5;
            #[allow(clippy::cast_possible_truncation)]
            b.extend(((v * f64::from(i16::MAX)) as i16).to_le_bytes());
        }
    }
    std::fs::write(path, b).unwrap();
}

/// The source channel whose tone is strongest in `samples`, by the power of each
/// candidate frequency (Goertzel). Gaps of silence, which the live preview can
/// leave, lower every tone alike and change nothing.
/// Which source channel one output side plays, and how loud it is (RMS).
fn heard(samples: &[f32]) -> (u16, f64) {
    #[allow(clippy::cast_precision_loss)]
    let rms =
        (samples.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / samples.len() as f64).sqrt();
    (loudest_channel(samples), rms)
}

fn loudest_channel(samples: &[f32]) -> u16 {
    let power = |hz: f64| {
        let w = std::f64::consts::TAU * hz / 48_000.0;
        let (mut s1, mut s2) = (0.0_f64, 0.0_f64);
        for &x in samples {
            let s0 = f64::from(x) + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2
    };
    (0..4u16)
        .max_by(|a, b| power(tone_hz(*a)).total_cmp(&power(tone_hz(*b))))
        .unwrap()
}

/// What each of the export's two channels plays, or `None` where this build cannot
/// run the audio graph.
fn exported_tones(clip: Clip, tag: &str) -> Option<[(u16, f64); 2]> {
    let second = Duration::from_secs(1);
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::solid(Color::rgb(0, 0, 0)).trim(Duration::ZERO, second),
        ])
        .audio_track(vec![clip])
        .build()
        .unwrap();
    let out = test_output_path(&format!("channel_route_{tag}.mp4"));
    let _go = FileGuard::new(out.clone());
    match t.render(&out, EncoderConfig::builder().build()) {
        Ok(()) => {}
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping: this build lacks a filter the chain needs: {reason}");
            return None;
        }
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping: the graph could not be built here");
            return None;
        }
        Err(e) => panic!("render failed: {e}"),
    }
    let mut decoder = ff_decode::AudioDecoder::open(&out)
        .output_format(SampleFormat::F32)
        .output_sample_rate(48_000)
        .output_channels(2)
        .build()
        .expect("the export's sound decodes");
    let mut interleaved = Vec::new();
    while let Some(frame) = decoder.decode_one().unwrap() {
        interleaved.extend_from_slice(frame.as_f32().unwrap());
    }
    // The steady middle, clear of the encoder's priming and the end.
    let (left, right): (Vec<f32>, Vec<f32>) = interleaved
        .chunks_exact(2)
        .skip(4_800)
        .take(24_000)
        .map(|p| (p[0], p[1]))
        .unzip();
    Some([heard(&left), heard(&right)])
}

fn source(tag: &str) -> (PathBuf, FileGuard) {
    let path = test_output_path(&format!("channel_route_{tag}.wav"));
    let guard = FileGuard::new(path.clone());
    write_four_channel_wav(&path, 1.0);
    (path, guard)
}

fn routed(src: &PathBuf, route: Option<ChannelRoute>) -> Clip {
    let mut clip = Clip::new(src).trim(Duration::ZERO, Duration::from_secs(1));
    clip.interpretation.channels = route;
    clip
}

#[test]
fn a_channel_route_should_play_the_named_channels_in_the_export() {
    // Mutation: dropping the route step plays the file's channels mixed to
    // stereo, which no single tone describes.
    let (src, _g) = source("export");
    for (left, right) in [(2, 3), (3, 1), (2, 2)] {
        let Some([(l, _), (r, _)]) = exported_tones(
            routed(&src, Some(ChannelRoute { left, right })),
            &format!("{left}_{right}"),
        ) else {
            return;
        };
        assert_eq!((l, r), (left, right), "left and right");
    }
}

/// `(left, right, pan)`: centred, where each side keeps full level, and off-centre
/// pans on a route to channels past the first two and on one that swaps them.
const PANNED: [(u16, u16, f64); 3] = [(2, 3, 0.0), (2, 3, 0.5), (1, 0, -0.5)];

/// The level each side keeps under `pan`, as the balance law gives it.
fn balance(pan: f64) -> (f64, f64) {
    ((1.0 - pan).min(1.0), (1.0 + pan).min(1.0))
}

fn assert_panned(sides: [(u16, f64); 2], left: u16, right: u16, pan: f64, route: &str) {
    let [(l, l_rms), (r, r_rms)] = sides;
    assert_eq!((l, r), (left, right), "{route}, pan {pan}");
    let (l_gain, r_gain) = balance(pan);
    // Each tone is at half scale, so an unattenuated side measures about 0.35.
    let full = 0.5 / std::f64::consts::SQRT_2;
    assert!(
        (l_rms - full * l_gain).abs() < 0.05,
        "{route}, pan {pan}: left {l_rms}"
    );
    assert!(
        (r_rms - full * r_gain).abs() < 0.05,
        "{route}, pan {pan}: right {r_rms}"
    );
}

#[test]
fn a_routed_clip_should_pan_the_routed_channels_in_the_export() {
    // The balance acts on the two routed channels. Mutation: panning before the
    // route keeps only the source's first two channels, so a route to channel 2
    // or 3 plays silence, and a swap is balanced on the wrong side.
    let (src, _g) = source("panned");
    for (left, right, pan) in PANNED {
        let mut clip = routed(&src, Some(ChannelRoute { left, right }));
        clip.pan = pan;
        let Some(sides) = exported_tones(clip, &format!("panned_{left}_{right}")) else {
            return;
        };
        assert_panned(sides, left, right, pan, "the export");
    }
}

#[test]
fn a_route_on_a_file_with_no_sound_should_be_refused() {
    let picture = test_output_path("channel_route_silent.mp4");
    let _gp = FileGuard::new(picture.clone());
    let Ok(mut encoder) = ff_encode::VideoEncoder::create(&picture)
        .video(64, 64, 30.0)
        .video_codec(ff_encode::VideoCodec::Mpeg4)
        .build()
    else {
        println!("Skipping: this build cannot write the source");
        return;
    };
    for _ in 0..30 {
        encoder
            .push_video(&fixtures::yuv420p_frame(64, 64, 16, 128, 128))
            .unwrap();
    }
    encoder.finish().unwrap();
    if let Err(e) = ff_decode::VideoDecoder::open(&picture).build() {
        println!("Skipping: this build cannot decode the source: {e}");
        return;
    }
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![routed(&picture, Some(ChannelRoute::mono(0)))])
        .build()
        .unwrap();
    let out = test_output_path("channel_route_silent_out.mp4");
    let _go = FileGuard::new(out.clone());
    let err = t
        .render(&out, EncoderConfig::builder().build())
        .unwrap_err();
    assert!(
        matches!(err, TimelineError::SourceUnusable { ref reason, .. } if reason.contains("no sound")),
        "{err}"
    );
}

#[test]
fn a_route_naming_a_channel_the_file_lacks_should_be_refused() {
    // Mutation: dropping the check renders silence on that side and reports
    // success.
    let (src, _g) = source("missing");
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::solid(Color::rgb(0, 0, 0)).trim(Duration::ZERO, Duration::from_secs(1)),
        ])
        .audio_track(vec![routed(&src, Some(ChannelRoute { left: 0, right: 4 }))])
        .build()
        .unwrap();
    let out = test_output_path("channel_route_missing.mp4");
    let _go = FileGuard::new(out.clone());
    let err = t
        .render(&out, EncoderConfig::builder().build())
        .unwrap_err();
    assert!(
        matches!(err, TimelineError::SourceUnusable { ref reason, .. } if reason.contains("channel 4")),
        "{err}"
    );
}

#[cfg(feature = "preview")]
mod preview {
    use super::*;
    use avio::TimelinePlayer;

    /// What each side of the preview's mixed sound plays, from a second of it
    /// pulled while the player runs.
    ///
    /// `None` also where this build cannot render the routed sound in an export:
    /// a build without the filter graph cannot render the solid clip under it in
    /// the preview either, and its player ends at once without sound.
    ///
    /// `tag` names the capability export's file, which has to differ between tests
    /// that run at once.
    fn previewed_tones(clip: Clip, tag: &str) -> Option<[(u16, f64); 2]> {
        exported_tones(clip.clone(), &format!("capability_{tag}"))?;
        let second = Duration::from_secs(1);
        let t = Timeline::builder()
            .canvas(64, 64)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::solid(Color::rgb(0, 0, 0)).trim(Duration::ZERO, second),
            ])
            .audio_track(vec![clip])
            .build()
            .unwrap();
        pulled(&t)
    }

    /// What each side of the preview's mixed sound plays, from a second of it
    /// pulled while the player runs `t`.
    ///
    /// `None` where the player stops with an error, as it does on a build that
    /// cannot render the picture beside the sound.
    fn pulled(t: &Timeline) -> Option<[(u16, f64); 2]> {
        let (runner, handle) = TimelinePlayer::open(t).expect("opens");
        let player = std::thread::spawn(move || runner.run());
        let mut interleaved: Vec<f32> = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while interleaved.len() < 2 * 30_000 && std::time::Instant::now() < deadline {
            interleaved.extend(handle.pop_audio_samples(2 * 1_024));
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.stop();
        if let Err(e) = player.join().unwrap() {
            println!("Skipping: the preview could not run here: {e}");
            return None;
        }
        // Clear of the start, where the mixer may still be filling.
        let (left, right): (Vec<f32>, Vec<f32>) = interleaved
            .chunks_exact(2)
            // A buffer underrun leaves both sides silent; it is not the sound.
            .filter(|p| p[0] != 0.0 || p[1] != 0.0)
            .skip(4_800)
            .map(|p| (p[0], p[1]))
            .unzip();
        assert!(
            left.len() > 9_600,
            "the preview played sound: {}",
            left.len()
        );
        Some([heard(&left), heard(&right)])
    }

    /// A second of picture with four channels of sound, channel `k` at
    /// `tone_hz(k)`, or `None` where this build cannot write or read it.
    fn video_with_four_channels(tag: &str) -> Option<(PathBuf, FileGuard)> {
        let path = test_output_path(&format!("channel_route_{tag}.mp4"));
        let guard = FileGuard::new(path.clone());
        let Ok(mut encoder) = ff_encode::VideoEncoder::create(&path)
            .video(64, 64, 30.0)
            .video_codec(ff_encode::VideoCodec::Mpeg4)
            .audio(48_000, 4)
            .audio_codec(ff_encode::AudioCodec::Aac)
            .build()
        else {
            println!("Skipping: this build cannot write four-channel sound");
            return None;
        };
        for _ in 0..30 {
            encoder
                .push_video(&fixtures::yuv420p_frame(64, 64, 16, 128, 128))
                .unwrap();
        }
        for block in 0..(48_000 / 1_024) {
            let mut frame =
                ff_format::AudioFrame::empty(1_024, 4, 48_000, SampleFormat::F32).unwrap();
            let data = frame.data_mut();
            for i in 0..1_024 {
                #[allow(clippy::cast_precision_loss)]
                let t = (block * 1_024 + i) as f64 / 48_000.0;
                for k in 0..4u16 {
                    #[allow(clippy::cast_possible_truncation)]
                    let v = ((t * tone_hz(k) * std::f64::consts::TAU).sin() * 0.5) as f32;
                    let at = (i * 4 + usize::from(k)) * 4;
                    data[at..at + 4].copy_from_slice(&v.to_ne_bytes());
                }
            }
            encoder.push_audio(&frame).unwrap();
        }
        encoder.finish().unwrap();
        if let Err(e) = ff_decode::AudioDecoder::open(&path).build() {
            println!("Skipping: this build cannot decode the sound: {e}");
            return None;
        }
        if let Err(e) = ff_decode::VideoDecoder::open(&path).build() {
            println!("Skipping: this build cannot decode the picture: {e}");
            return None;
        }
        Some((path, guard))
    }

    #[test]
    fn a_routed_clip_on_the_picture_track_should_play_its_named_channels() {
        // The preview plays a picture clip's own sound by another path than an
        // audio track's. Mutation: opening that clip's track mono, or starting its
        // thread without the route, plays one blend on both sides.
        let Some((src, _g)) = video_with_four_channels("picture") else {
            return;
        };
        let second = Duration::from_secs(1);
        let mut clip = Clip::new(&src).trim(Duration::ZERO, second);
        clip.interpretation.channels = Some(ChannelRoute { left: 2, right: 3 });
        let t = Timeline::builder()
            .canvas(64, 64)
            .frame_rate(30.into())
            .video_track(vec![clip])
            .build()
            .unwrap();
        let Some([(l, _), (r, _)]) = pulled(&t) else {
            return;
        };
        assert_eq!((l, r), (2, 3), "the picture clip's own sound");
    }

    #[test]
    fn a_routed_clip_should_pan_the_routed_channels_in_the_preview() {
        // Mutation: a stereo track panned with the mono track's constant-power law
        // attenuates the near side too.
        let (src, _g) = source("preview_panned");
        for (left, right, pan) in PANNED {
            let mut clip = routed(&src, Some(ChannelRoute { left, right }));
            clip.pan = pan;
            let Some(sides) = previewed_tones(clip, &format!("panned_{left}_{right}_{pan}")) else {
                return;
            };
            assert_panned(sides, left, right, pan, "the preview");
        }
    }

    #[test]
    fn a_channel_route_should_play_the_named_channels_in_the_preview() {
        // Mutations: decoding to mono, or mixing a routed sound through a mono
        // track, plays one blend on both sides.
        let (src, _g) = source("preview");
        for (left, right) in [(2, 3), (3, 1)] {
            let Some([(l, _), (r, _)]) = previewed_tones(
                routed(&src, Some(ChannelRoute { left, right })),
                &format!("routed_{left}_{right}"),
            ) else {
                return;
            };
            assert_eq!((l, r), (left, right), "left and right");
        }
    }
}
