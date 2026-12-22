//! A clip that runs to its file's end keeps its last frame on the CPU route (#1989).
//!
//! The source is 60 frames at 60 fps, frame `n` at luma `20 + 2n`, so a held or lost
//! last frame is visible as a luma that is not `138`. At the file's end the stream ends
//! at the start of its last frame, which `fps` and a retiming `setpts` dropped until the
//! frame was padded with a clone of itself.
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use fixtures::{FileGuard, test_output_path, video_luma_per_frame, yuv420p_frame};

const FRAMES: usize = 60;

fn luma_of(n: usize) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let n = n as f64;
    20.0 + 2.0 * n
}

/// 60 frames at 60 fps, frame `n` at luma `20 + 2n`. `None` where this build cannot
/// write the file or read it back.
fn source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("last_frame_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(160, 120, 60.0)
        .video_codec(VideoCodec::Mpeg4)
        .build()
        .ok()?;
    for n in 0..FRAMES {
        let y = u8::try_from(20 + 2 * n).unwrap();
        encoder
            .push_video(&yuv420p_frame(160, 120, y, 128, 128))
            .ok()?;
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

/// Renders `clip` alone on a `fps` timeline and returns each output frame's luma.
fn render(tag: &str, clip: Clip, fps: i32, cpu: bool) -> Option<Vec<f64>> {
    let out = test_output_path(&format!("last_frame_{tag}_out.mp4"));
    let _go = FileGuard::new(out.clone());
    let timeline = Timeline::builder()
        .canvas(160, 120)
        .frame_rate(fps.into())
        .video_track(vec![clip])
        .build()
        .unwrap();
    let config = EncoderConfig::builder().build();
    let result = if cpu {
        timeline.render_forcing_cpu(&out, config)
    } else {
        timeline.render(&out, config)
    };
    render_or_skip(result)?;
    Some(video_luma_per_frame(&out).unwrap().1)
}

fn assert_ends_on_the_last_frame(label: &str, luma: &[f64]) {
    assert_eq!(luma.len(), FRAMES, "{label}: {luma:?}");
    let last = *luma.last().unwrap();
    assert!(
        (last - luma_of(FRAMES - 1)).abs() < 1.0,
        "{label}: the last slot shows luma {last:.1}, not the last frame's {}: {luma:?}",
        luma_of(FRAMES - 1)
    );
}

#[test]
fn a_clip_cut_at_its_files_end_should_keep_its_last_frame_on_the_cpu_route() {
    // Mutation: dropping the pad before `Fps` holds frame 58 in the last slot.
    let Some((src, _g)) = source("cpu_trim") else {
        return;
    };
    let clip = Clip::new(&src).trim(Duration::ZERO, Duration::from_secs(1));
    let Some(luma) = render("cpu_trim", clip, 60, true) else {
        return;
    };
    assert_ends_on_the_last_frame("trimmed to the end", &luma);
}

#[test]
fn a_retimed_clip_with_no_out_point_should_end_on_its_last_frame() {
    // Mutation: dropping the pad before `Speed` leaves the last slot black.
    let Some((src, _g)) = source("cpu_speed") else {
        return;
    };
    let Some(luma) = render("cpu_speed", Clip::new(&src).with_speed(0.5), 30, true) else {
        return;
    };
    assert_ends_on_the_last_frame("retimed, untrimmed", &luma);
}

#[test]
fn a_retimed_clip_cut_at_its_files_end_should_keep_its_last_frame() {
    let Some((src, _g)) = source("cpu_speed_trim") else {
        return;
    };
    let clip = Clip::new(&src)
        .trim(Duration::ZERO, Duration::from_secs(1))
        .with_speed(0.5);
    let Some(luma) = render("cpu_speed_trim", clip, 30, true) else {
        return;
    };
    assert_ends_on_the_last_frame("retimed, trimmed to the end", &luma);
}

/// Records the route each render on this thread logs, so a test can show which one ran.
/// A clip the GPU route declines falls back to the CPU, and a comparison of the two
/// routes would then compare the CPU with itself.
#[cfg(feature = "gpu")]
mod route {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::thread::ThreadId;

    static ROUTES: Mutex<Option<HashMap<ThreadId, Vec<String>>>> = Mutex::new(None);

    struct Recorder;

    impl log::Log for Recorder {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Info
        }
        fn log(&self, record: &log::Record<'_>) {
            let message = record.args().to_string();
            if message.starts_with("export compositor path=") {
                let mut routes = ROUTES.lock().unwrap();
                routes
                    .get_or_insert_with(HashMap::new)
                    .entry(std::thread::current().id())
                    .or_default()
                    .push(message);
            }
        }
        fn flush(&self) {}
    }

    static RECORDER: Recorder = Recorder;

    pub fn install() {
        // Another test in this binary may have installed it already.
        let _ = log::set_logger(&RECORDER);
        log::set_max_level(log::LevelFilter::Info);
    }

    /// The routes renders on this thread have logged, oldest first.
    pub fn taken() -> Vec<String> {
        ROUTES
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|r| r.get(&std::thread::current().id()).cloned())
            .unwrap_or_default()
    }
}

/// The GPU route takes a unity-speed clip from offset 0; it renders the last frame
/// from its decoder, and the CPU route has to agree with it.
#[cfg(feature = "gpu")]
#[test]
fn the_cpu_and_gpu_routes_should_agree_on_a_clips_last_frame() {
    route::install();
    if avio::GpuCompositor::new().is_none() {
        return;
    }
    let Some((src, _g)) = source("routes") else {
        return;
    };
    let clip = || Clip::new(&src).trim(Duration::ZERO, Duration::from_secs(1));
    let Some(cpu) = render("routes_cpu", clip(), 60, true) else {
        return;
    };
    let Some(gpu) = render("routes_gpu", clip(), 60, false) else {
        return;
    };
    // Mutation: dropping `PadLastFrame` from the GPU route's skipped steps makes it
    // decline the clip, and this fails on the route rather than passing on the CPU.
    let routes = route::taken();
    assert!(
        routes
            .last()
            .is_some_and(|r| r.starts_with("export compositor path=gpu")),
        "the second render has to take the GPU route: {routes:?}"
    );
    assert_ends_on_the_last_frame("cpu", &cpu);
    assert_ends_on_the_last_frame("gpu", &gpu);
}
