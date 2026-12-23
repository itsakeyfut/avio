//! An encoder fed audio whose format changes mid-stream converts each frame
//! with the layout it arrived in (#2030).
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]

mod fixtures;

use ff_encode::{AudioCodec, VideoCodec, VideoEncoder};
use ff_format::{AudioFrame, SampleFormat, Timestamp};
use fixtures::{FileGuard, test_output_path};

/// `frames` interleaved f32 frames of a sine at `hz` on every channel, starting at
/// sample `start` so consecutive frames continue the wave without a jump.
fn tone(hz: f64, rate: u32, channels: u32, start: usize, frames: usize) -> AudioFrame {
    let mut bytes = Vec::with_capacity(frames * channels as usize * 4);
    for n in start..start + frames {
        let v = (0.5 * (2.0 * std::f64::consts::PI * hz * n as f64 / f64::from(rate)).sin()) as f32;
        for _ in 0..channels {
            bytes.extend_from_slice(&v.to_ne_bytes());
        }
    }
    AudioFrame::new(
        vec![bytes],
        frames,
        channels,
        rate,
        SampleFormat::F32,
        Timestamp::default(),
    )
    .unwrap()
}

/// The dominant frequency of the first channel over `[from, to)` seconds of
/// `path`'s decoded sound, from its zero crossings.
fn dominant_hz(path: &std::path::Path, from: f64, to: f64) -> f64 {
    let mut decoder = ff_decode::AudioDecoder::open(path)
        .output_format(SampleFormat::F32)
        .build()
        .unwrap();
    let (mut rate, mut samples) = (0u32, Vec::new());
    while let Ok(Some(frame)) = decoder.decode_one() {
        rate = frame.sample_rate();
        let channels = frame.channels() as usize;
        for group in frame.planes()[0].chunks_exact(4 * channels) {
            samples.push(f32::from_ne_bytes([group[0], group[1], group[2], group[3]]));
        }
    }
    let (a, b) = (
        (from * f64::from(rate)) as usize,
        (to * f64::from(rate)) as usize,
    );
    let slice = &samples[a..b.min(samples.len())];
    let crossings = slice
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    crossings as f64 / (2.0 * (slice.len() as f64 / f64::from(rate)))
}

#[test]
fn audio_whose_format_changes_should_keep_each_part_s_sound() {
    // Stereo 44.1 kHz at 440 Hz, then mono 32 kHz at 880 Hz, into a 48 kHz stereo
    // stream. Mutation: building the resampler once reads the mono frames with the
    // stereo 44.1 kHz layout, which plays them at the wrong pitch.
    let path = test_output_path("audio_format_change.mkv");
    let _guard = FileGuard::new(path.clone());
    let mut encoder = match VideoEncoder::create(&path)
        .video_codec(VideoCodec::Ffv1)
        .audio(48_000, 2)
        .audio_codec(AudioCodec::Flac)
        .build()
    {
        Ok(encoder) => encoder,
        Err(e) => {
            println!("Skipping: this build cannot write FLAC in Matroska: {e}");
            return;
        }
    };
    for i in 0..43 {
        encoder
            .push_audio(&tone(440.0, 44_100, 2, i * 1024, 1024))
            .unwrap();
    }
    for i in 0..31 {
        encoder
            .push_audio(&tone(880.0, 32_000, 1, i * 1024, 1024))
            .unwrap();
    }
    encoder.finish().unwrap();
    let first = dominant_hz(&path, 0.2, 0.8);
    let second = dominant_hz(&path, 1.2, 1.8);
    assert!((first - 440.0).abs() < 15.0, "first part: {first} Hz");
    assert!((second - 880.0).abs() < 25.0, "second part: {second} Hz");
}
