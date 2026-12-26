//! A timeline's background colour, on both export routes (#1783).
//!
//! The base is 32x64 on a 64x64 canvas and sits at its native size from the
//! top-left, so the right half of the canvas is never covered by it. That half is
//! where the background shows, and where a layer above has nothing beneath it but
//! the background.
//!
//! Every colour here is chromatic, because a grey background and a grey layer
//! cannot tell a per-channel mistake from the right answer.
//!
//! The CPU leg of each test runs on every machine. The GPU leg needs an adapter and
//! the `gpu` feature, and asserts that the render really took the GPU route, since a
//! timeline it declines falls back to the CPU and would compare the CPU with itself.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{BlendMode, Clip, EncoderConfig, Timeline, TimelineError, XfadeTransition};
use ff_format::Color;
use fixtures::{FileGuard, make_source_file, test_output_path};

const SIDE: u32 = 64;
const BACKGROUND: Color = Color::rgb(40, 120, 200);
const BACKGROUND_RGB: [f64; 3] = [40.0, 120.0, 200.0];

/// The largest per-channel difference accepted from the expected colour, which is
/// the yuv420p round trip of the encoder plus a level of rounding on each side.
const TOL: f64 = 6.0;

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

fn clip(path: &Path) -> Clip {
    Clip::new(path).trim(Duration::ZERO, ms(200))
}

/// A 32x64 base whose colour is about rgb(203, 62, 58), and a full-canvas layer of
/// about rgb(33, 228, 61), as the YUV the encoder takes. Sixty frames each, so a
/// transition between two clips of the base has a handle to read.
fn sources(tag: &str) -> Option<(PathBuf, PathBuf, FileGuard, FileGuard)> {
    let base = test_output_path(&format!("bg_{tag}_base.mp4"));
    let over = test_output_path(&format!("bg_{tag}_over.mp4"));
    let guards = (FileGuard::new(base.clone()), FileGuard::new(over.clone()));
    make_source_file(&base, SIDE / 2, SIDE, 30.0, 60, 105, 105, 190)?;
    make_source_file(&over, SIDE, SIDE, 30.0, 60, 145, 84, 54)?;
    Some((base, over, guards.0, guards.1))
}

/// The mean colour of columns `x0..x1` over the middle half of the rows, in frame
/// `n` of `path`.
fn mean(path: &Path, n: usize, x0: usize, x1: usize) -> [f64; 3] {
    let mut decoder = ff_decode::VideoDecoder::open(path)
        .output_format(ff_format::PixelFormat::Rgb24)
        .build()
        .expect("the export decodes");
    let mut frame = None;
    for _ in 0..=n {
        frame = decoder.decode_one().expect("decodes");
    }
    let frame = frame.unwrap_or_else(|| panic!("{} has no frame {n}", path.display()));
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let stride = frame.stride(0).unwrap_or(w * 3);
    let plane = frame.plane(0).expect("a packed plane");
    let mut sums = [0f64; 3];
    let mut count = 0f64;
    for y in h / 4..h * 3 / 4 {
        for x in x0..x1 {
            for (c, sum) in sums.iter_mut().enumerate() {
                *sum += f64::from(plane[y * stride + x * 3 + c]);
            }
            count += 1.0;
        }
    }
    sums.map(|s| s / count)
}

/// The uncovered right half.
fn uncovered(path: &Path, n: usize) -> [f64; 3] {
    mean(path, n, 40, 60)
}

fn assert_near(route: &str, what: &str, got: [f64; 3], want: [f64; 3]) {
    let worst = (0..3).map(|c| (got[c] - want[c]).abs()).fold(0.0, f64::max);
    assert!(
        worst <= TOL,
        "{route}: {what}: got {got:.1?}, want {want:.1?} (worst channel {worst:.1})"
    );
}

/// The CPU route's export of `timeline`, or `None` when this build cannot encode.
fn cpu_render(timeline: Timeline, tag: &str) -> Option<(PathBuf, FileGuard)> {
    let out = test_output_path(&format!("bg_{tag}_cpu.mp4"));
    let guard = FileGuard::new(out.clone());
    match timeline.render_forcing_cpu(&out, EncoderConfig::builder().build()) {
        Ok(()) => Some((out, guard)),
        Err(e @ (TimelineError::Encode(_) | TimelineError::Filter(_))) => {
            println!("Skipping: this build cannot run the CPU route: {e}");
            None
        }
        Err(e) => panic!("CPU render failed: {e}"),
    }
}

/// The GPU route's export of `timeline`, or `None` with no adapter. Panics when the
/// render took the CPU route instead.
#[cfg(feature = "gpu")]
fn gpu_render(timeline: Timeline, tag: &str) -> Option<(PathBuf, FileGuard)> {
    if avio::GpuCompositor::new().is_none() {
        println!("Skipping the GPU leg: no adapter");
        return None;
    }
    let out = test_output_path(&format!("bg_{tag}_gpu.mp4"));
    let guard = FileGuard::new(out.clone());
    // The log is per thread and kept for the whole binary, so only what this render
    // adds is its own.
    fixtures::route::install();
    let before = fixtures::route::taken().len();
    match timeline.render(&out, EncoderConfig::builder().build()) {
        Ok(()) => {}
        Err(e @ (TimelineError::Encode(_) | TimelineError::Filter(_))) => {
            println!("Skipping the GPU leg: this build cannot encode: {e}");
            return None;
        }
        Err(e) => panic!("GPU render failed: {e}"),
    }
    let routes = fixtures::route::taken().split_off(before);
    assert!(
        !routes.is_empty()
            && routes
                .iter()
                .all(|r| r.starts_with("export compositor path=gpu")),
        "the render has to take the GPU route: {routes:?}"
    );
    Some((out, guard))
}

#[cfg(not(feature = "gpu"))]
fn gpu_render(_timeline: Timeline, _tag: &str) -> Option<(PathBuf, FileGuard)> {
    None
}

/// Runs `check` on the CPU export and, where it can run, on the GPU export.
fn on_both_routes(timeline: impl Fn() -> Timeline, tag: &str, check: impl Fn(&str, &Path)) {
    let Some((cpu, _cpu_guard)) = cpu_render(timeline(), tag) else {
        return;
    };
    check("cpu", &cpu);
    if let Some((gpu, _gpu_guard)) = gpu_render(timeline(), tag) {
        check("gpu", &gpu);
    }
}

fn builder() -> avio::TimelineBuilder {
    Timeline::builder()
        .canvas(SIDE, SIDE)
        .frame_rate(30.into())
        .background(BACKGROUND)
}

#[test]
fn a_background_should_fill_the_uncovered_region_on_both_export_routes() {
    let Some((base, _over, _g1, _g2)) = sources("fill") else {
        return;
    };
    let timeline = || builder().video_track(vec![clip(&base)]).build().unwrap();
    on_both_routes(timeline, "fill", |route, path| {
        assert_near(route, "uncovered", uncovered(path, 0), BACKGROUND_RGB);
        assert_near(route, "the base", mean(path, 0, 4, 28), [203.0, 62.0, 58.0]);
    });
}

/// What tells "the background is the backdrop" from "the background is laid under the
/// finished picture": a `Multiply` layer over the uncovered half has to come out as the
/// layer times the background. Laid under afterwards, it would be the black the layer
/// multiplied against.
#[test]
fn a_multiply_layer_over_an_uncovered_region_should_blend_against_the_background() {
    let Some((base, over, _g1, _g2)) = sources("mul") else {
        return;
    };
    let timeline = || {
        builder()
            .video_track(vec![clip(&base)])
            .video_track(vec![clip(&over).with_blend_mode(BlendMode::Multiply)])
            .build()
            .unwrap()
    };
    // rgb(33, 228, 61) * rgb(40, 120, 200) / 255.
    let want = [
        33.0 * 40.0 / 255.0,
        228.0 * 120.0 / 255.0,
        61.0 * 200.0 / 255.0,
    ];
    on_both_routes(timeline, "mul", |route, path| {
        assert_near(
            route,
            "multiply over the background",
            uncovered(path, 0),
            want,
        );
    });
}

/// A dip to black or white covers only what its two clips cover, so the uncovered half
/// keeps showing the background through the whole window. Frame 18 is inside the held
/// colour of a 333 ms window opening at frame 15, where a dip that covered everything
/// would show the dip colour there instead.
#[test]
fn a_dip_transition_should_leave_the_background_showing_where_neither_clip_draws() {
    let Some((base, _over, _g1, _g2)) = sources("dip") else {
        return;
    };
    for kind in [XfadeTransition::FadeBlack, XfadeTransition::FadeWhite] {
        let timeline = || {
            builder()
                .video_track(vec![
                    Clip::new(&base).trim(Duration::ZERO, ms(500)),
                    Clip::new(&base)
                        .trim(ms(500), ms(1000))
                        .offset(ms(500))
                        .with_transition(kind, ms(333)),
                ])
                .build()
                .unwrap()
        };
        on_both_routes(timeline, &format!("dip_{kind:?}"), |route, path| {
            assert_near(
                route,
                &format!("{kind:?} mid-window"),
                uncovered(path, 18),
                BACKGROUND_RGB,
            );
        });
    }
}

/// The background is laid under only the frame handed to the encoder, never under one
/// track's own composite. Laid under the base track's composite, it would give an
/// `In` layer above full coverage, and the layer would show over the uncovered half.
/// GPU only: the CPU route refuses `In`.
#[cfg(feature = "gpu")]
#[test]
fn an_in_layer_over_an_uncovered_region_should_leave_the_background_on_the_gpu_route() {
    let Some((base, over, _g1, _g2)) = sources("in") else {
        return;
    };
    let timeline = builder()
        .video_track(vec![clip(&base)])
        .video_track(vec![clip(&over).with_composite_op(avio::CompositeOp::In)])
        .build()
        .unwrap();
    let Some((gpu, _guard)) = gpu_render(timeline, "in") else {
        return;
    };
    assert_near(
        "gpu",
        "In over the uncovered half",
        uncovered(&gpu, 0),
        BACKGROUND_RGB,
    );
}

#[test]
fn a_translucent_background_should_be_refused_when_the_timeline_is_built() {
    let result = builder()
        .background(Color::rgba(40, 120, 200, 128))
        .video_track(vec![Clip::new("never-opened.mp4")])
        .build();
    assert!(
        matches!(
            result,
            Err(TimelineError::TranslucentBackground { color }) if color.a == 128
        ),
        "a background with alpha 128 must be refused, got {result:?}"
    );
}

/// A project file is read without going through the builder, so a hand-edited one can
/// carry a translucent background; the render refuses it as `build` would have.
#[cfg(feature = "serde")]
#[test]
fn a_translucent_background_in_a_loaded_project_should_be_refused_by_the_render() {
    let timeline = builder()
        .video_track(vec![Clip::new("never-opened.mp4")])
        .build()
        .unwrap();
    let text = avio::Project::new(timeline).to_json_string().unwrap();
    // The background is the first colour the document carries.
    let edited = text.replacen("\"a\": 255", "\"a\": 128", 1);
    assert_ne!(
        edited, text,
        "the document must carry the background's alpha"
    );
    let loaded = avio::Project::from_json_str(&edited)
        .unwrap()
        .into_timeline();
    let out = test_output_path("bg_loaded_translucent.mp4");
    let _guard = FileGuard::new(out.clone());
    let result = loaded.render(&out, EncoderConfig::builder().build());
    assert!(
        matches!(result, Err(TimelineError::TranslucentBackground { color }) if color.a == 128),
        "the render must refuse the translucent background, got {result:?}"
    );
}

/// The preview renders no background yet, so it refuses one rather than play black
/// where the export shows the colour.
#[cfg(feature = "preview")]
#[test]
fn the_preview_should_refuse_a_timeline_with_a_background() {
    let timeline = builder()
        .video_track(vec![Clip::new("never-opened.mp4")])
        .build()
        .unwrap();
    let result = avio::TimelinePlayer::open(&timeline);
    assert!(
        matches!(result, Err(avio::PreviewError::Unsupported { ref reason }) if reason.contains("background")),
        "the preview must refuse the background, got {:?}",
        result.err()
    );
}
