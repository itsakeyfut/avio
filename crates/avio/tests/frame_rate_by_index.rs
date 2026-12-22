//! A variable-frame-rate source read by frame index shows each frame once (#1988).
//!
//! The fixture is a constant-rate file whose video timestamps are rewritten with
//! FFmpeg's `setts` bitstream filter: frames 0 to 9 at 30 fps spacing, 10 to 19 at
//! 15 fps, 20 to 29 at 60 fps, so the probe reports 60 fps. Frame `n` is at luma
//! `20 + 4n`. The renders need the composition graph, which CI's minimal Linux
//! FFmpeg cannot build; they skip on that alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{AudioCodec, VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use ff_format::{AudioFrame, Rational, SampleFormat};
use fixtures::{FileGuard, test_output_path, video_luma_per_frame, yuv420p_frame};

/// The `setts` expression for the uneven spacing; commas escaped for the filter
/// chain's own syntax.
const UNEVEN: &str =
    "setts=ts=round(if(lt(N\\,10)\\,N\\,if(lt(N\\,20)\\,10+2*(N-10)\\,30+(N-20)/2))/(30*TB))";

/// Writes a constant-rate file through `push`, then the variable-rate copy, or
/// `None` where this build cannot.
fn variable_rate(
    tag: &str,
    audio: bool,
    push: impl FnOnce(&mut VideoEncoder),
) -> Option<(PathBuf, FileGuard, FileGuard)> {
    let cfr = test_output_path(&format!("by_index_{tag}_cfr.mp4"));
    let gc = FileGuard::new(cfr.clone());
    let mut builder = VideoEncoder::create(&cfr)
        .video(160, 120, 30.0)
        .video_codec(VideoCodec::Mpeg4);
    if audio {
        builder = builder.audio(48_000, 2).audio_codec(AudioCodec::Aac);
    }
    let mut encoder = match builder.build() {
        Ok(encoder) => encoder,
        Err(e) => {
            println!("Skipping: this build cannot write the source: {e}");
            return None;
        }
    };
    push(&mut encoder);
    encoder.finish().unwrap();
    let vfr = test_output_path(&format!("by_index_{tag}.mp4"));
    let gv = FileGuard::new(vfr.clone());
    if let Err(e) = ff_remux::StreamCopyTrimmer::new(&cfr, 0.0, 10.0, &vfr)
        .video_bsf(UNEVEN)
        .run()
    {
        println!("Skipping: this build cannot rewrite the timestamps: {e}");
        return None;
    }
    if let Err(e) = ff_decode::VideoDecoder::open(&vfr).build() {
        println!("Skipping: this build cannot decode the source: {e}");
        return None;
    }
    Some((vfr, gv, gc))
}

fn counting(tag: &str) -> Option<(PathBuf, FileGuard, FileGuard)> {
    variable_rate(tag, false, |encoder| {
        for n in 0..30u8 {
            encoder
                .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
                .unwrap();
        }
    })
}

/// The clip read at 30 fps, by frame index or by timestamp.
fn clip(src: &PathBuf, by_index: bool) -> Clip {
    let mut clip = Clip::new(src);
    let mut o = clip.reinterpret_frame_rate(Rational::new(30, 1)).unwrap();
    if by_index {
        o = o.by_frame_index();
    }
    clip.interpretation.frame_rate = Some(o);
    clip
}

fn timeline(video: Clip, audio: Option<Clip>) -> Timeline {
    let mut builder = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![video]);
    if let Some(audio) = audio {
        builder = builder.audio_track(vec![audio]);
    }
    builder.build().unwrap()
}

/// Renders on `render`, which may choose the GPU route, or `None` where this build
/// cannot run the composition.
fn render(timeline: Timeline, out: &PathBuf) -> Option<()> {
    match timeline.render(out, EncoderConfig::builder().build()) {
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

fn shown(out: &PathBuf) -> Vec<i64> {
    let (_, luma) = video_luma_per_frame(out).unwrap();
    #[allow(clippy::cast_possible_truncation)]
    luma.iter()
        .map(|&l| ((l - 20.0) / 4.0).round() as i64)
        .collect()
}

#[test]
fn a_variable_rate_source_read_by_index_should_show_each_frame_once() {
    // Mutation: dropping `FrameIndexPts` from the layer keeps the uneven spacing,
    // which repeats frames 0 to 19 and holds the last.
    let Some((src, _g, _gc)) = counting("whole") else {
        return;
    };
    #[cfg(feature = "gpu")]
    fixtures::route::install();
    let out = test_output_path("by_index_whole_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render(timeline(clip(&src, true), None), &out).is_none() {
        return;
    }
    // The GPU route has no index timing, so it has to have declined the clip.
    #[cfg(feature = "gpu")]
    {
        let routes = fixtures::route::taken();
        assert!(
            routes
                .last()
                .is_some_and(|r| r.starts_with("export compositor path=cpu")),
            "a clip placed by index renders on the CPU route: {routes:?}"
        );
    }
    assert_eq!(shown(&out), (0..30).collect::<Vec<i64>>());
}

#[cfg(feature = "gpu")]
#[test]
fn a_source_read_by_index_at_its_own_rate_should_stay_off_the_gpu_route() {
    // Read at the rate it records, the clip plays at speed 1, which the GPU route
    // would take; it has no index timing. Mutation: letting the GPU route skip the
    // index steps shows the frames at their own uneven times.
    if avio::GpuCompositor::new().is_none() {
        return;
    }
    let Some((src, _g, _gc)) = counting("own_rate") else {
        return;
    };
    fixtures::route::install();
    let mut c = Clip::new(&src);
    c.interpretation.frame_rate = Some(
        c.reinterpret_frame_rate(Rational::new(60, 1))
            .unwrap()
            .by_frame_index(),
    );
    let t = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(60.into())
        .video_track(vec![c])
        .build()
        .unwrap();
    let out = test_output_path("by_index_own_rate_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render(t, &out).is_none() {
        return;
    }
    let routes = fixtures::route::taken();
    assert!(
        routes
            .last()
            .is_some_and(|r| r.starts_with("export compositor path=cpu")),
        "a clip placed by index renders on the CPU route: {routes:?}"
    );
    assert_eq!(shown(&out), (0..30).collect::<Vec<i64>>());
}

#[test]
fn an_in_point_on_a_source_read_by_index_should_select_by_index() {
    // The in- and out-points are on the index clock at the file's recorded rate,
    // 60 fps here, so 10/60 s to 20/60 s is frames 10 to 19 whatever their own
    // timestamps. Mutation: shifting the points onto the file's own clock, or
    // trimming before re-timing, selects other frames.
    let Some((src, _g, _gc)) = counting("in_point") else {
        return;
    };
    let mut cut = clip(&src, true);
    cut.in_point = Some(Duration::from_secs_f64(10.0 / 60.0));
    cut.out_point = Some(Duration::from_secs_f64(20.0 / 60.0));
    let out = test_output_path("by_index_in_point_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render(timeline(cut, None), &out).is_none() {
        return;
    }
    assert_eq!(shown(&out), (10..20).collect::<Vec<i64>>());
}

#[test]
fn a_constant_rate_source_should_render_the_same_by_index_as_by_timestamp() {
    let cfr = test_output_path("by_index_cfr_only.mp4");
    let _gc = FileGuard::new(cfr.clone());
    let Ok(mut encoder) = VideoEncoder::create(&cfr)
        .video(160, 120, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .build()
    else {
        println!("Skipping: this build cannot write the source");
        return;
    };
    for n in 0..30u8 {
        encoder
            .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
            .unwrap();
    }
    encoder.finish().unwrap();
    if let Err(e) = ff_decode::VideoDecoder::open(&cfr).build() {
        println!("Skipping: this build cannot decode the source: {e}");
        return;
    }
    let mut seen = Vec::new();
    for by_index in [false, true] {
        let mut c = clip(&cfr, by_index);
        c.in_point = Some(Duration::from_millis(200));
        c.out_point = Some(Duration::from_millis(800));
        let out = test_output_path(&format!("by_index_cfr_{by_index}.mp4"));
        let _go = FileGuard::new(out.clone());
        if render(timeline(c, None), &out).is_none() {
            return;
        }
        seen.push(shown(&out));
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0], (6..24).collect::<Vec<i64>>());
}

/// A constant-rate Matroska file at `fps`, frame `n` at luma `20 + 4n`. Matroska
/// keeps whole milliseconds, a time base coarser than the frames' spacing on the
/// index clock.
fn matroska(tag: &str, fps: f64) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("by_index_{tag}.mkv"));
    let guard = FileGuard::new(path.clone());
    let Ok(mut encoder) = VideoEncoder::create(&path)
        .video(160, 120, fps)
        .video_codec(VideoCodec::Mpeg4)
        .build()
    else {
        println!("Skipping: this build cannot write the source");
        return None;
    };
    for n in 0..30u8 {
        encoder
            .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
            .unwrap();
    }
    encoder.finish().unwrap();
    if let Err(e) = ff_decode::VideoDecoder::open(&path).build() {
        println!("Skipping: this build cannot decode the source: {e}");
        return None;
    }
    Some((path, guard))
}

/// `(fps, timeline rate, first frame)`: in-points on a frame where the placed time
/// in Matroska's millisecond time base falls just below the exact time.
const MKV_CUTS: [(f64, (i32, i32), u32); 3] = [
    (30.0, (30, 1), 11),
    (30_000.0 / 1_001.0, (30_000, 1_001), 7),
    (30_000.0 / 1_001.0, (30_000, 1_001), 13),
];

/// An eight-frame cut from `first`, read by index at the file's own rate.
fn mkv_cut(src: &PathBuf, rate: (i32, i32), first: u32) -> Timeline {
    let mut c = Clip::new(src);
    let file = c.source_interpretation().unwrap().frame_rate.file.unwrap();
    c.interpretation.frame_rate = Some(c.reinterpret_frame_rate(file).unwrap().by_frame_index());
    let at = |n: u32| Duration::from_secs_f64(f64::from(n) / file.as_f64());
    c.in_point = Some(at(first));
    c.out_point = Some(at(first + 8));
    Timeline::builder()
        .canvas(160, 120)
        .frame_rate(Rational::new(rate.0, rate.1))
        .video_track(vec![c])
        .build()
        .unwrap()
}

#[test]
fn an_in_point_on_a_frame_should_keep_that_frame_in_a_coarse_time_base() {
    // Mutation: leaving the placed times to `setpts`, which truncates, puts the
    // in-point frame just before its in-point, and the grid origin then shows the
    // next frame first and holds the last.
    for (fps, rate, first) in MKV_CUTS {
        let Some((src, _g)) = matroska(&format!("cut_{first}"), fps) else {
            return;
        };
        let out = test_output_path(&format!("by_index_mkv_{first}_out.mp4"));
        let _go = FileGuard::new(out.clone());
        if render(mkv_cut(&src, rate, first), &out).is_none() {
            return;
        }
        let first = i64::from(first);
        assert_eq!(
            shown(&out),
            (first..first + 8).collect::<Vec<i64>>(),
            "{fps} fps"
        );
    }
}

/// A 30-frame constant-rate file of one bright frame, for the clip after a cut.
fn bright(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("by_index_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(160, 120, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .build()
        .ok()?;
    for _ in 0..30 {
        encoder
            .push_video(&yuv420p_frame(160, 120, 200, 128, 128))
            .unwrap();
    }
    encoder.finish().unwrap();
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

#[test]
fn a_transition_after_a_clip_read_by_index_to_its_end_should_be_a_hard_cut() {
    // A clip running to its end has nothing past it to blend, on the clock its
    // points are on. Mutation: measuring the handle on the file's own timestamps,
    // which run past the index clock's end, blends the next clip over a frozen
    // last frame.
    let Some((src, _g, _gc)) = counting("handle") else {
        return;
    };
    let Some((next, _gn)) = bright("handle_next") else {
        return;
    };
    let t = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(30.into())
        .video_track(vec![
            clip(&src, true),
            Clip::new(&next)
                .trim(Duration::ZERO, Duration::from_secs(1))
                .offset(Duration::from_secs(1))
                .with_transition(ff_filter::XfadeTransition::Fade, Duration::from_millis(400)),
        ])
        .build()
        .unwrap();
    let out = test_output_path("by_index_handle_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render(t, &out).is_none() {
        return;
    }
    let expected: Vec<i64> = (0..30).chain(std::iter::repeat_n(45, 30)).collect();
    assert_eq!(shown(&out), expected);
}

#[test]
fn frame_times_should_list_every_frame_in_order() {
    let Some((src, _g, _gc)) = counting("times") else {
        return;
    };
    let times = ff_probe::frame_times(&src).unwrap();
    assert_eq!(times.len(), 30);
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    // The uneven spacing the fixture writes: frames 10 to 19 at 15 fps.
    assert_eq!(times[11] - times[10], Duration::from_secs_f64(2.0 / 30.0));
    assert!(matches!(
        ff_probe::frame_times("no_such_file.mp4"),
        Err(ff_probe::ProbeError::FileNotFound { .. })
    ));
}

/// A frame of `samples` stereo samples starting at sample `first`: silence before
/// `onset`, a tone from it.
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

#[test]
fn the_sound_of_a_source_read_by_index_should_be_stretched_with_its_picture() {
    // The re-timed picture lasts 30 frames at 30 fps, one second; on its own clock
    // it spans 1.15 s plus a frame. A tone starting halfway through that span has
    // to start halfway through the second. Mutation: cutting the sound without the
    // stretch plays it at the clip's rate alone, which puts the tone past the end.
    let real_span = 1.15 + 1.0 / 60.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let onset = (real_span / 2.0 * 48_000.0) as usize;
    let Some((src, _g, _gc)) = variable_rate("sound", true, |encoder| {
        for n in 0..30u8 {
            encoder
                .push_video(&yuv420p_frame(160, 120, 20 + 4 * n, 128, 128))
                .unwrap();
        }
        for k in 0..(3 * 48_000 / 2 / 1024) {
            encoder
                .push_audio(&audio_frame(k * 1024, 1024, onset))
                .unwrap();
        }
    }) else {
        return;
    };
    let out = test_output_path("by_index_sound_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render(timeline(clip(&src, true), Some(clip(&src, true))), &out).is_none() {
        return;
    }
    let sound = fixtures::first_sound_secs(&out, 0.1).expect("the export carries the tone");
    assert!(
        (sound - 0.5).abs() < 0.05,
        "the tone starts at {sound:.3} s"
    );
}

#[cfg(feature = "preview")]
mod preview {
    use super::*;
    use std::sync::{Arc, Mutex};

    use avio::{PlayerHandle, TimelinePlayer};
    use ff_preview::FrameSink;

    struct Frames {
        shown: Arc<Mutex<Vec<(i64, Duration)>>>,
        handle: PlayerHandle,
    }

    impl FrameSink for Frames {
        fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, pts: Duration) {
            let sum: u64 = rgba.chunks_exact(4).map(|p| u64::from(p[0])).sum();
            #[allow(clippy::cast_precision_loss)]
            let luma = (sum as f64 / (rgba.len() / 4) as f64) / 1.164 + 16.0;
            #[allow(clippy::cast_possible_truncation)]
            let index = ((luma - 20.0) / 4.0).round() as i64;
            let mut shown = self.shown.lock().unwrap();
            shown.push((index, pts));
            if shown.len() >= 40 {
                self.handle.stop();
            }
        }
    }

    fn preview(t: &Timeline) -> Vec<(i64, Duration)> {
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (mut runner, handle) = TimelinePlayer::open(t).expect("opens");
        runner.set_pacing(avio::Pacing::Unpaced);
        runner.set_sink(Box::new(Frames {
            shown: Arc::clone(&shown),
            handle,
        }));
        runner.run().expect("runs");
        shown.lock().unwrap().clone()
    }

    #[test]
    fn the_preview_should_place_each_frame_of_a_source_read_by_index_in_its_own_slot() {
        // Mutation: leaving the decode buffer on the file's timestamps places the
        // frames unevenly, frame 11 at 800 ms rather than 367 ms.
        let Some((src, _g, _gc)) = counting("preview") else {
            return;
        };
        let shown = preview(&timeline(clip(&src, true), None));
        assert_eq!(shown.len(), 30, "{shown:?}");
        for (n, (index, pts)) in shown.iter().enumerate() {
            assert_eq!(*index, i64::try_from(n).unwrap(), "{shown:?}");
            let slot = Duration::from_secs_f64(n as f64 / 30.0);
            assert!(
                pts.abs_diff(slot) < Duration::from_millis(2),
                "frame {n} at {pts:?}, slot at {slot:?}"
            );
        }
    }

    #[test]
    fn the_preview_should_keep_an_in_point_frame_in_a_coarse_time_base() {
        // Mutation: stamping placed frames in the source's millisecond time base
        // puts the in-point frame just before the in-point, so the preview starts
        // on the next one.
        for (fps, rate, first) in MKV_CUTS {
            let Some((src, _g)) = matroska(&format!("preview_cut_{first}"), fps) else {
                return;
            };
            let shown = preview(&mkv_cut(&src, rate, first));
            let indices: Vec<i64> = shown.iter().map(|f| f.0).collect();
            let first = i64::from(first);
            assert_eq!(
                indices,
                (first..first + 8).collect::<Vec<i64>>(),
                "{fps} fps"
            );
        }
    }

    #[test]
    fn the_preview_should_start_an_in_point_on_a_source_read_by_index_on_its_frame() {
        // Mutation: seeking on the file's own clock starts on frame 6, the one
        // whose own time is 10/60 s.
        let Some((src, _g, _gc)) = counting("preview_in") else {
            return;
        };
        let mut cut = clip(&src, true);
        cut.in_point = Some(Duration::from_secs_f64(10.0 / 60.0));
        cut.out_point = Some(Duration::from_secs_f64(20.0 / 60.0));
        let shown = preview(&timeline(cut, None));
        assert_eq!(shown.first().map(|f| f.0), Some(10), "{shown:?}");
        assert_eq!(shown.first().map(|f| f.1), Some(Duration::ZERO));
    }
}
