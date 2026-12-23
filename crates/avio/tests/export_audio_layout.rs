//! The export's audio rate and channel layout can be chosen (#1823).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{AudioCodec, Clip, EncoderConfig, Timeline, TimelineError};
use ff_format::{ChannelLayout, SampleFormat};
use fixtures::{FileGuard, make_source_file, test_output_path};

/// The tone in channel `c`, distinct per channel so a swap or a downmix shows.
fn tone_hz(c: usize) -> f64 {
    300.0 + 150.0 * c as f64
}

/// A one-second 16-bit PCM WAV at 48 kHz with `channels` channels, each its own tone.
fn write_tones(path: &Path, channels: u16) {
    let (rate, frames) = (48_000u32, 48_000u32);
    let data_len = frames * u32::from(channels) * 2;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    bytes.extend_from_slice(&(channels * 2).to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for n in 0..frames {
        for c in 0..usize::from(channels) {
            let t = f64::from(n) / f64::from(rate);
            let v = (0.4 * (2.0 * std::f64::consts::PI * tone_hz(c) * t).sin() * 32767.0) as i16;
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    std::fs::write(path, bytes).unwrap();
}

/// The decoded rate, and each channel's frequency from its zero crossings over
/// the middle of the file.
fn channel_tones(path: &Path) -> Option<(u32, Vec<f64>)> {
    let mut decoder = ff_decode::AudioDecoder::open(path)
        .output_format(SampleFormat::F32)
        .build()
        .ok()?;
    let (mut rate, mut channels) = (0u32, 0usize);
    let mut samples: Vec<f32> = Vec::new();
    while let Ok(Some(frame)) = decoder.decode_one() {
        rate = frame.sample_rate();
        channels = frame.channels() as usize;
        for v in frame.planes()[0].chunks_exact(4) {
            samples.push(f32::from_ne_bytes([v[0], v[1], v[2], v[3]]));
        }
    }
    if rate == 0 || channels == 0 {
        return None;
    }
    let frames = samples.len() / channels;
    let (begin, end) = (frames / 4, frames * 3 / 4);
    let window = (end - begin) as f64 / f64::from(rate);
    let tones = (0..channels)
        .map(|c| {
            let crossings = (begin + 1..end)
                .filter(|&i| {
                    (samples[(i - 1) * channels + c] < 0.0) != (samples[i * channels + c] < 0.0)
                })
                .count();
            crossings as f64 / (2.0 * window)
        })
        .collect();
    Some((rate, tones))
}

fn picture(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("export_audio_layout_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, 64, 64, 25.0, 25, 128, 128, 128)?;
    Some((path, guard))
}

fn render(
    sound: Clip,
    video: &Path,
    config: EncoderConfig,
    tag: &str,
) -> Result<PathBuf, TimelineError> {
    let out = test_output_path(&format!("export_audio_layout_out_{tag}.mkv"));
    Timeline::builder()
        .video_track(vec![
            Clip::new(video).trim(Duration::ZERO, Duration::from_secs(1)),
        ])
        .audio_track(vec![sound])
        .build()
        .unwrap()
        .render_forcing_cpu(&out, config)
        .map(|()| out)
}

fn flac() -> avio::EncoderConfigBuilder {
    EncoderConfig::builder().audio_codec(AudioCodec::Flac)
}

#[test]
fn a_six_channel_source_should_be_delivered_as_six_channels() {
    // Mutation: restoring the encoder's hard-coded stereo downmixes it to two.
    let Some((video, _gv)) = picture("six") else {
        return;
    };
    let wav = test_output_path("export_audio_layout_six.wav");
    let _gw = FileGuard::new(wav.clone());
    write_tones(&wav, 6);
    let config = flac()
        .audio_channel_layout(ChannelLayout::Surround5_1)
        .build();
    let out = match render(Clip::new(&wav), &video, config, "six") {
        Ok(out) => out,
        Err(ref e @ (TimelineError::Encode(_) | TimelineError::Filter(_))) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            return;
        }
        Err(e) => panic!("the render failed: {e}"),
    };
    let _go = FileGuard::new(out.clone());
    let (_, tones) = channel_tones(&out).expect("the render's sound decodes");
    assert_eq!(tones.len(), 6, "{tones:?}");
    for (c, hz) in tones.iter().enumerate() {
        assert!(
            (hz - tone_hz(c)).abs() < 10.0,
            "channel {c}: {hz} Hz, {tones:?}"
        );
    }
}

#[test]
fn a_requested_sample_rate_should_reach_the_file() {
    // Mutation: restoring the hard-coded 48 kHz on the encoder.
    let Some((video, _gv)) = picture("rate") else {
        return;
    };
    let wav = test_output_path("export_audio_layout_rate.wav");
    let _gw = FileGuard::new(wav.clone());
    write_tones(&wav, 2);
    let config = flac().audio_sample_rate(96_000).build();
    let out = match render(Clip::new(&wav), &video, config, "rate") {
        Ok(out) => out,
        Err(ref e @ (TimelineError::Encode(_) | TimelineError::Filter(_))) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            return;
        }
        Err(e) => panic!("the render failed: {e}"),
    };
    let _go = FileGuard::new(out.clone());
    let (rate, tones) = channel_tones(&out).expect("the render's sound decodes");
    assert_eq!(rate, 96_000);
    assert!(
        (tones[0] - tone_hz(0)).abs() < 10.0,
        "resampled, not retimed: {tones:?}"
    );
}

#[test]
fn a_panned_clip_on_a_surround_delivery_should_be_refused() {
    // Mutation: dropping the check mixes the clip as stereo into the 5.1 output.
    let Some((video, _gv)) = picture("pan") else {
        return;
    };
    let wav = test_output_path("export_audio_layout_pan.wav");
    let _gw = FileGuard::new(wav.clone());
    write_tones(&wav, 2);
    let config = flac()
        .audio_channel_layout(ChannelLayout::Surround5_1)
        .build();
    let result = render(Clip::new(&wav).pan(0.5), &video, config, "pan");
    if let Ok(out) = &result {
        let _ = std::fs::remove_file(out);
    }
    assert!(
        matches!(result, Err(TimelineError::SourceUnusable { ref reason, .. }) if reason.contains("pan")),
        "{result:?}"
    );
}
