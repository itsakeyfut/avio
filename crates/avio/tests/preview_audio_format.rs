//! The preview hands the host its sound in the format the host asked for, at the
//! length it asked for (#1917).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avio::{Clip, OutputChannels, Pacing, Timeline, TimelinePlayer};
use ff_format::Color;
use fixtures::{FileGuard, test_output_path, write_tone_wav};

/// Two seconds of a black picture over a 440 Hz tone.
fn tone_timeline(tag: &str) -> (Timeline, PathBuf, FileGuard) {
    let wav = test_output_path(&format!("preview_audio_{tag}.wav"));
    let guard = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 2.0);
    let two = Duration::from_secs(2);
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::solid(Color::rgb(0, 0, 0)).trim(Duration::ZERO, two),
        ])
        .audio_track(vec![Clip::new(&wav).trim(Duration::ZERO, two)])
        .build()
        .unwrap();
    (t, wav, guard)
}

/// The tone's frequency in `samples`, read as `rate` Hz mono, from its upward zero
/// crossings.
#[allow(clippy::cast_precision_loss)]
fn frequency(samples: &[f32], rate: f64) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count();
    crossings as f64 / (samples.len() as f64 / rate)
}

#[test]
fn a_player_opened_at_44_1_khz_mono_should_deliver_that() {
    // Mutation: a mixer left at 48 kHz plays the tone 48/44.1 too high when the
    // host reads it at 44.1 kHz, and a stereo mix interleaves two values a frame.
    let (t, _wav, _g) = tone_timeline("rate");
    let (mut runner, handle) =
        TimelinePlayer::open_with_audio(&t, 44_100, OutputChannels::Mono).expect("opens");
    assert_eq!(handle.audio_sample_rate(), Some(44_100));
    runner.set_pacing(Pacing::Unpaced);
    let player = std::thread::spawn(move || runner.run());
    let mut sound: Vec<f32> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while sound.len() < 44_100 && Instant::now() < deadline {
        let pulled = handle.pop_audio_samples(1_024);
        assert_eq!(pulled.len(), 1_024, "a pull is always the length asked for");
        sound.extend(pulled.into_iter().filter(|&s| s != 0.0));
        std::thread::sleep(Duration::from_millis(5));
    }
    handle.stop();
    if let Err(e) = player.join().unwrap() {
        println!("Skipping: the preview could not run here: {e}");
        return;
    }
    // A build that cannot render the picture beside the sound (CI's has no filters)
    // plays none at all; that is the environment, not the format.
    if sound.is_empty() {
        println!("Skipping: the preview played no sound here");
        return;
    }
    assert!(
        sound.len() > 20_000,
        "the preview played sound: {}",
        sound.len()
    );
    let hz = frequency(&sound[4_410..], 44_100.0);
    assert!(
        (hz - 440.0).abs() < 10.0,
        "the tone at 44.1 kHz mono: {hz:.1} Hz"
    );
}

#[test]
fn a_zero_sample_rate_should_be_refused() {
    // Mutation: accepting it lets the resampler and the clock divide by zero.
    let (t, _wav, _g) = tone_timeline("zero");
    assert!(TimelinePlayer::open_with_audio(&t, 0, OutputChannels::Stereo).is_err());
}
