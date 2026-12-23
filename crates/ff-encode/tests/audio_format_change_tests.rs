//! An encoder fed audio whose format changes mid-stream converts each frame
//! with the layout it arrived in (#2030), on both the video encoder's audio stream
//! and the audio-only encoder.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]

mod fixtures;

use ff_encode::{AudioCodec, AudioEncoder, VideoCodec, VideoEncoder};
use ff_format::{AudioFrame, SampleFormat, Timestamp};
use fixtures::{FileGuard, test_output_path};

const FRAME: usize = 1024;

/// One part of the input: a sine at `hz`, at `rate` Hz with `channels` channels in
/// `format` (packed `F32` or `I16`), `frames` frames of [`FRAME`] samples.
#[derive(Clone, Copy)]
struct Part {
    hz: f64,
    rate: u32,
    channels: u32,
    format: SampleFormat,
    frames: usize,
}

impl Part {
    fn secs(self) -> f64 {
        (self.frames * FRAME) as f64 / f64::from(self.rate)
    }

    /// Frame `i`, continuing the wave from the frame before so there is no jump.
    fn frame(self, i: usize) -> AudioFrame {
        let mut bytes = Vec::new();
        for n in i * FRAME..(i + 1) * FRAME {
            let v = 0.5
                * (2.0 * std::f64::consts::PI * self.hz * n as f64 / f64::from(self.rate)).sin();
            for _ in 0..self.channels {
                match self.format {
                    SampleFormat::I16 => {
                        bytes.extend_from_slice(&((v * 32767.0) as i16).to_ne_bytes())
                    }
                    _ => bytes.extend_from_slice(&(v as f32).to_ne_bytes()),
                }
            }
        }
        AudioFrame::new(
            vec![bytes],
            FRAME,
            self.channels,
            self.rate,
            self.format,
            Timestamp::default(),
        )
        .unwrap()
    }
}

/// The decoded length, and the dominant frequency of the first channel over each
/// part's middle, from its zero crossings.
fn measure(path: &std::path::Path, parts: &[Part]) -> (f64, Vec<f64>) {
    let mut decoder = ff_decode::AudioDecoder::open(path)
        .output_format(SampleFormat::F32)
        .build()
        .unwrap();
    let (mut rate, mut samples) = (0u32, Vec::new());
    while let Some(frame) = decoder.decode_one().unwrap() {
        rate = frame.sample_rate();
        let channels = frame.channels() as usize;
        for group in frame.planes()[0].chunks_exact(4 * channels) {
            samples.push(f32::from_ne_bytes([group[0], group[1], group[2], group[3]]));
        }
    }
    let length = samples.len() as f64 / f64::from(rate);
    let mut start = 0.0;
    let tones = parts
        .iter()
        .map(|p| {
            let (from, to) = (start + 0.25 * p.secs(), start + 0.75 * p.secs());
            start += p.secs();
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
        })
        .collect();
    (length, tones)
}

fn assert_parts(path: &std::path::Path, parts: &[Part], label: &str) {
    let (length, tones) = measure(path, parts);
    let expected: f64 = parts.iter().map(|p| p.secs()).sum();
    // The old resampler's few buffered samples are dropped at each change, so the
    // length may fall short by that much; an encoder that pads its last codec frame
    // with silence may run up to one such frame (about 0.1 s of FLAC) over.
    assert!(
        length > expected - 0.02 && length < expected + 0.1,
        "{label}: {length} s, want {expected}"
    );
    for (p, hz) in parts.iter().zip(&tones) {
        assert!(
            (hz - p.hz).abs() < p.hz * 0.03,
            "{label}: {hz} Hz, want {}: {tones:?}",
            p.hz
        );
    }
}

/// Changes of one property each, and of all three, from a stereo 44.1 kHz F32 start.
fn cases() -> Vec<(&'static str, [Part; 2])> {
    let first = Part {
        hz: 440.0,
        rate: 44_100,
        channels: 2,
        format: SampleFormat::F32,
        frames: 30,
    };
    let second = |rate, channels, format| Part {
        hz: 880.0,
        rate,
        channels,
        format,
        frames: 30,
    };
    vec![
        ("channels", [first, second(44_100, 1, SampleFormat::F32)]),
        ("format", [first, second(44_100, 2, SampleFormat::I16)]),
        ("rate", [first, second(32_000, 2, SampleFormat::F32)]),
        ("all", [first, second(32_000, 1, SampleFormat::I16)]),
    ]
}

#[test]
fn a_video_encoder_s_audio_should_follow_each_change_of_format() {
    // Mutation: building the resampler once, or leaving any one of rate, format and
    // channel count out of what it is rebuilt for, reads the second part with the
    // first part's layout.
    for (label, parts) in cases() {
        let path = test_output_path(&format!("audio_change_video_{label}.mkv"));
        let _guard = FileGuard::new(path.clone());
        let Ok(mut encoder) = VideoEncoder::create(&path)
            .video_codec(VideoCodec::Ffv1)
            .audio(48_000, 2)
            .audio_codec(AudioCodec::Flac)
            .build()
        else {
            println!("Skipping: this build cannot write FLAC in Matroska");
            return;
        };
        for p in parts {
            for i in 0..p.frames {
                encoder.push_audio(&p.frame(i)).unwrap();
            }
        }
        encoder.finish().unwrap();
        assert_parts(&path, &parts, label);
    }
}

#[test]
fn an_audio_encoder_should_follow_each_change_of_format() {
    // The audio-only encoder had the same resampler, built once (#2030).
    for (label, parts) in cases() {
        let path = test_output_path(&format!("audio_change_audio_{label}.flac"));
        let _guard = FileGuard::new(path.clone());
        let Ok(mut encoder) = AudioEncoder::create(&path)
            .audio(48_000, 2)
            .audio_codec(AudioCodec::Flac)
            .build()
        else {
            println!("Skipping: this build cannot write FLAC");
            return;
        };
        for p in parts {
            for i in 0..p.frames {
                encoder.push(&p.frame(i)).unwrap();
            }
        }
        encoder.finish().unwrap();
        assert_parts(&path, &parts, label);
    }
}
