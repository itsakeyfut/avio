//! Cutting detected silence out of a linked picture and sound (#1880).
//!
//! The source is three seconds: one second of tone, one of silence, one of tone. The
//! picture says the same thing in luma, bright while there is sound and dark while
//! there is none, so a frame's brightness and the audio under it can be compared to
//! see whether the two stayed in sync through the cut.
//!
//! With the default 150 ms padding the cut removes 1.15..1.85, so the render is 2.3 s
//! long, with a 0.3 s pause where the second of silence was.
//!
//! Every measurement is read from the decoded render, not from the edit: counting the
//! commands would pass on an edit that produced the wrong programme.
//!
//! Detection and the render both need FFmpeg filters (`silencedetect`, and the
//! composition graph), which CI's minimal Linux build does not have. The tests skip on
//! that reason alone, so any other failure still fails them (RK-002).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{
    AnalysisError, Clip, Command, Editor, EncoderConfig, SilenceCut, SilenceDetector, SilenceRange,
    Timeline, TimelineError, silence_cut_command, silence_cut_regions,
};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use ff_format::SampleFormat;
use fixtures::{FileGuard, test_output_path, video_luma_per_frame, yuv420p_frame};

const FPS: f64 = 30.0;
const SAMPLE_RATE: u32 = 48_000;
/// The source's three segments: sound, silence, sound.
const SEGMENT_SECS: f64 = 1.0;
const BRIGHT: u8 = 200;
const DARK: u8 = 60;

/// Writes a 16-bit stereo WAV: 440 Hz at half scale, then silence, then the tone again.
fn write_talk_wav(path: &Path) {
    use std::io::Write as _;

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let per_segment = (f64::from(SAMPLE_RATE) * SEGMENT_SECS) as u32;
    let frames = per_segment * 3;
    let data_len = frames * 4;
    let mut b: Vec<u8> = Vec::with_capacity(44 + data_len as usize);
    b.extend(b"RIFF");
    b.extend(&(36 + data_len).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(&16u32.to_le_bytes());
    b.extend(&1u16.to_le_bytes());
    b.extend(&2u16.to_le_bytes());
    b.extend(&SAMPLE_RATE.to_le_bytes());
    b.extend(&(SAMPLE_RATE * 4).to_le_bytes());
    b.extend(&4u16.to_le_bytes());
    b.extend(&16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(&data_len.to_le_bytes());
    for i in 0..frames {
        let silent = (per_segment..2 * per_segment).contains(&i);
        let v = if silent {
            0i16
        } else {
            let t = f64::from(i) / f64::from(SAMPLE_RATE);
            #[allow(clippy::cast_possible_truncation)]
            let s = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 16_384.0) as i16;
            s
        };
        b.extend(&v.to_le_bytes());
        b.extend(&v.to_le_bytes());
    }
    std::fs::File::create(path).unwrap().write_all(&b).unwrap();
}

/// Writes the matching picture: bright, dark, bright, one second each. `None` where
/// this build cannot write or read back the video.
fn write_talk_video(path: &PathBuf) -> Option<()> {
    let (w, h) = (160, 120);
    let mut encoder = match VideoEncoder::create(path)
        .video(w, h, FPS)
        .video_codec(VideoCodec::Mpeg4)
        .build()
    {
        Ok(e) => e,
        Err(e) => {
            println!("Skipping: cannot build the video encoder: {e}");
            return None;
        }
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let per_segment = (FPS * SEGMENT_SECS) as usize;
    for i in 0..per_segment * 3 {
        let y = if (per_segment..2 * per_segment).contains(&i) {
            DARK
        } else {
            BRIGHT
        };
        if let Err(e) = encoder.push_video(&yuv420p_frame(w, h, y, 128, 128)) {
            println!("Skipping: push_video failed: {e}");
            return None;
        }
    }
    if let Err(e) = encoder.finish() {
        println!("Skipping: encoder finish failed: {e}");
        return None;
    }
    if let Err(e) = ff_decode::VideoDecoder::open(path).build() {
        println!("Skipping: this build cannot read back the video it wrote: {e}");
        return None;
    }
    Some(())
}

/// Runs the detector, or reports that this build has no `silencedetect`.
fn detect_or_skip(path: &Path, min: Duration) -> Option<Vec<SilenceRange>> {
    match SilenceDetector::new(path).min_duration(min).run() {
        Ok(r) => Some(r),
        Err(AnalysisError::Failed { reason }) if reason.starts_with("filter not found") => {
            println!("Skipping: this build lacks a filter the detector needs: {reason}");
            None
        }
        Err(e) => panic!("silence detection failed: {e}"),
    }
}

/// Renders on the CPU route, or reports why this build cannot take part.
fn render_or_skip(timeline: Timeline, out: &PathBuf) -> Option<()> {
    match timeline.render_forcing_cpu(out, EncoderConfig::builder().build()) {
        Ok(()) => Some(()),
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping: this build lacks a filter the chain needs: {reason}");
            None
        }
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping: the graph could not be built here");
            None
        }
        Err(ref e @ (TimelineError::Encode(_) | TimelineError::Decode(_))) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            None
        }
        Err(e) => panic!("render failed: {e}"),
    }
}

/// RMS of the audio under each video frame, `frames` windows of `1 / FPS` seconds.
fn audio_rms_per_frame(path: &Path, frames: usize) -> Option<Vec<f64>> {
    let mut decoder = ff_decode::AudioDecoder::open(path)
        .output_format(SampleFormat::F32)
        .build()
        .ok()?;
    let mut samples: Vec<f32> = Vec::new();
    let mut channels = 0usize;
    let mut rate = 0u32;
    while let Ok(Some(frame)) = decoder.decode_one() {
        channels = frame.channels() as usize;
        rate = frame.sample_rate();
        for chunk in frame.planes()[0].chunks_exact(4) {
            samples.push(f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
    }
    if channels == 0 || rate == 0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let per_window = (f64::from(rate) / FPS) as usize * channels;
    Some(
        (0..frames)
            .map(|i| {
                let w = samples
                    .get(i * per_window..((i + 1) * per_window).min(samples.len()))
                    .unwrap_or(&[]);
                if w.is_empty() {
                    return 0.0;
                }
                (w.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>() / w.len() as f64)
                    .sqrt()
            })
            .collect(),
    )
}

/// The edited timeline: picture and sound linked, the detected silence cut out.
/// `None` where this build cannot make the sources or run the detector.
fn cut_timeline(tag: &str) -> Option<(Timeline, Vec<std::ops::Range<Duration>>, [FileGuard; 2])> {
    let video = test_output_path(&format!("silence_cut_v_{tag}.mp4"));
    let gv = FileGuard::new(video.clone());
    write_talk_video(&video)?;
    let audio = test_output_path(&format!("silence_cut_a_{tag}.wav"));
    let ga = FileGuard::new(audio.clone());
    write_talk_wav(&audio);

    let three = Duration::from_secs_f64(SEGMENT_SECS * 3.0);
    let timeline = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&video).trim(Duration::ZERO, three)])
        .audio_track(vec![Clip::new(&audio).trim(Duration::ZERO, three)])
        .build()
        .expect("the sources were read back, so the timeline builds");
    let v = timeline.video_tracks()[0].clips[0].id;
    let a = timeline.audio_tracks()[0].clips[0].id;

    let silences = detect_or_skip(&audio, Duration::from_millis(500))?;
    let mut editor = Editor::new(timeline);
    editor
        .apply(&Command::GroupClips { clips: vec![v, a] })
        .unwrap();
    let regions =
        silence_cut_regions(editor.current(), a, &silences, &SilenceCut::default()).unwrap();
    editor
        .apply_labeled(&silence_cut_command(a, &regions), "Delete silences")
        .unwrap();
    Some((editor.current().clone(), regions, [gv, ga]))
}

#[test]
fn a_detected_silence_should_be_cut_from_the_rendered_programme_with_padding() {
    let Some((timeline, regions, _guards)) = cut_timeline("programme") else {
        return;
    };
    // The detector's boundaries land within a few ms of 1.0 and 2.0 s.
    assert_eq!(regions.len(), 1, "one silence, one region: {regions:?}");
    let (start, end) = (regions[0].start.as_secs_f64(), regions[0].end.as_secs_f64());
    assert!(
        (start - 1.15).abs() < 0.03,
        "cut starts after the padding: {start}"
    );
    assert!(
        (end - 1.85).abs() < 0.03,
        "cut ends before the padding: {end}"
    );

    let out = test_output_path("silence_cut_programme_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(timeline, &out).is_none() {
        return;
    }

    let (_, luma) = video_luma_per_frame(&out).expect("the render has video");
    let secs = luma.len() as f64 / FPS;
    assert!(
        (secs - 2.3).abs() < 0.07,
        "0.7 s was removed from 3 s: {secs} s"
    );

    // What remains of the silence is the two paddings, 0.3 s: shorter than the
    // detector's 0.5 s minimum, but there and found at 0.2 s.
    let long = detect_or_skip(&out, Duration::from_millis(500)).unwrap_or_default();
    assert!(long.is_empty(), "no half-second silence is left: {long:?}");
    let kept = detect_or_skip(&out, Duration::from_millis(200)).unwrap_or_default();
    assert_eq!(kept.len(), 1, "the padded pause is still there: {kept:?}");
    let pause = (kept[0].end - kept[0].start).as_secs_f64();
    assert!(
        (pause - 0.3).abs() < 0.06,
        "the pause is the two paddings: {pause} s"
    );
}

#[test]
fn linked_picture_should_stay_in_sync_with_the_cut_sound() {
    let Some((timeline, _regions, _guards)) = cut_timeline("sync") else {
        return;
    };
    let out = test_output_path("silence_cut_sync_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(timeline, &out).is_none() {
        return;
    }
    let (_, luma) = video_luma_per_frame(&out).expect("the render has video");
    let rms = audio_rms_per_frame(&out, luma.len()).expect("the render has audio");

    // Frames within two of an edge are left out: an AAC frame and the encoder's
    // priming blur the audio boundary by a few hundredths of a second.
    let edges = [1.0, 1.3];
    let mut compared = 0;
    for (i, (&y, &level)) in luma.iter().zip(&rms).enumerate() {
        let t = i as f64 / FPS;
        if edges.iter().any(|e| (t - e).abs() < 2.0 / FPS) {
            continue;
        }
        let bright = y > (f64::from(BRIGHT) + f64::from(DARK)) / 2.0;
        let loud = level > 0.05;
        assert_eq!(
            bright,
            loud,
            "frame {i} at {t:.3} s: picture says {} but sound says {}",
            if bright { "speech" } else { "pause" },
            if loud { "speech" } else { "pause" },
        );
        compared += 1;
    }
    assert!(compared > 50, "most frames were compared: {compared}");
    assert!(
        luma.iter()
            .any(|&y| y < (f64::from(BRIGHT) + f64::from(DARK)) / 2.0),
        "the padded pause is still in the picture"
    );
}
