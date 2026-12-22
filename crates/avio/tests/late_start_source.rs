//! A clip is measured from its file's first frame, as a player shows it, on every
//! executor (#1997).
//!
//! The sources are transport streams with their first third cut away, so their first
//! frame sits about half a second into their own clock, as in a recording cut
//! mid-broadcast. Video frame `n` is at luma `20 + 4n`. The renders need the
//! composition graph, which CI's minimal Linux FFmpeg cannot build; they skip on
//! that alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{AudioCodec, VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use ff_format::{AudioFrame, SampleFormat};
use fixtures::{FileGuard, test_output_path, video_luma_per_frame, yuv420p_frame};

/// Cuts the first third of a transport stream at a packet boundary, or `None` where
/// this build cannot decode it.
fn cut_head(full: &PathBuf, tag: &str) -> Option<(PathBuf, FileGuard)> {
    let bytes = std::fs::read(full).unwrap();
    let path = test_output_path(&format!("late_start_{tag}.ts"));
    let guard = FileGuard::new(path.clone());
    std::fs::write(&path, &bytes[bytes.len() / 3 / 188 * 188..]).unwrap();
    if let Err(e) = ff_decode::VideoDecoder::open(&path).build() {
        println!("Skipping: this build cannot decode the source: {e}");
        return None;
    }
    Some((path, guard))
}

/// An encoder for `path`, or `None` where this build has none for these codecs.
fn encoder(path: &PathBuf, audio: bool) -> Option<VideoEncoder> {
    let mut builder = VideoEncoder::create(path)
        .video(160, 120, 30.0)
        .video_codec(VideoCodec::Mpeg4);
    if audio {
        builder = builder.audio(48_000, 2).audio_codec(AudioCodec::Aac);
    }
    match builder.build() {
        Ok(encoder) => Some(encoder),
        Err(e) => {
            println!("Skipping: this build cannot write the source: {e}");
            None
        }
    }
}

/// 45 frames at 30 fps, frame `n` at luma `20 + 4n`, cut to start at frame 15.
fn counting_source(tag: &str) -> Option<(PathBuf, FileGuard, FileGuard)> {
    let full = test_output_path(&format!("late_start_{tag}_full.ts"));
    let gf = FileGuard::new(full.clone());
    let mut encoder = encoder(&full, false)?;
    for n in 0..45u8 {
        encoder
            .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
            .unwrap();
    }
    encoder.finish().unwrap();
    let (path, guard) = cut_head(&full, tag)?;
    Some((path, guard, gf))
}

/// Renders, or `None` where this build cannot run the composition.
fn render(timeline: Timeline, out: &PathBuf, cpu: bool) -> Option<()> {
    let config = EncoderConfig::builder().build();
    let result = if cpu {
        timeline.render_forcing_cpu(out, config)
    } else {
        timeline.render(out, config)
    };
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
        Err(e) => panic!("render failed: {e}"),
    }
}

/// Fails unless the last export took the GPU route; a GPU case that fell back to
/// the CPU would compare the CPU with itself.
#[cfg(feature = "gpu")]
fn assert_gpu_route(what: &str) {
    let routes = fixtures::route::taken();
    assert!(
        routes
            .last()
            .is_some_and(|r| r.starts_with("export compositor path=gpu")),
        "{what} has to take the GPU route: {routes:?}"
    );
}

fn shown(out: &PathBuf) -> Vec<i64> {
    let (_, luma) = video_luma_per_frame(out).unwrap();
    #[allow(clippy::cast_possible_truncation)]
    luma.iter()
        .map(|&l| {
            if l < 18.0 {
                -1
            } else {
                ((l - 20.0) / 4.0).round() as i64
            }
        })
        .collect()
}

/// `(name, in ms, out ms, first frame shown)`: the whole file, an in-point inside the
/// first half second (before the source's own clock reaches its first frame), and a
/// window from zero.
const CASES: [(&str, Option<u64>, Option<u64>, i64); 3] = [
    ("whole", None, None, 15),
    ("early_in", Some(100), Some(600), 18),
    ("from_zero", Some(0), Some(500), 15),
];

fn clip(src: &PathBuf, in_ms: Option<u64>, out_ms: Option<u64>) -> Clip {
    let mut clip = Clip::new(src);
    clip.in_point = in_ms.map(Duration::from_millis);
    clip.out_point = out_ms.map(Duration::from_millis);
    clip
}

fn timeline(clip: Clip) -> Timeline {
    Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![clip])
        .build()
        .unwrap()
}

fn expected(first: i64, in_ms: Option<u64>, out_ms: Option<u64>) -> Vec<i64> {
    let slots = match (in_ms, out_ms) {
        (Some(i), Some(o)) => i64::try_from((o - i) * 30 / 1000).unwrap(),
        _ => 30,
    };
    (first..first + slots).collect()
}

#[test]
fn both_export_routes_should_measure_a_clip_from_its_files_first_frame() {
    // Mutations: trimming on the source's own clock without the shift leaves the
    // window from zero empty on the CPU route; seeking the GPU route without it
    // starts the early in-point on frame 15.
    let Some((src, _g, _gf)) = counting_source("export") else {
        return;
    };
    #[cfg(feature = "gpu")]
    let gpu = avio::GpuCompositor::new().is_some();
    #[cfg(not(feature = "gpu"))]
    let gpu = false;
    #[cfg(feature = "gpu")]
    fixtures::route::install();
    for (name, in_ms, out_ms, first) in CASES {
        for cpu in [true, false] {
            if !cpu && !gpu {
                continue;
            }
            let out = test_output_path(&format!("late_start_{name}_{cpu}.mp4"));
            let _go = FileGuard::new(out.clone());
            if render(timeline(clip(&src, in_ms, out_ms)), &out, cpu).is_none() {
                return;
            }
            #[cfg(feature = "gpu")]
            if !cpu {
                assert_gpu_route(name);
            }
            assert_eq!(
                shown(&out),
                expected(first, in_ms, out_ms),
                "{name}, cpu: {cpu}"
            );
        }
    }
}

#[cfg(feature = "preview")]
mod preview {
    use super::*;
    use std::sync::{Arc, Mutex};

    use avio::{PlayerHandle, TimelinePlayer};
    use ff_preview::FrameSink;

    struct FirstFrame {
        first: Arc<Mutex<Option<(i64, Duration)>>>,
        handle: PlayerHandle,
    }

    impl FrameSink for FirstFrame {
        fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, pts: Duration) {
            let sum: u64 = rgba.chunks_exact(4).map(|p| u64::from(p[0])).sum();
            #[allow(clippy::cast_precision_loss)]
            let red = sum as f64 / (rgba.len() / 4) as f64;
            let luma = red / 1.164 + 16.0;
            #[allow(clippy::cast_possible_truncation)]
            let index = if luma < 18.0 {
                -1
            } else {
                ((luma - 20.0) / 4.0).round() as i64
            };
            self.first.lock().unwrap().get_or_insert((index, pts));
            self.handle.stop();
        }
    }

    #[test]
    fn the_preview_should_start_a_clip_on_the_frame_the_exports_do() {
        // Mutation: seeking and comparing on the model's clock starts the whole clip
        // on background and the early in-point nowhere.
        let Some((src, _g, _gf)) = counting_source("preview") else {
            return;
        };
        for (name, in_ms, out_ms, first) in CASES {
            let slot = Arc::new(Mutex::new(None));
            let (mut runner, handle) =
                TimelinePlayer::open(&timeline(clip(&src, in_ms, out_ms))).expect("opens");
            runner.set_pacing(avio::Pacing::Unpaced);
            runner.set_sink(Box::new(FirstFrame {
                first: Arc::clone(&slot),
                handle,
            }));
            runner.run().expect("runs");
            let got = slot.lock().unwrap().expect("the preview rendered a frame");
            assert_eq!(got, (first, Duration::ZERO), "{name}");
        }
    }
    #[test]
    fn the_preview_should_measure_an_overlay_clip_from_its_files_first_frame() {
        // An overlay clip is opened by its own path. Mutation: leaving its points on
        // the model's clock starts it on frame 15 rather than 18.
        let Some((src, _g, _gf)) = counting_source("overlay") else {
            return;
        };
        let t = Timeline::builder()
            .canvas(160, 120)
            .frame_rate(30.into())
            .video_track(vec![clip(&src, Some(0), Some(500))])
            .video_track(vec![clip(&src, Some(100), Some(600))])
            .build()
            .unwrap();
        let slot = Arc::new(Mutex::new(None));
        let (mut runner, handle) = TimelinePlayer::open(&t).expect("opens");
        runner.set_pacing(avio::Pacing::Unpaced);
        runner.set_sink(Box::new(FirstFrame {
            first: Arc::clone(&slot),
            handle,
        }));
        runner.run().expect("runs");
        let got = slot.lock().unwrap().expect("the preview rendered a frame");
        assert_eq!(got.0, 18, "the overlay covers the canvas");
    }

    struct Frames {
        shown: Arc<Mutex<Vec<i64>>>,
        handle: PlayerHandle,
        scene: Option<ff_preview::Scene>,
    }

    impl FrameSink for Frames {
        fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, _pts: Duration) {
            let sum: u64 = rgba.chunks_exact(4).map(|p| u64::from(p[0])).sum();
            #[allow(clippy::cast_precision_loss)]
            let luma = (sum as f64 / (rgba.len() / 4) as f64) / 1.164 + 16.0;
            #[allow(clippy::cast_possible_truncation)]
            let index = if luma < 18.0 {
                -1
            } else {
                ((luma - 20.0) / 4.0).round() as i64
            };
            let mut shown = self.shown.lock().unwrap();
            shown.push(index);
            if shown.len() == 3
                && let Some(scene) = self.scene.take()
            {
                self.handle.update_scene(scene);
            }
            if shown.len() >= 12 {
                self.handle.stop();
            }
        }
    }

    #[test]
    fn a_layout_update_should_keep_a_late_starting_clip_on_its_frames() {
        // A host pushes the scene again during playback, here unchanged. Mutation:
        // writing the scene's points over the runner's without the file's start
        // moves the clip half a second early mid-play.
        let Some((src, _g, _gf)) = counting_source("update") else {
            return;
        };
        let t = timeline(clip(&src, Some(700), Some(1_200)));
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (mut runner, handle) = TimelinePlayer::open(&t).expect("opens");
        runner.set_pacing(avio::Pacing::Unpaced);
        runner.set_sink(Box::new(Frames {
            shown: Arc::clone(&shown),
            handle,
            scene: Some(t.to_scene()),
        }));
        runner.run().expect("runs");
        let shown = shown.lock().unwrap().clone();
        assert!(shown.len() >= 6, "the preview kept playing: {shown:?}");
        assert_eq!(shown[0], 36, "{shown:?}");
        // The update re-seeks to where play stood, which may show that frame again.
        for pair in shown.windows(2) {
            assert!(
                pair[1] == pair[0] || pair[1] == pair[0] + 1 || pair[1] == 44,
                "frames go on in order across the update: {shown:?}"
            );
        }
    }
}

/// A frame of `samples` stereo samples starting at sample `first`: silence before
/// `onset` samples of the source's own clock, a tone from it.
fn audio_frame(first: usize, samples: usize, onset: usize) -> AudioFrame {
    let mut frame = AudioFrame::empty(samples, 2, 48_000, SampleFormat::F32).unwrap();
    let data = frame.data_mut();
    for i in 0..samples {
        let n = first + i;
        #[allow(clippy::cast_precision_loss)]
        let v: f32 = if n >= onset {
            0.5 * (n as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0).sin()
        } else {
            0.0
        };
        for ch in 0..2 {
            let at = (i * 2 + ch) * 4;
            data[at..at + 4].copy_from_slice(&v.to_ne_bytes());
        }
    }
    frame
}

/// 75 frames at 30 fps with two and a half seconds of sound, cut to start about a
/// third of the way in. Frame `n` is at luma `20 + 2n` until frame 60, which turns
/// bright (200) at two seconds of the source's clock, where a tone starts too.
fn av_source(tag: &str) -> Option<(PathBuf, FileGuard, FileGuard)> {
    let full = test_output_path(&format!("late_start_{tag}_full.ts"));
    let gf = FileGuard::new(full.clone());
    let mut encoder = encoder(&full, true)?;
    for n in 0..75u8 {
        let y = if n >= 60 { 200 } else { 20 + 2 * n };
        encoder
            .push_video(&yuv420p_frame(160, 120, y, 128, 128))
            .unwrap();
    }
    for k in 0..(5 * 48_000 / 2 / 1024) {
        encoder
            .push_audio(&audio_frame(k * 1024, 1024, 2 * 48_000))
            .unwrap();
    }
    encoder.finish().unwrap();
    let (path, guard) = cut_head(&full, tag)?;
    Some((path, guard, gf))
}

#[test]
fn a_late_starting_clip_should_keep_its_sound_with_its_picture() {
    #[cfg(feature = "gpu")]
    fixtures::route::install();
    // The picture turns bright and the tone starts at the same instant of the
    // source's clock, well after the cut, so they have to coincide in the export,
    // on both routes and with a track effect on the sound, which mixes it by another
    // path. Mutations: trimming the sound without the shift moves it by the source's
    // start, about half a second, on either mixing path.
    let Some((src, _g, _gf)) = av_source("av") else {
        return;
    };
    #[cfg(feature = "gpu")]
    let gpu = avio::GpuCompositor::new().is_some();
    #[cfg(not(feature = "gpu"))]
    let gpu = false;
    let (in_point, out_point) = (Some(100), Some(1_600));
    for effect in [false, true] {
        for cpu in [true, false] {
            if !cpu && !gpu {
                continue;
            }
            let mut audio = avio::Track::new(vec![clip(&src, in_point, out_point)]);
            if effect {
                audio = audio.audio_effects(vec![ff_filter::FilterStep::Volume(0.0)]);
            }
            let t = Timeline::builder()
                .canvas(160, 120)
                .frame_rate(30.into())
                .video_track(vec![clip(&src, in_point, out_point)])
                .audio_track_with(audio)
                .build()
                .unwrap();
            let out = test_output_path(&format!("late_start_av_{effect}_{cpu}.mp4"));
            let _go = FileGuard::new(out.clone());
            if render(t, &out, cpu).is_none() {
                return;
            }
            #[cfg(feature = "gpu")]
            if !cpu {
                assert_gpu_route("the clip with sound");
            }
            let picture = fixtures::first_visible_secs(&out, 150.0)
                .expect("the export carries the bright frames");
            let sound = fixtures::first_sound_secs(&out, 0.1).expect("the export carries the tone");
            assert!(
                picture > 0.5,
                "the mark is well into the clip, effect: {effect}, cpu: {cpu}: {picture:.3} s"
            );
            assert!(
                (picture - sound).abs() < 0.05,
                "effect: {effect}, cpu: {cpu}: picture at {picture:.3} s, sound at {sound:.3} s"
            );
        }
    }
}

#[test]
fn a_late_starting_file_with_sound_should_show_the_same_frames_on_both_routes() {
    #[cfg(feature = "gpu")]
    fixtures::route::install();
    // Its sound starts before its picture, so the file's start on the model's
    // clock is ahead of the first picture by whole frames and a fraction. At the
    // timeline's rate both routes keep the whole frames, the first picture covering
    // them, absorb the fraction, and then show each frame once. Mutation: not
    // keeping the whole frames on the GPU route holds the first picture for none.
    #[cfg(feature = "gpu")]
    let gpu = avio::GpuCompositor::new().is_some();
    #[cfg(not(feature = "gpu"))]
    let gpu = false;
    let Some((src, _g, _gf)) = av_source("av_frames") else {
        return;
    };
    let start = ff_probe::open(&src).unwrap().start_time();
    let first_picture = ff_decode::VideoDecoder::open(&src)
        .build()
        .unwrap()
        .decode_one()
        .unwrap()
        .unwrap()
        .timestamp()
        .as_duration();
    // Whole frames of lead, read the way both routes read it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lead = (((first_picture - start).as_secs_f64() + 0.001) * 30.0).floor() as usize;
    assert!(lead >= 1, "the source has to lead with its sound: {lead}");
    let mut seen = Vec::new();
    for cpu in [true, false] {
        if !cpu && !gpu {
            continue;
        }
        let out = test_output_path(&format!("late_start_av_frames_{cpu}.mp4"));
        let _go = FileGuard::new(out.clone());
        if render(timeline(Clip::new(&src)), &out, cpu).is_none() {
            return;
        }
        #[cfg(feature = "gpu")]
        if !cpu {
            assert_gpu_route("the whole clip");
        }
        let (_, luma) = video_luma_per_frame(&out).unwrap();
        #[allow(clippy::cast_possible_truncation)]
        let frames: Vec<i64> = luma
            .iter()
            .map(|&l| {
                if l > 150.0 {
                    60
                } else {
                    ((l - 20.0) / 2.0).round() as i64
                }
            })
            .collect();
        let first = frames[0];
        let expected: Vec<i64> = std::iter::repeat_n(first, lead)
            .chain(first..)
            .take(frames.len())
            .map(|n| n.min(60))
            .collect();
        assert_eq!(frames, expected, "lead {lead}, cpu: {cpu}");
        seen.push(frames);
    }
    if seen.len() == 2 {
        assert_eq!(seen[0], seen[1], "both routes show the same frames");
    }
}

#[test]
fn a_proxied_clip_should_be_cut_on_its_proxys_own_clock() {
    // The picture comes from the proxy, which starts at zero; only the original's
    // clock is half a second in. Mutation: shifting the proxied picture by the
    // original's start cuts the proxy's first half second off.
    let Some((src, _g, _gf)) = counting_source("proxied") else {
        return;
    };
    let proxy = test_output_path("late_start_proxy.mp4");
    let _gp = FileGuard::new(proxy.clone());
    let Some(mut encoder) = encoder(&proxy, false) else {
        return;
    };
    for n in 15..45u8 {
        encoder
            .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
            .unwrap();
    }
    encoder.finish().unwrap();
    let mut proxied = clip(&src, Some(100), Some(600));
    proxied.proxy = Some(proxy);
    let out = test_output_path("late_start_proxied_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render(timeline(proxied), &out, true).is_none() {
        return;
    }
    assert_eq!(shown(&out), (18..33).collect::<Vec<i64>>());
}
