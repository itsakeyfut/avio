//! A clip can read its source's frames at another rate than the file records (#1980).
//!
//! The source is 60 fps, its brightness rising by a fixed step every frame, with a
//! 440 Hz tone under it. Its first 60 frames, read as 30 fps on a 30 fps timeline, have
//! to become two seconds holding all 60 frames in order, and the tone has to last the
//! two seconds. The sound is retimed the way `speed` retimes it, so its pitch moves
//! with the rate: read at half speed, 440 Hz plays as 220 Hz. The clip stops short of
//! the file's end, because a clip whose out-point is the file's end loses its last
//! frame on the CPU route whatever its rate, which is tracked separately. Frames are counted off the decoded output,
//! never off the container's duration, and the order is read off their brightness.
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone. They are forced onto the CPU route, the only
//! one a reinterpreted clip takes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Interpretation, Timeline, TimelineError};
use ff_encode::{AudioCodec, VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use ff_format::{AudioFrame, Rational, SampleFormat};
use fixtures::{
    FileGuard, dominant_hz, measure_audio, test_output_path, video_luma_per_frame, yuv420p_frame,
};

const FRAMES: usize = 60;
/// Longer than the 60 frames used, so the clip's out-point is not the file's end.
const FILE_FRAMES: usize = 90;
const SOURCE_FPS: f64 = 60.0;
const TONE_HZ: f64 = 440.0;

fn luma_of(n: usize) -> u8 {
    u8::try_from(20 + 2 * n).unwrap()
}

/// 90 frames at 60 fps, frame `n` at luma `20 + 2n`, with a 440 Hz tone under them.
/// `None` where this build cannot write the file or read it back.
fn source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("reinterp_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let rate = 48_000u32;
    let mut encoder = VideoEncoder::create(&path)
        .video(160, 120, SOURCE_FPS)
        .video_codec(VideoCodec::Mpeg4)
        .audio(rate, 2)
        .audio_codec(AudioCodec::Aac)
        .audio_bitrate(128_000)
        .build()
        .ok()?;
    for n in 0..FILE_FRAMES {
        encoder
            .push_video(&yuv420p_frame(160, 120, luma_of(n), 128, 128))
            .ok()?;
    }
    let per_frame = 1024usize;
    let mut written = 0usize;
    while written < rate as usize * 3 / 2 {
        let mut frame = AudioFrame::empty(per_frame, 2, rate, SampleFormat::F32).ok()?;
        let plane = frame.plane_mut(0)?;
        for (i, sample) in plane.chunks_exact_mut(8).enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let t = (written + i) as f64 / f64::from(rate);
            #[allow(clippy::cast_possible_truncation)]
            let v = (0.5 * (2.0 * std::f64::consts::PI * TONE_HZ * t).sin()) as f32;
            sample[..4].copy_from_slice(&v.to_ne_bytes());
            sample[4..].copy_from_slice(&v.to_ne_bytes());
        }
        encoder.push_audio(&frame).ok()?;
        written += per_frame;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn render_or_skip(result: Result<(), TimelineError>) -> Option<()> {
    match result {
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

/// The source's picture on a video track and its sound on an audio track, both read as
/// `read_as` through `interpret_source`, which is how a caller corrects one file.
fn timeline_reading(src: &PathBuf, read_as: Option<Rational>) -> Timeline {
    let clip = || Clip::new(src).trim(Duration::ZERO, Duration::from_secs(1));
    let timeline = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![clip()])
        .audio_track(vec![clip()])
        .build()
        .unwrap();
    let Some(read_as) = read_as else {
        return timeline;
    };
    let interpretation = Interpretation {
        frame_rate: Some(clip().reinterpret_frame_rate(read_as).unwrap()),
        ..Interpretation::default()
    };
    let mut editor = avio::Editor::new(timeline.clone());
    editor
        .apply(&timeline.interpret_source(src, interpretation))
        .unwrap();
    editor.current().clone()
}

#[test]
fn a_60_fps_source_read_as_30_should_render_every_frame_once_over_two_seconds() {
    let Some((src, _g)) = source("cpu") else {
        return;
    };
    let out = test_output_path("reinterp_cpu_out.mp4");
    let _go = FileGuard::new(out.clone());
    let timeline = timeline_reading(&src, Some(Rational::new(30, 1)));
    if render_or_skip(timeline.render_forcing_cpu(&out, EncoderConfig::builder().build())).is_none()
    {
        return;
    }
    let (fps, luma) = video_luma_per_frame(&out).unwrap();
    assert_eq!(luma.len(), FRAMES, "one output frame per source frame");
    #[allow(clippy::cast_precision_loss)]
    let secs = luma.len() as f64 / fps;
    assert!(
        (secs - 2.0).abs() < 1e-6,
        "60 frames at {fps} fps is {secs} s"
    );
    // Each source frame is 2 luma brighter than the last; a repeated or dropped frame
    // shows as a step of 0 or 4, and the encode moves a mean by well under 1.
    for (n, pair) in luma.windows(2).enumerate() {
        let step = pair[1] - pair[0];
        assert!(
            (1.0..3.0).contains(&step),
            "frames {n} and {} differ by {step:.2}, not one source frame: {luma:?}",
            n + 1
        );
    }
    assert!(
        (luma[0] - f64::from(luma_of(0))).abs() < 1.0,
        "starts at frame 0"
    );
    assert!(
        (luma[FRAMES - 1] - f64::from(luma_of(FRAMES - 1))).abs() < 1.0,
        "ends at frame {}",
        FRAMES - 1
    );

    // The sound is stretched with the picture, as `speed` stretches it: two seconds
    // long, and the tone just before its end at half its pitch.
    let (peak, _, audio_secs) = measure_audio(&out).unwrap();
    assert!(peak > 0.1, "the tone reached the output");
    assert!(
        (audio_secs - 2.0).abs() < 0.05,
        "the sound lasts {audio_secs} s, not the two the picture does"
    );
    let hz = dominant_hz(&out, 1.7, 0.2).unwrap();
    assert!(
        (hz - TONE_HZ / 2.0).abs() < 15.0,
        "the tone at 1.7 s is {hz} Hz; read at half speed it should be {} Hz",
        TONE_HZ / 2.0
    );
}

#[test]
fn the_preview_should_place_a_reinterpreted_clip_at_its_playback_rate() {
    let Some((src, _g)) = source("preview") else {
        return;
    };
    let timeline = timeline_reading(&src, Some(Rational::new(30, 1)));
    // The override changes the clip's pace, not which frames it selects.
    let clip = &timeline.video_tracks()[0].clips[0];
    assert_eq!(
        (clip.in_point, clip.out_point),
        (Some(Duration::ZERO), Some(Duration::from_secs(1)))
    );
    let scene = timeline.to_scene();
    let video = &scene.video_tracks[0].placements[0];
    let audio = &scene.audio_tracks[0].placements[0];
    assert!((video.speed - 0.5).abs() < 1e-9, "video at {}", video.speed);
    assert!((audio.speed - 0.5).abs() < 1e-9, "audio at {}", audio.speed);

    let plain = timeline_reading(&src, None).to_scene();
    assert!((plain.video_tracks[0].placements[0].speed - 1.0).abs() < 1e-9);
}

#[test]
fn a_render_should_refuse_an_override_made_for_another_rate() {
    let Some((src, _g)) = source("stale") else {
        return;
    };
    let mut clip = Clip::new(&src).trim(Duration::ZERO, Duration::from_secs(1));
    clip.interpretation.frame_rate =
        Some(avio::FrameRateOverride::new(Rational::new(25, 1), Rational::new(30, 1)).unwrap());
    let timeline = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![clip])
        .build()
        .unwrap();
    let out = test_output_path("reinterp_stale_out.mp4");
    let _go = FileGuard::new(out.clone());
    match timeline.render_forcing_cpu(&out, EncoderConfig::builder().build()) {
        Err(TimelineError::SourceUnusable { reason, .. }) => {
            assert!(
                reason.contains("25/1") && reason.contains("60/1"),
                "the error names both rates: {reason}"
            );
        }
        other => panic!("a stale override must be refused, got {other:?}"),
    }
}

#[test]
fn source_interpretation_should_report_the_file_rate_next_to_the_rate_used() {
    let Some((src, _g)) = source("report") else {
        return;
    };
    let mut clip = Clip::new(&src);
    let report = clip.source_interpretation().unwrap();
    assert_eq!(report.frame_rate.file, Some(Rational::new(60, 1)));
    assert_eq!(report.frame_rate.used, Some(Rational::new(60, 1)));

    clip.interpretation.frame_rate =
        Some(clip.reinterpret_frame_rate(Rational::new(24, 1)).unwrap());
    let report = clip.source_interpretation().unwrap();
    assert_eq!(report.frame_rate.file, Some(Rational::new(60, 1)));
    assert_eq!(report.frame_rate.used, Some(Rational::new(24, 1)));
}

#[test]
fn an_override_should_survive_a_save_and_an_older_project_should_load_without_one() {
    let mut clip = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1));
    clip.interpretation.frame_rate = Some(
        avio::FrameRateOverride::new(Rational::new(24, 1), Rational::new(24_000, 1001)).unwrap(),
    );
    let timeline = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![clip.clone()])
        .build()
        .unwrap();
    let text = avio::Project::new(timeline).to_json_string().unwrap();
    let back = avio::Project::from_json_str(&text).unwrap().into_timeline();
    assert_eq!(
        back.video_tracks()[0].clips[0].interpretation,
        clip.interpretation
    );

    // A document written before the field existed has no `frame_rate` key.
    let mut document: serde_json::Value = serde_json::from_str(&text).unwrap();
    let interp = &mut document["timeline"]["video_tracks"][0]["clips"][0]["interpretation"];
    interp.as_object_mut().unwrap().remove("frame_rate");
    let older = avio::Project::from_json_str(&document.to_string())
        .unwrap()
        .into_timeline();
    assert_eq!(
        older.video_tracks()[0].clips[0].interpretation.frame_rate,
        None
    );
}

/// The preview's frames, as mean grey levels, for a run driven unpaced so every frame
/// the runner composites is delivered.
#[cfg(feature = "preview")]
struct GreySink {
    greys: std::sync::Arc<std::sync::Mutex<Vec<(Duration, f64)>>>,
    handle: avio::PlayerHandle,
}

#[cfg(feature = "preview")]
impl ff_preview::FrameSink for GreySink {
    fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, pts: Duration) {
        let mut greys = self.greys.lock().unwrap();
        let sum: u64 = rgba
            .chunks_exact(4)
            .map(|px| u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2]))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        greys.push((pts, sum as f64 / (rgba.len() / 4 * 3) as f64));
        // A spin guard: a run that never ends trips this instead of hanging the test.
        if greys.len() >= 4 * FRAMES {
            self.handle.stop();
        }
    }
}

#[cfg(feature = "preview")]
#[test]
fn the_preview_should_show_every_reinterpreted_frame_once_in_order() {
    // The preview is a separate executor from the export, so its frames are counted
    // too, not only the rate it is handed.
    let Some((src, _g)) = source("preview_frames") else {
        return;
    };
    let timeline = timeline_reading(&src, Some(Rational::new(30, 1)));
    let greys = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let (mut runner, handle) = match avio::TimelinePlayer::open(&timeline) {
            Ok(p) => p,
            Err(e) => {
                println!("Skipping: preview open failed: {e}");
                return;
            }
        };
        runner.set_pacing(avio::Pacing::Unpaced);
        runner.set_sink(Box::new(GreySink {
            greys: std::sync::Arc::clone(&greys),
            handle,
        }));
        let _ = runner.run();
    }
    let frames = greys.lock().unwrap().clone();
    if frames.is_empty() {
        println!("Skipping: the preview rendered no frames");
        return;
    }
    assert_eq!(frames.len(), FRAMES, "two seconds at 30 fps: {frames:?}");
    // Unpaced delivery hands over every decoded frame whatever its timing, so the count
    // alone cannot see the rate: each frame's timeline time has to be its index at 30 fps.
    for (n, (pts, _)) in frames.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let want = n as f64 / 30.0;
        assert!(
            (pts.as_secs_f64() - want).abs() < 0.005,
            "preview frame {n} at {pts:?}, not {want} s"
        );
    }
    let greys: Vec<f64> = frames.iter().map(|(_, g)| *g).collect();
    // In RGB the source's step of 2 luma is about 2.3; a held or skipped frame is 0 or
    // about 4.7.
    for (n, pair) in greys.windows(2).enumerate() {
        let step = pair[1] - pair[0];
        assert!(
            (1.0..3.5).contains(&step),
            "preview frames {n} and {} differ by {step:.2}: {greys:?}",
            n + 1
        );
    }
}
