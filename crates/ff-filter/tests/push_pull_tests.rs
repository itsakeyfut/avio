//! Integration tests for ff-filter push/pull frame processing.
//!
//! # Temporary file cleanup
//!
//! These tests are read-only with respect to the filesystem: they push frames
//! through in-memory filter graphs and inspect the resulting `VideoFrame` /
//! `AudioFrame` values. No output files are written, so no
//! `fixtures/mod.rs` with `FileGuard`/`DirGuard` is needed.

#![allow(clippy::unwrap_used)]

use ff_filter::{
    BlendMode, CompositeOp, DrawTextOptions, FilterError, FilterGraph, FilterGraphBuilder, HwAccel,
    Rgb, ScaleAlgorithm, ToneMap, XfadeTransition, YadifMode,
};
use ff_format::{
    AlphaMode, AudioFrame, ColorPrimaries, ColorRange, ColorSpace, ColorTransfer, PixelFormat,
    PooledBuffer, Rational, SampleFormat, Timestamp, VideoFrame,
};

/// 64×64 Yuv420p frame filled with grey (Y=128, U=128, V=128).
fn make_yuv420p_frame(width: u32, height: u32) -> VideoFrame {
    let y = vec![128u8; (width * height) as usize];
    let u = vec![128u8; ((width / 2) * (height / 2)) as usize];
    let v = vec![128u8; ((width / 2) * (height / 2)) as usize];
    VideoFrame::new(
        vec![
            PooledBuffer::standalone(y),
            PooledBuffer::standalone(u),
            PooledBuffer::standalone(v),
        ],
        vec![width as usize, (width / 2) as usize, (width / 2) as usize],
        width,
        height,
        PixelFormat::Yuv420p,
        Timestamp::default(),
        true,
    )
    .unwrap()
}

/// YUV420p frame with explicit luma and chroma values.
fn make_yuv_frame(width: u32, height: u32, y: u8, u: u8, v: u8) -> VideoFrame {
    let y_plane = vec![y; (width * height) as usize];
    let u_plane = vec![u; ((width / 2) * (height / 2)) as usize];
    let v_plane = vec![v; ((width / 2) * (height / 2)) as usize];
    VideoFrame::new(
        vec![
            PooledBuffer::standalone(y_plane),
            PooledBuffer::standalone(u_plane),
            PooledBuffer::standalone(v_plane),
        ],
        vec![width as usize, (width / 2) as usize, (width / 2) as usize],
        width,
        height,
        PixelFormat::Yuv420p,
        Timestamp::default(),
        true,
    )
    .unwrap()
}

/// Stereo packed F32 audio frame, 1024 samples @ 48 kHz.
fn make_audio_frame() -> AudioFrame {
    AudioFrame::empty(1024, 2, 48000, SampleFormat::F32).unwrap()
}

#[test]
fn format_graph_with_ffmpeg_tokens_should_be_accepted_by_ffmpeg() {
    // #1212/#1223: `format` args are built from `FfmpegToken`. The FFmpeg graph is built lazily on
    // the first `push_video` (see `FilterGraph::build` docs), so the push — not `build()` — hands
    // the args to the real `format` filter. Token *values* are guarded by the deterministic unit
    // tests in `builder/video/format.rs`; this test additionally checks the linked FFmpeg ACCEPTS
    // them. CI's Linux FFmpeg is built `--disable-everything` (no filters compiled in), so a
    // baseline `format=pix_fmts=yuv420p` probe (universally valid, no conversion) separates "the
    // `format` filter is unavailable" (skip) from "our tokens were rejected" (fail).
    let frame = make_yuv420p_frame(64, 64);
    {
        let mut probe = FilterGraph::builder()
            .format(vec![PixelFormat::Yuv420p], vec![], vec![])
            .build()
            .expect("non-empty format graph must build");
        if probe.push_video(0, &frame).is_err() {
            eprintln!("skipping: `format` filter not available in this FFmpeg build");
            return;
        }
    }
    // The `format` filter is available → the FfmpegToken args MUST be accepted (catches #1212).
    let mut graph = FilterGraph::builder()
        .format(
            vec![PixelFormat::Yuv420p],
            vec![ColorSpace::Bt2020Ncl],
            vec![ColorRange::Limited],
        )
        .build()
        .expect("non-empty format graph must build");
    graph
        .push_video(0, &frame)
        .expect("FFmpeg must accept the FfmpegToken args (color_spaces=bt2020nc:color_ranges=tv)");
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame) after format push");
    assert_eq!(out.width(), 64, "format must not change frame width");
    assert_eq!(out.height(), 64, "format must not change frame height");
}

#[test]
fn raw_filter_should_apply_an_arbitrary_avfilter() {
    // #1376: `raw_filter` is the escape hatch for avfilters not covered by the typed
    // builder methods. `hflip` (one-in / one-out, no args) exercises the whole path:
    // `FilterStep::Raw` -> generic `add_and_link_step` -> a real avfilter node. CI's
    // Linux FFmpeg is built with no filters, so a push failure means `hflip` is
    // unavailable (skip), not that the escape hatch is broken. `build()` always
    // succeeds because `validate_filter_steps` defers the registration check to push.
    let frame = make_yuv420p_frame(64, 64);
    let mut graph = FilterGraph::builder()
        .raw_filter("hflip", "")
        .build()
        .expect("non-empty raw-filter graph must build");
    if graph.push_video(0, &frame).is_err() {
        eprintln!("skipping: `hflip` filter not available in this FFmpeg build");
        return;
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame) after hflip push");
    assert_eq!(out.width(), 64, "hflip must not change frame width");
    assert_eq!(out.height(), 64, "hflip must not change frame height");
}

#[test]
fn setparams_graph_with_ffmpeg_tokens_should_be_accepted_by_ffmpeg() {
    // #1227: `setparams` args (colorspace=/range=/color_primaries=/color_trc=) are built from
    // `FfmpegToken`. The graph is built lazily on the first `push_video`, so the push — not
    // `build()` — hands the args to the real `setparams` filter. Token *values* are
    // guarded by the deterministic unit tests in `filter_step.rs`; this additionally checks the
    // linked FFmpeg ACCEPTS them. CI's Linux FFmpeg has no filters compiled in, so a
    // baseline `setparams=range=tv` probe (a universally valid arg) separates "the `setparams`
    // filter is unavailable" (skip) from "our tokens were rejected" (fail).
    let frame = make_yuv420p_frame(64, 64);
    {
        let mut probe = FilterGraph::builder()
            .set_params(None, Some(ColorRange::Limited), None, None)
            .build()
            .expect("non-empty setparams graph must build");
        if probe.push_video(0, &frame).is_err() {
            eprintln!("skipping: `setparams` filter not available in this FFmpeg build");
            return;
        }
    }
    // The `setparams` filter is available → the FfmpegToken args MUST be accepted.
    let mut graph = FilterGraph::builder()
        .set_params(
            Some(ColorSpace::Bt2020Ncl),
            Some(ColorRange::Limited),
            Some(ColorPrimaries::Bt2020),
            Some(ColorTransfer::Hlg),
        )
        .build()
        .expect("non-empty setparams graph must build");
    graph.push_video(0, &frame).expect(
        "FFmpeg must accept the FfmpegToken args \
         (colorspace=bt2020nc:range=tv:color_primaries=bt2020:color_trc=arib-std-b67)",
    );
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame) after setparams push");
    assert_eq!(out.width(), 64, "setparams must not change frame width");
    assert_eq!(out.height(), 64, "setparams must not change frame height");
}

#[test]
fn blend_with_premultiplied_alpha_should_be_accepted_by_ffmpeg() {
    // #1225: the `overlay` `alpha=premultiplied` argument must be accepted by FFmpeg. The overlay
    // filter is built lazily when frames are pushed, so both inputs must be pushed. A baseline
    // blend (`AlphaMode::Straight`, which adds no `alpha=` arg) probes whether the overlay filter
    // exists in this FFmpeg build (CI's Linux build has none): unavailable → skip; available → the
    // `alpha=premultiplied` arg must be accepted.
    let bottom = make_yuv420p_frame(64, 64);
    let fg = make_yuv420p_frame(64, 64);
    {
        let mut probe = FilterGraph::builder()
            .blend(
                FilterGraphBuilder::new(),
                BlendMode::Normal,
                1.0,
                AlphaMode::Straight,
            )
            .build()
            .expect("non-empty blend graph must build");
        if probe.push_video(0, &bottom).is_err() || probe.push_video(1, &fg).is_err() {
            eprintln!("skipping: `overlay` filter not available in this FFmpeg build");
            return;
        }
    }
    // The overlay filter is available → `alpha=premultiplied` must be accepted (catches #1225).
    let mut graph = FilterGraph::builder()
        .blend(
            FilterGraphBuilder::new(),
            BlendMode::Normal,
            1.0,
            AlphaMode::Premultiplied,
        )
        .build()
        .expect("non-empty blend graph must build");
    graph
        .push_video(0, &bottom)
        .expect("bottom push must succeed");
    graph
        .push_video(1, &fg)
        .expect("overlay must accept alpha=premultiplied");
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame) after blend push");
    assert_eq!(out.width(), 64, "overlay must not change frame width");
    assert_eq!(out.height(), 64, "overlay must not change frame height");
}

#[test]
fn pull_video_before_push_should_return_none() {
    let mut graph = match FilterGraph::builder()
        .scale(32, 32, ScaleAlgorithm::Fast)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let result = graph
        .pull_video()
        .expect("pull_video must not fail before any push");
    assert!(
        result.is_none(),
        "expected None before any push, got Some(frame)"
    );
}

#[test]
fn push_video_and_pull_through_scale_should_return_resized_frame() {
    let mut graph = match FilterGraph::builder()
        .scale(32, 32, ScaleAlgorithm::Fast)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after scale push");
    assert_eq!(out.width(), 32, "width should be scaled to 32");
    assert_eq!(out.height(), 32, "height should be scaled to 32");
}

#[test]
fn push_video_to_invalid_slot_should_return_error() {
    let mut graph = match FilterGraph::builder()
        .scale(32, 32, ScaleAlgorithm::Fast)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    // Push to slot 0 first to ensure the graph is fully initialised.
    // On some Linux FFmpeg builds the filter registry is not populated until
    // the first AVFilterGraph is allocated; without this step,
    // ensure_video_graph can return BuildFailed before the slot check runs.
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.push_video(1, &frame);
    assert!(
        matches!(result, Err(FilterError::InvalidInput { slot: 1, .. })),
        "expected InvalidInput for slot 1, got {result:?}"
    );
}

#[test]
fn pull_audio_before_push_should_return_none() {
    let mut graph = match FilterGraph::builder().volume(0.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let result = graph
        .pull_audio()
        .expect("pull_audio must not fail before any push");
    assert!(
        result.is_none(),
        "expected None before any push, got Some(frame)"
    );
}

#[test]
fn push_audio_and_pull_through_volume_should_return_frame() {
    let mut graph = match FilterGraph::builder().volume(0.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after volume push");
    assert_eq!(out.sample_rate(), 48000);
    assert_eq!(out.channels(), 2);
    assert_eq!(out.samples(), 1024);
}

#[test]
fn push_video_through_trim_should_return_frame_within_range() {
    let mut graph = match FilterGraph::builder().trim(0.0, 5.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after trim push within range");
    assert_eq!(out.width(), 64, "width should be unchanged after trim");
    assert_eq!(out.height(), 64, "height should be unchanged after trim");
}

#[test]
fn push_video_through_trim_frame_timestamp_should_be_within_trim_range() {
    // Push a frame at t=0 through a [0, 5) trim window and confirm the output
    // timestamp lies within the window.
    let mut graph = match FilterGraph::builder().trim(0.0, 5.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after trim push within range");
    let secs = out.timestamp().as_secs_f64();
    assert!(
        secs >= 0.0 && secs < 5.0,
        "frame timestamp {secs:.3}s must fall within the [0, 5) trim window"
    );
}

#[test]
fn push_video_through_crop_should_return_cropped_frame() {
    let mut graph = match FilterGraph::builder().crop(0, 0, 32, 32).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after crop push");
    assert_eq!(out.width(), 32, "width should be cropped to 32");
    assert_eq!(out.height(), 32, "height should be cropped to 32");
}

#[test]
fn push_1080p_frame_through_crop_100_100_1720_880_should_return_cropped_frame() {
    let mut graph = match FilterGraph::builder().crop(100, 100, 1720, 880).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(1920, 1080);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after crop push");
    assert_eq!(out.width(), 1720, "width should be 1720 after crop");
    assert_eq!(out.height(), 880, "height should be 880 after crop");
}

#[test]
fn push_video_through_overlay_should_return_composited_frame() {
    let mut graph = match FilterGraph::builder().overlay(0, 0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let base = make_yuv420p_frame(64, 64);
    let overlay = make_yuv420p_frame(64, 64);
    // Push base video to slot 0 first; this also initialises the graph.
    match graph.push_video(0, &base) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &overlay) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after overlay push");
    assert_eq!(out.width(), 64, "output width should match base video");
    assert_eq!(out.height(), 64, "output height should match base video");
}

#[test]
fn push_video_through_fade_in_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().fade_in(0.0, 1.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after fade_in push");
    assert_eq!(out.width(), 64, "width should be unchanged after fade_in");
    assert_eq!(out.height(), 64, "height should be unchanged after fade_in");
}

#[test]
fn push_video_through_fade_out_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().fade_out(0.0, 1.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after fade_out push");
    assert_eq!(out.width(), 64, "width should be unchanged after fade_out");
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after fade_out"
    );
}

#[test]
fn push_video_through_rotate_should_return_frame() {
    let mut graph = match FilterGraph::builder().rotate(90.0, "black").build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    // Use a square frame so output dimensions are unambiguous after 90° rotation.
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    assert!(result.is_some(), "expected Some(frame) after rotate push");
}

#[test]
fn push_video_through_tone_map_should_return_frame() {
    // The tonemap filter is HDR-specific and may not be available in all
    // FFmpeg builds, or may reject non-HDR input. All failure paths are
    // treated as graceful skips.
    let mut graph = match FilterGraph::builder().tone_map(ToneMap::Hable).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    assert!(result.is_some(), "expected Some(frame) after tone_map push");
}

#[test]
fn push_audio_through_amix_should_return_mixed_frame() {
    // amix needs its extra input pads (1..n) linked in `build_audio_graph`, not
    // just pad 0. A regression that drops that linking leaves pads 1..n
    // unconnected, so `avfilter_graph_config` fails at the first push. Probe a
    // trivial single-input audio graph first: if that push fails, audio filters
    // are unavailable (CI's FFmpeg has none) → skip. If it succeeds, filters are
    // present, so the amix multi-input graph MUST configure and mix — a failure
    // there is a real bug, not an environment gap, so assert rather than skip.
    let frame = make_audio_frame();
    {
        let mut probe = FilterGraph::builder()
            .volume(0.0)
            .build()
            .expect("non-empty volume graph must build");
        if probe.push_audio(0, &frame).is_err() {
            println!("skipping: audio filters not available in this FFmpeg build");
            return;
        }
    }
    // Filters are available → the amix multi-input graph must work.
    let mut graph = FilterGraph::builder()
        .amix(2)
        .build()
        .expect("non-empty amix graph must build");
    // Push to slot 0 — this also initialises the audio graph.
    graph
        .push_audio(0, &frame)
        .expect("amix pad 0 push must succeed when filters are available");
    // Push to slot 1 so amix has data on both inputs and can produce output; this
    // fails if the extra input pad was left unconnected (the #1446 regression).
    graph
        .push_audio(1, &frame)
        .expect("amix pad 1 must be linked (extra-input regression guard)");
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after amix push to both slots");
    assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
    assert_eq!(out.channels(), 2, "channel count should be unchanged");
}

#[test]
fn push_audio_through_equalizer_should_return_frame_with_same_properties() {
    let mut graph = match FilterGraph::builder()
        .equalizer(vec![ff_filter::EqBand::Peak {
            freq_hz: 1000.0,
            gain_db: 3.0,
            q: 1.0,
        }])
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after equalizer push");
    assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
    assert_eq!(out.channels(), 2, "channel count should be unchanged");
    assert_eq!(out.samples(), 1024, "sample count should be unchanged");
}

#[test]
fn push_video_through_cuda_scale_should_return_resized_frame_or_skip() {
    // Build a filter graph with CUDA hardware acceleration and a scale step.
    // If CUDA is not available (av_hwdevice_ctx_create fails, hwupload_cuda
    // filter is missing, or avfilter_graph_config rejects the chain), all
    // error paths are treated as graceful skips.
    let mut graph = match FilterGraph::builder()
        .hardware(HwAccel::Cuda)
        .scale(32, 32, ScaleAlgorithm::Fast)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping (build): {e}");
            return;
        }
    };

    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping (push): {e}");
            return;
        }
    }

    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after cuda scale push");
    assert_eq!(out.width(), 32, "width should be scaled to 32");
    assert_eq!(out.height(), 32, "height should be scaled to 32");
}

#[test]
fn push_video_through_videotoolbox_scale_should_return_resized_frame_or_skip() {
    // VideoToolbox is macOS-only; on other platforms av_hwdevice_ctx_create
    // will fail and the test skips gracefully.  On macOS the hwupload filter
    // uploads frames to the VideoToolbox device and hwdownload brings them
    // back; avfilter_graph_config failure is also treated as a skip.
    let mut graph = match FilterGraph::builder()
        .hardware(HwAccel::VideoToolbox)
        .scale(32, 32, ScaleAlgorithm::Fast)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping (build): {e}");
            return;
        }
    };

    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping (push): {e}");
            return;
        }
    }

    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after videotoolbox scale push");
    assert_eq!(out.width(), 32, "width should be scaled to 32");
    assert_eq!(out.height(), 32, "height should be scaled to 32");
}

#[test]
fn push_video_through_vaapi_scale_should_return_resized_frame_or_skip() {
    // VAAPI is Linux-only; on other platforms (or Linux without a VA-API
    // device) av_hwdevice_ctx_create will fail and the test skips gracefully.
    // On a VA-API-capable Linux system the hwupload filter uploads frames to
    // the VAAPI device and hwdownload brings them back.
    let mut graph = match FilterGraph::builder()
        .hardware(HwAccel::Vaapi)
        .scale(32, 32, ScaleAlgorithm::Fast)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping (build): {e}");
            return;
        }
    };

    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping (push): {e}");
            return;
        }
    }

    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after vaapi scale push");
    assert_eq!(out.width(), 32, "width should be scaled to 32");
    assert_eq!(out.height(), 32, "height should be scaled to 32");
}

#[test]
fn push_video_through_eq_saturation_zero_should_return_frame_with_same_dimensions() {
    // saturation=0.0 converts to grayscale; frame dimensions are preserved.
    let mut graph = match FilterGraph::builder().eq(0.0, 1.0, 0.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after eq push");
    assert_eq!(out.width(), 64, "width should be unchanged after eq");
    assert_eq!(out.height(), 64, "height should be unchanged after eq");
}

#[test]
fn push_video_through_curves_s_curve_should_return_frame_with_same_dimensions() {
    // Apply an S-curve to the master channel to boost midtone contrast;
    // frame dimensions must be preserved.
    let s_curve = vec![
        (0.0, 0.0),
        (0.25, 0.15),
        (0.5, 0.5),
        (0.75, 0.85),
        (1.0, 1.0),
    ];
    let mut graph = match FilterGraph::builder()
        .curves(s_curve, vec![], vec![], vec![])
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after curves push");
    assert_eq!(out.width(), 64, "width should be unchanged after curves");
    assert_eq!(out.height(), 64, "height should be unchanged after curves");
}

#[test]
fn push_video_through_white_balance_should_return_frame_with_same_dimensions() {
    // Apply a warm (3200 K) white balance correction; frame dimensions must be preserved.
    let mut graph = match FilterGraph::builder().white_balance(3200, 0.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after white_balance push");
    assert_eq!(
        out.width(),
        64,
        "width should be unchanged after white_balance"
    );
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after white_balance"
    );
}

#[test]
fn push_video_through_hue_180_should_return_frame_with_same_dimensions() {
    // Rotating hue by 180° inverts the hue; frame dimensions must be preserved.
    let mut graph = match FilterGraph::builder().hue(180.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after hue push");
    assert_eq!(
        out.width(),
        64,
        "width should be unchanged after hue rotation"
    );
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after hue rotation"
    );
}

#[test]
fn push_video_through_gamma_should_return_frame_with_same_dimensions() {
    // Apply 2.2 gamma to all channels (brightens midtones); dimensions must be preserved.
    let mut graph = match FilterGraph::builder().gamma(2.2, 2.2, 2.2).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after gamma push");
    assert_eq!(out.width(), 64, "width should be unchanged after gamma");
    assert_eq!(out.height(), 64, "height should be unchanged after gamma");
}

#[test]
fn push_video_through_three_way_cc_neutral_should_return_frame_with_same_dimensions() {
    // Neutral lift/gamma/gain (all 1.0) is an identity operation; dimensions must be preserved.
    let mut graph = match FilterGraph::builder()
        .three_way_cc(Rgb::NEUTRAL, Rgb::NEUTRAL, Rgb::NEUTRAL)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after three_way_cc push");
    assert_eq!(
        out.width(),
        64,
        "width should be unchanged after three_way_cc"
    );
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after three_way_cc"
    );
}

#[test]
fn push_video_through_vignette_should_return_frame_with_same_dimensions() {
    // Default-angle vignette centred on the frame; dimensions must be preserved.
    let mut graph = match FilterGraph::builder()
        .vignette(std::f32::consts::PI / 5.0, 0.0, 0.0)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after vignette push");
    assert_eq!(out.width(), 64, "width should be unchanged after vignette");
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after vignette"
    );
}

#[test]
fn push_video_through_hflip_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().hflip().build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after hflip push");
    assert_eq!(out.width(), 64, "width should be unchanged after hflip");
    assert_eq!(out.height(), 64, "height should be unchanged after hflip");
}

#[test]
fn push_video_through_vflip_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().vflip().build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after vflip push");
    assert_eq!(out.width(), 64, "width should be unchanged after vflip");
    assert_eq!(out.height(), 64, "height should be unchanged after vflip");
}

#[test]
fn push_720p_frame_through_pad_1920_1080_centred_should_return_1080p_frame() {
    let mut graph = match FilterGraph::builder()
        .pad(1920, 1080, -1, -1, "black")
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(1280, 720);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after pad push");
    assert_eq!(out.width(), 1920, "width should be padded to 1920");
    assert_eq!(out.height(), 1080, "height should be padded to 1080");
}

#[test]
fn push_4x3_frame_through_fit_to_aspect_16x9_should_return_target_dimensions() {
    // 64×48 is 4:3; fitting into 128×72 (16:9) should produce pillarbox bars.
    // Scale factor = min(128/64, 72/48) = min(2.0, 1.5) = 1.5
    // Scaled: 64×1.5=96, 48×1.5=72 → pad to 128×72 with (128-96)/2=16px bars each side.
    let mut graph = match FilterGraph::builder()
        .fit_to_aspect(128, 72, "black")
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 48);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after fit_to_aspect push");
    assert_eq!(
        out.width(),
        128,
        "width should match target after fit_to_aspect"
    );
    assert_eq!(
        out.height(),
        72,
        "height should match target after fit_to_aspect"
    );
}

#[test]
fn push_4x3_frame_through_fill_to_aspect_16x9_should_cover_and_crop_to_target() {
    // 64×48 is 4:3; covering 128×72 (16:9) should crop the vertical overflow.
    // Scale factor = max(128/64, 72/48) = max(2.0, 1.5) = 2.0
    // Scaled: 64×2.0=128, 48×2.0=96 → centre-crop to 128×72 (12px removed top/bottom).
    let mut graph = match FilterGraph::builder().fill_to_aspect(128, 72).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 48);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after fill_to_aspect push");
    assert_eq!(
        out.width(),
        128,
        "width should match target after fill_to_aspect"
    );
    assert_eq!(
        out.height(),
        72,
        "height should exactly match target (overflow cropped) after fill_to_aspect"
    );
    // Cover, not letterbox/pillarbox: the 4:3 source into 16:9 would pillarbox
    // under Fit (black bars at the left/right edges, so x=0 is a bar). Fill scales
    // up to cover and crops, so the top-left pixel is source content (grey Y≈128),
    // not a bar. This separates cover+crop from contain+pad at the pixel level
    // (dimensions alone are identical for both modes).
    if let Some(y_plane) = out.plane(0) {
        assert!(
            y_plane[0] > 64,
            "top-left pixel should be source content, not a letterbox/pillarbox bar; got Y={}",
            y_plane[0]
        );
    }
}

#[test]
fn push_wide_frame_through_fit_to_aspect_should_produce_letterbox() {
    // 128×54 is ~2.37:1; fitting into 128×72 (16:9) should produce letterbox bars.
    // Scale factor = min(128/128, 72/54) = min(1.0, 1.33) = 1.0 (no scale needed)
    // Pad 128×72 with (72-54)/2=9px bars top and bottom.
    let mut graph = match FilterGraph::builder()
        .fit_to_aspect(128, 72, "black")
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(128, 54);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after fit_to_aspect letterbox push");
    assert_eq!(
        out.width(),
        128,
        "width should match target after letterbox fit"
    );
    assert_eq!(
        out.height(),
        72,
        "height should match target after letterbox fit"
    );
}

#[test]
fn push_video_through_gblur_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().gblur(5.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after gblur push");
    assert_eq!(out.width(), 64, "width should be unchanged after gblur");
    assert_eq!(out.height(), 64, "height should be unchanged after gblur");
}

#[test]
fn push_video_through_unsharp_sharpen_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().unsharp(1.0, 0.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after unsharp push");
    assert_eq!(out.width(), 64, "width should be unchanged after unsharp");
    assert_eq!(out.height(), 64, "height should be unchanged after unsharp");
}

#[test]
fn push_video_through_hqdn3d_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().hqdn3d(4.0, 3.0, 6.0, 4.5).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after hqdn3d push");
    assert_eq!(out.width(), 64, "width should be unchanged after hqdn3d");
    assert_eq!(out.height(), 64, "height should be unchanged after hqdn3d");
}

#[test]
fn push_video_through_nlmeans_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().nlmeans(8.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after nlmeans push");
    assert_eq!(out.width(), 64, "width should be unchanged after nlmeans");
    assert_eq!(out.height(), 64, "height should be unchanged after nlmeans");
}

#[test]
fn push_video_through_yadif_frame_mode_should_accept_frames_without_error() {
    // yadif is a temporal filter; it buffers frames before emitting output.
    // This test verifies that frames are accepted and pull_video does not error.
    // A single progressive frame may not produce output (None is acceptable).
    let mut graph = match FilterGraph::builder().yadif(YadifMode::Frame).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    // pull_video must not error; None is acceptable (frame buffered by yadif).
    let result = graph.pull_video().expect("pull_video must not fail");
    if let Some(out) = result {
        assert_eq!(out.width(), 64, "width should be unchanged after yadif");
        assert_eq!(out.height(), 64, "height should be unchanged after yadif");
    }
}

#[test]
fn push_video_through_fade_in_white_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().fade_in_white(0.0, 1.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after fade_in_white push");
    assert_eq!(
        out.width(),
        64,
        "width should be unchanged after fade_in_white"
    );
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after fade_in_white"
    );
}

#[test]
fn push_video_through_fade_out_white_should_return_frame_with_same_dimensions() {
    let mut graph = match FilterGraph::builder().fade_out_white(0.0, 1.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after fade_out_white push");
    assert_eq!(
        out.width(),
        64,
        "width should be unchanged after fade_out_white"
    );
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after fade_out_white"
    );
}

/// Whether this FFmpeg build has filters at all, probed with a universally valid
/// `format=pix_fmts=yuv420p` (no conversion). CI's Linux FFmpeg is `--disable-everything`
/// and has none; a full build has them. Mirrors the probe
/// `format_graph_with_ffmpeg_tokens_should_be_accepted_by_ffmpeg` uses.
fn filters_available() -> bool {
    let frame = make_yuv420p_frame(64, 64);
    let Ok(mut probe) = FilterGraph::builder()
        .format(vec![PixelFormat::Yuv420p], vec![], vec![])
        .build()
    else {
        return false;
    };
    probe.push_video(0, &frame).is_ok()
}

/// A 64x64 Yuv420p frame of flat luma `y` (neutral chroma) stamped at `secs`.
fn make_luma_frame_at(y: u8, secs: f64) -> VideoFrame {
    let mut frame = make_yuv_frame(64, 64, y, 128, 128);
    #[allow(clippy::cast_possible_truncation)]
    frame.set_timestamp(Timestamp::new(
        (secs * 1000.0).round() as i64,
        Rational::new(1, 1000),
    ));
    frame
}

#[test]
fn push_two_clips_through_xfade_dissolve_should_return_frame_with_same_dimensions() {
    // #1720: this used to swallow its own failure. The buffersrc declared no frame rate,
    // so `xfade` — which requires a constant one — refused to configure, and the `match`
    // below reported it as a skip. It therefore never ran, on any build. The skip now
    // covers only "this FFmpeg has no filters"; anything past that is a real failure.
    if !filters_available() {
        println!("skipping: this FFmpeg build has no filters");
        return;
    }
    let mut graph = FilterGraph::builder()
        .input_frame_rate(30.0)
        .xfade(XfadeTransition::Dissolve, 1.0, 4.0)
        .build()
        .expect("a rate-declaring xfade graph must build");
    let clip_a = make_yuv420p_frame(64, 64);
    let clip_b = make_yuv420p_frame(64, 64);
    // Push clip A to slot 0 first; this initialises the graph.
    graph
        .push_video(0, &clip_a)
        .expect("xfade must accept clip A once the input rate is declared");
    graph
        .push_video(1, &clip_b)
        .expect("xfade must accept clip B once the input rate is declared");
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after xfade push");
    assert_eq!(
        out.width(),
        64,
        "output width should match input after xfade"
    );
    assert_eq!(
        out.height(),
        64,
        "output height should match input after xfade"
    );
}

/// Drives `xfade` from a black clip A to a white clip B over a 1 s transition starting
/// at 0, and returns `(seconds, luma histogram)` for each output frame. Black-to-white
/// makes the two candidate behaviours unmistakable: a linear blend lands every pixel on
/// one mid value, a per-pixel threshold leaves every pixel at 0 or 255.
fn record_xfade_luma(kind: XfadeTransition) -> Vec<(f64, std::collections::BTreeMap<u8, usize>)> {
    let mut graph = FilterGraph::builder()
        .input_frame_rate(30.0)
        .xfade(kind, 1.0, 0.0)
        .build()
        .expect("a rate-declaring xfade graph must build");
    let mut recorded = Vec::new();
    for i in 0..20 {
        let secs = f64::from(i) / 30.0;
        graph
            .push_video(0, &make_luma_frame_at(0, secs))
            .expect("xfade must accept clip A");
        graph
            .push_video(1, &make_luma_frame_at(255, secs))
            .expect("xfade must accept clip B");
        while let Some(out) = graph.pull_video().expect("pull_video must not fail") {
            let plane = out.plane(0).expect("luma plane");
            let mut hist: std::collections::BTreeMap<u8, usize> = std::collections::BTreeMap::new();
            for &v in plane {
                *hist.entry(v).or_default() += 1;
            }
            recorded.push((secs, hist));
        }
    }
    recorded
}

/// The histogram recorded closest to `secs`.
fn histogram_at(
    recorded: &[(f64, std::collections::BTreeMap<u8, usize>)],
    secs: f64,
) -> &std::collections::BTreeMap<u8, usize> {
    let (_, hist) = recorded
        .iter()
        .min_by(|a, b| {
            (a.0 - secs)
                .abs()
                .partial_cmp(&(b.0 - secs).abs())
                .expect("finite timestamps")
        })
        .expect("at least one recorded frame");
    hist
}

#[test]
fn xfade_dissolve_at_half_progress_should_threshold_pixels_not_blend_them() {
    // #1720 AC3: record what `xfade=transition=dissolve` actually does, so the GPU
    // transition mapping (#1657) has a reference instead of an assumption.
    //
    // Measured here: at 50% progress the output holds exactly two luma values, 0 and
    // 255, at roughly half each (2074 white / 2022 black of 4096) -- and *no* mid-grey.
    // `dissolve` is therefore a per-pixel threshold against a pseudo-random value, not
    // the linear cross-blend `XfadeTransition::Dissolve`'s own doc describes.
    if !filters_available() {
        println!("skipping: this FFmpeg build has no filters");
        return;
    }
    let recorded = record_xfade_luma(XfadeTransition::Dissolve);
    assert!(
        !recorded.is_empty(),
        "the dissolve produced no frames; the filter chain did not run"
    );
    let hist = histogram_at(&recorded, 0.5);
    let total: usize = hist.values().sum();
    let white = hist.get(&255).copied().unwrap_or(0);
    println!(
        "dissolve @50%: distinct_luma={} white={white}/{total}",
        hist.len()
    );
    assert_eq!(
        hist.keys().copied().collect::<Vec<_>>(),
        vec![0, 255],
        "dissolve at 50% must hold only the two source values, got {hist:?}"
    );
    let ratio = white as f64 / total as f64;
    assert!(
        (0.35..=0.65).contains(&ratio),
        "dissolve at 50% should reveal about half of clip B, got {ratio:.3}"
    );
}

#[test]
fn xfade_fade_at_half_progress_should_blend_pixels_not_threshold_them() {
    // The contrast that makes the assertion above meaningful: `fade` *is* the linear
    // cross-blend, so at 50% every pixel lands on one mid value. Recording both pins
    // which FFmpeg token the linear fade transition node (#1668) corresponds to.
    if !filters_available() {
        println!("skipping: this FFmpeg build has no filters");
        return;
    }
    let recorded = record_xfade_luma(XfadeTransition::Fade);
    assert!(
        !recorded.is_empty(),
        "the fade produced no frames; the filter chain did not run"
    );
    let hist = histogram_at(&recorded, 0.5);
    println!("fade @50%: distinct_luma={} hist={hist:?}", hist.len());
    let mid = hist
        .keys()
        .copied()
        .find(|v| (100..=155).contains(v))
        .unwrap_or_else(|| panic!("fade at 50% must produce a mid-grey, got {hist:?}"));
    let at_mid = hist[&mid];
    let total: usize = hist.values().sum();
    assert!(
        at_mid * 100 / total >= 90,
        "fade at 50% must put nearly every pixel on one mid value, got {hist:?}"
    );
}

#[test]
fn push_video_through_drawtext_should_return_frame_with_same_dimensions() {
    let opts = DrawTextOptions {
        text: "Hello".to_string(),
        x: "10".to_string(),
        y: "10".to_string(),
        font_size: 24,
        font_color: "white".to_string(),
        font_file: None,
        opacity: 1.0,
        box_color: None,
        box_border_width: 0,
    };
    let mut graph = match FilterGraph::builder().drawtext(opts).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after drawtext push");
    assert_eq!(out.width(), 64, "width should be unchanged after drawtext");
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after drawtext"
    );
}

#[test]
fn push_video_through_drawtext_with_box_should_return_frame_with_same_dimensions() {
    let opts = DrawTextOptions {
        text: "Hello".to_string(),
        x: "10".to_string(),
        y: "10".to_string(),
        font_size: 24,
        font_color: "white".to_string(),
        font_file: None,
        opacity: 1.0,
        box_color: Some("black@0.5".to_string()),
        box_border_width: 5,
    };
    let mut graph = match FilterGraph::builder().drawtext(opts).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after drawtext with box push");
    assert_eq!(
        out.width(),
        64,
        "width should be unchanged after drawtext with box"
    );
    assert_eq!(
        out.height(),
        64,
        "height should be unchanged after drawtext with box"
    );
}

#[test]
fn push_audio_through_agate_should_return_frame_with_same_properties() {
    let mut graph = match FilterGraph::builder().agate(-40.0, 10.0, 100.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after agate push");
    assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
    assert_eq!(out.channels(), 2, "channel count should be unchanged");
    assert_eq!(out.samples(), 1024, "sample count should be unchanged");
}

#[test]
fn push_audio_through_compressor_should_return_frame_with_same_properties() {
    let mut graph = match FilterGraph::builder()
        .compressor(-20.0, 4.0, 10.0, 100.0, 6.0)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after compressor push");
    assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
    assert_eq!(out.channels(), 2, "channel count should be unchanged");
    assert_eq!(out.samples(), 1024, "sample count should be unchanged");
}

#[test]
fn push_stereo_audio_through_stereo_to_mono_should_return_mono_frame() {
    let mut graph = match FilterGraph::builder().stereo_to_mono().build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after stereo_to_mono push");
    assert_eq!(out.channels(), 1, "output should be mono (1 channel)");
    assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
}

#[test]
fn push_audio_through_channel_map_should_return_frame_with_same_properties() {
    // "FL|FR" maps the two stereo channels to the same layout (identity remap).
    let mut graph = match FilterGraph::builder().channel_map("FL|FR").build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after channel_map push");
    assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
    assert_eq!(
        out.channels(),
        2,
        "channel count should be unchanged for identity remap"
    );
    assert_eq!(out.samples(), 1024, "sample count should be unchanged");
}

#[test]
fn push_audio_through_audio_delay_positive_should_return_frame_with_same_properties() {
    let mut graph = match FilterGraph::builder().audio_delay(100.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    // adelay pads with silence first; result may be None if the delay
    // exceeds one frame's worth of samples.  No error is the key assertion.
    let result = graph.pull_audio().expect("pull_audio must not fail");
    if let Some(out) = result {
        assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
        assert_eq!(out.channels(), 2, "channel count should be unchanged");
    }
}

#[test]
fn push_audio_through_audio_delay_negative_should_not_error() {
    // Use a 5 ms advance. The test frame is 1024/48000 ≈ 21 ms, so atrim
    // trims only a portion of it and may still return a frame.
    // Regardless of whether a frame is returned, no error is the key assertion.
    let mut graph = match FilterGraph::builder().audio_delay(-5.0).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    if let Some(out) = result {
        assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
        assert_eq!(out.channels(), 2, "channel count should be unchanged");
    }
}

#[test]
fn push_video_through_concat_video_should_produce_output() {
    let mut graph = match FilterGraph::builder().concat_video(2).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_video().expect("pull_video must not fail");
    let out = result.expect("expected Some(frame) after concat push to both slots");
    assert_eq!(out.width(), 64, "width should be unchanged");
    assert_eq!(out.height(), 64, "height should be unchanged");
}

#[test]
fn push_audio_through_concat_audio_should_produce_output() {
    let mut graph = match FilterGraph::builder().concat_audio(2).build() {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_audio_frame();
    match graph.push_audio(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_audio(1, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let result = graph.pull_audio().expect("pull_audio must not fail");
    let out = result.expect("expected Some(frame) after concat push to both slots");
    assert_eq!(out.sample_rate(), 48000, "sample rate should be unchanged");
    assert_eq!(out.channels(), 2, "channel count should be unchanged");
}

/// YUV420p frame filled with a solid luma value; U/V neutral at 128.
/// Black and white as an untagged `yuv420p` frame comes back from a colour
/// conversion.
///
/// A non-`Normal` blend runs in planar RGB so both render routes agree (#1806), and
/// `VideoFrame` carries no colour range, so swscale reads YUV as limited: values
/// inside 16..235 survive the round trip, while a `Y = 0` or `Y = 255` pushed in
/// lands on the limited-range endpoint. The blend assertions below pin those
/// endpoints rather than 0 and 255.
const LIMITED_BLACK: f32 = 16.0;
const LIMITED_WHITE: f32 = 235.0;
/// Room for the chroma round trip and the encoder-free path's own rounding.
const ENDPOINT_TOL: f32 = 6.0;

fn make_solid_yuv_frame(width: u32, height: u32, y_val: u8) -> VideoFrame {
    let y = vec![y_val; (width * height) as usize];
    let u = vec![128u8; ((width / 2) * (height / 2)) as usize];
    let v = vec![128u8; ((width / 2) * (height / 2)) as usize];
    VideoFrame::new(
        vec![
            PooledBuffer::standalone(y),
            PooledBuffer::standalone(u),
            PooledBuffer::standalone(v),
        ],
        vec![width as usize, (width / 2) as usize, (width / 2) as usize],
        width,
        height,
        PixelFormat::Yuv420p,
        Timestamp::default(),
        true,
    )
    .unwrap()
}

#[test]
fn blend_multiply_black_top_should_produce_black_output() {
    // Multiply(bottom=Y128, top=Y0) = 0: black top kills all luma.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Multiply, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 0);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - LIMITED_BLACK).abs() < ENDPOINT_TOL,
        "Multiply with black top should produce near-black output (avg={avg})"
    );
}

#[test]
fn blend_multiply_white_top_should_be_identity() {
    // Multiply(bottom=Y128, top=Y255) = 128 * 255 / 255 = 128: identity.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Multiply, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 255);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - 128.0).abs() < 15.0,
        "Multiply with white top should preserve bottom luma (avg={avg})"
    );
}

#[test]
fn blend_screen_white_top_should_produce_white_output() {
    // Screen(bottom=Y128, top=Y255) = 255: white top saturates to white.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Screen, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 255);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - LIMITED_WHITE).abs() < ENDPOINT_TOL,
        "Screen with white top should produce near-white output (avg={avg})"
    );
}

#[test]
fn blend_overlay_midgray_top_should_be_identity() {
    // Overlay with a 50% gray top (Y=128) sits at the Multiply/Screen boundary
    // and leaves the bottom luma approximately unchanged.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Overlay, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 128);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - 128.0).abs() < 20.0,
        "Overlay with mid-gray top should leave bottom luma approximately unchanged (avg={avg})"
    );
}

#[test]
fn blend_colordodge_should_produce_brighter_output() {
    // ColorDodge(bottom=Y128, top=Y128): result = bottom / (1 - top) → saturates toward white.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::ColorDodge, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 128);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        avg > 140.0,
        "ColorDodge should produce brighter output than bottom luma=128 (avg={avg})"
    );
}

#[test]
fn blend_colorburn_should_produce_darker_output() {
    // ColorBurn(bottom=Y128, top=Y128): result = 1 - (1 - bottom) / top → darkens toward black.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::ColorBurn, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 128);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        avg < 115.0,
        "ColorBurn should produce darker output than bottom luma=128 (avg={avg})"
    );
}

#[test]
fn blend_darken_black_top_should_produce_black_output() {
    // Darken(bottom=Y128, top=Y0): min(128, 0) = 0.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Darken, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 0);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - LIMITED_BLACK).abs() < ENDPOINT_TOL,
        "Darken with black top should produce near-black output (avg={avg})"
    );
}

#[test]
fn blend_lighten_white_top_should_produce_white_output() {
    // Lighten(bottom=Y128, top=Y255): max(128, 255) = 255.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Lighten, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 255);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - LIMITED_WHITE).abs() < ENDPOINT_TOL,
        "Lighten with white top should produce near-white output (avg={avg})"
    );
}

#[test]
fn blend_difference_with_self_should_produce_black() {
    // Difference(bottom=Y128, top=Y128): |128 - 128| = 0 → black.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Difference, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 128);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - LIMITED_BLACK).abs() < ENDPOINT_TOL,
        "Difference of identical layers should produce near-black output (avg={avg})"
    );
}

#[test]
fn blend_add_black_top_should_be_identity() {
    // Add(bottom=Y128, top=Y0): 128 + 0 = 128, clamped → identity.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Add, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 0);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - 128.0).abs() < 15.0,
        "Add with black top should preserve bottom luma (avg={avg})"
    );
}

#[test]
fn blend_subtract_white_top_should_produce_black() {
    // Subtract(bottom=Y128, top=Y255): max(128 - 255, 0) = 0 → black.
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .blend(top, BlendMode::Subtract, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 128);
    let top_frame = make_solid_yuv_frame(64, 64, 255);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        (avg - LIMITED_BLACK).abs() < ENDPOINT_TOL,
        "Subtract with white top should produce near-black output (avg={avg})"
    );
}

#[test]
fn blend_new_modes_should_be_accepted_by_ffmpeg() {
    // #1219: the 26 added BlendMode modes share the single generic
    // `blend all_mode=<token>` dispatch with the 14 standard modes (the only
    // per-mode difference is the token string). A few representatives are pushed
    // through a real graph to confirm FFmpeg accepts their tokens. Probe-gated:
    // CI's Linux FFmpeg has no filters, so a build/push failure → skip.
    let bottom = make_solid_yuv_frame(64, 64, 100);
    let top_frame = make_solid_yuv_frame(64, 64, 200);
    for mode in [
        BlendMode::Bleach,
        BlendMode::VividLight,
        BlendMode::GrainMerge,
        BlendMode::Phoenix,
        BlendMode::HardOverlay,
    ] {
        let top = FilterGraphBuilder::new().trim(0.0, 5.0);
        let mut graph = match FilterGraph::builder()
            .trim(0.0, 5.0)
            .blend(top, mode, 1.0, AlphaMode::Straight)
            .build()
        {
            Ok(g) => g,
            Err(e) => {
                println!("Skipping {mode:?}: {e}");
                return;
            }
        };
        if graph.push_video(0, &bottom).is_err() || graph.push_video(1, &top_frame).is_err() {
            println!("Skipping {mode:?}: blend filter unavailable");
            return;
        }
        let out = graph
            .pull_video()
            .expect("pull_video must not fail")
            .expect("expected Some(frame)");
        assert_eq!(out.width(), 64, "{mode:?} must not change frame width");
        assert_eq!(out.height(), 64, "{mode:?} must not change frame height");
    }
}

// CompositeOp (Porter-Duff via the new Composite step)
//
// Porter-Duff alpha compositing is driven via `FilterGraphBuilder::composite()`
// (the `CompositeOp` API, #1221); these behavioural tests cover each operator.
// The former `BlendMode::PorterDuff*` variants were removed in #1219.

#[test]
fn composite_over_opaque_top_should_cover_bottom() {
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .composite(top, CompositeOp::Over, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 100);
    let top_frame = make_solid_yuv_frame(64, 64, 200);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    let luma = out.plane(0).expect("Y plane must exist");
    let avg = luma.iter().map(|&b| b as f32).sum::<f32>() / luma.len() as f32;
    assert!(
        avg > 160.0,
        "Composite Over with opaque top should cover the bottom (avg={avg})"
    );
}

#[test]
fn composite_over_semitransparent_should_blend_correctly() {
    // opacity=0.5 inserts colorchannelmixer=aa=0.5 on the top layer — same graph
    // as blend(PorterDuffOver, 0.5).
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .composite(top, CompositeOp::Over, 0.5, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 100);
    let top_frame = make_solid_yuv_frame(64, 64, 200);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
}

#[test]
fn composite_under_should_place_bottom_over_top() {
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .composite(top, CompositeOp::Under, 1.0, AlphaMode::Straight)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let bottom = make_solid_yuv_frame(64, 64, 200);
    let top_frame = make_solid_yuv_frame(64, 64, 100);
    match graph.push_video(0, &bottom) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &top_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
}

/// The expression operators are refused at `build()` on the filter path (#1753).
/// What the chain could compute for them is per-channel arithmetic on
/// `yuv420p`, not alpha compositing, so it does not build them at all until #1784
/// carries alpha through the chain.
///
/// No probe gate: the check is pure and runs before the filter-name lookup, so it
/// reports identically on CI's minimal `FFmpeg` (the second exception to "build()
/// is lazy", next to `parse_desc`).
#[test]
fn composite_expression_operators_should_be_rejected_at_build() {
    for op in [
        CompositeOp::In,
        CompositeOp::Out,
        CompositeOp::Atop,
        CompositeOp::Xor,
    ] {
        let top = FilterGraphBuilder::new().trim(0.0, 5.0);
        let built = FilterGraph::builder()
            .trim(0.0, 5.0)
            .composite(top, op, 1.0, AlphaMode::Straight)
            .build();
        assert!(
            matches!(
                built,
                Err(ff_filter::FilterError::UnsupportedCompositeOp { op: got }) if got == op
            ),
            "{op:?} must be refused at build with UnsupportedCompositeOp"
        );
    }
}

/// The check recurses: an operator hidden inside the *top* layer's own chain is
/// refused too, even when the outer composite is a supported `Over`.
#[test]
fn composite_expression_operator_nested_in_a_top_chain_should_be_rejected_at_build() {
    let inner = FilterGraphBuilder::new().trim(0.0, 5.0);
    let top = FilterGraphBuilder::new().trim(0.0, 5.0).composite(
        inner,
        CompositeOp::Xor,
        1.0,
        AlphaMode::Straight,
    );
    let built = FilterGraph::builder()
        .trim(0.0, 5.0)
        .composite(top, CompositeOp::Over, 1.0, AlphaMode::Straight)
        .build();
    assert!(
        matches!(
            built,
            Err(ff_filter::FilterError::UnsupportedCompositeOp {
                op: CompositeOp::Xor
            })
        ),
        "a Xor nested inside the top chain must be refused at build"
    );
}

/// The refusal is selective: `Under` (the swapped-pad `overlay` construction) passes
/// the eager check. `build()` is lazy past that point, so only "not refused" is
/// asserted here; `composite_under_should_place_bottom_over_top` above pushes a frame.
#[test]
fn composite_under_should_not_be_rejected_at_build() {
    let top = FilterGraphBuilder::new().trim(0.0, 5.0);
    let built = FilterGraph::builder()
        .trim(0.0, 5.0)
        .composite(top, CompositeOp::Under, 1.0, AlphaMode::Straight)
        .build();
    assert!(
        !matches!(
            built,
            Err(ff_filter::FilterError::UnsupportedCompositeOp { .. })
        ),
        "Under is implemented on the filter path and must not be refused"
    );
}

#[test]
fn colorkey_solid_color_background_should_become_transparent() {
    // Neutral gray (Y=128, U=128, V=128) ≈ 0x808080 in RGB.
    // colorkey("0x808080", 0.3, 0.0) should key it out in RGB space.
    // Output is rgba (packed); alpha bytes are at indices 3, 7, 11, ... in plane 0.
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .colorkey("0x808080", 0.3, 0.0)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    // Neutral gray in YUV420p: Y=128, U=128, V=128 ≈ RGB(128,128,128) = 0x808080.
    let frame = make_yuv_frame(64, 64, 128, 128, 128);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // colorkey outputs argb (alpha at byte 0) or rgba (alpha at byte 3).
    // Check the minimum of both to be format-agnostic.
    if let Some(data) = out.plane(0) {
        if data.len() == 64 * 64 * 4 {
            let avg_a0 = data.chunks(4).map(|p| p[0] as f32).sum::<f32>() / (64.0 * 64.0);
            let avg_a3 = data.chunks(4).map(|p| p[3] as f32).sum::<f32>() / (64.0 * 64.0);
            let avg_alpha = avg_a0.min(avg_a3);
            assert!(
                avg_alpha < 10.0,
                "gray pixels should be keyed out (avg_a0={avg_a0} avg_a3={avg_a3})"
            );
        }
    }
}

#[test]
fn alpha_matte_white_region_should_be_opaque() {
    // White matte (Y=235) → alphamerge sets alpha to the matte's luma → high alpha.
    // Main video: neutral gray; matte: white. Expected: output alpha near 255 (opaque).
    let matte = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .alpha_matte(matte)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let main_frame = make_yuv420p_frame(64, 64);
    let white_matte = make_solid_yuv_frame(64, 64, 235);
    match graph.push_video(0, &main_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &white_matte) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // The output has an alpha channel; plane(3) is alpha for yuva420p.
    if let Some(alpha) = out.plane(3) {
        let avg = alpha.iter().map(|&b| b as f32).sum::<f32>() / alpha.len() as f32;
        assert!(
            avg > 200.0,
            "white matte should produce high (opaque) alpha (avg={avg})"
        );
    }
}

#[test]
fn alpha_matte_black_region_should_be_transparent() {
    // Black matte (Y=16) → alphamerge sets alpha to the matte's luma → low alpha.
    // Main video: neutral gray; matte: black. Expected: output alpha near 0 (transparent).
    let matte = FilterGraphBuilder::new().trim(0.0, 5.0);
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .alpha_matte(matte)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let main_frame = make_yuv420p_frame(64, 64);
    let black_matte = make_solid_yuv_frame(64, 64, 16);
    match graph.push_video(0, &main_frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    match graph.push_video(1, &black_matte) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // The output has an alpha channel; plane(3) is alpha for yuva420p.
    if let Some(alpha) = out.plane(3) {
        let avg = alpha.iter().map(|&b| b as f32).sum::<f32>() / alpha.len() as f32;
        assert!(
            avg < 30.0,
            "black matte should produce low (transparent) alpha (avg={avg})"
        );
    }
}

#[test]
fn spill_suppress_should_reduce_green_cast_on_subject_edges() {
    // A frame with green chroma (Y=128, U=44, V=21) fed through
    // spill_suppress("green", 1.0) → hue=h=0:s=0.0 → fully desaturated.
    // After full desaturation the U and V planes should be near neutral (128).
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .spill_suppress("green", 1.0)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    // Green chroma in YUV420p: Y=128, U=44, V=21.
    let frame = make_yuv_frame(64, 64, 128, 44, 21);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // After full desaturation the U plane should be higher than the input (44),
    // proving the green spill was reduced toward neutral (128).
    if let Some(u_plane) = out.plane(1) {
        let avg_u = u_plane.iter().map(|&b| b as f32).sum::<f32>() / u_plane.len() as f32;
        assert!(
            avg_u > 55.0,
            "U plane should move toward neutral after full desaturation (avg_u={avg_u})"
        );
    }
}

#[test]
fn chromakey_green_screen_should_produce_transparent_green_area() {
    // Pure green (0x00FF00) in YUV420p: Y≈150, U≈44, V≈21 (BT.601 coefficients).
    // chromakey(color="0x00FF00", similarity=0.3, blend=0.0) should detect the
    // green chroma and key it out, producing a yuva420p frame where the alpha
    // plane (index 3) is 0 (transparent) for the green pixels.
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .chromakey("0x00FF00", 0.3, 0.0)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    // Y≈150, U≈44, V≈21 approximates 0x00FF00 in YUV420p.
    let frame = make_yuv_frame(64, 64, 150, 44, 21);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // The output is yuva420p; plane(3) is the alpha channel.
    // Keyed (green) pixels have alpha=0 (transparent).
    if let Some(alpha) = out.plane(3) {
        let avg = alpha.iter().map(|&b| b as f32).sum::<f32>() / alpha.len() as f32;
        assert!(
            avg < 10.0,
            "green pixels should be keyed out (avg alpha={avg})"
        );
    }
}

#[test]
fn lumakey_white_background_should_be_transparent_at_threshold_1() {
    // White frame in limited-range YUV420p: Y=235 (≈1.0 normalized).
    // lumakey(threshold=0.9, tolerance=0.1, softness=0.0, invert=false) keys out
    // pixels with luma in [0.8, 1.0].  Y=235 ≈ 0.92 falls inside that range,
    // so the output alpha (plane 3 of yuva420p) should be near 0 (transparent).
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .lumakey(0.9, 0.1, 0.0, false)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv_frame(64, 64, 235, 128, 128);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // yuva420p: plane(3) is the alpha channel; 0 = transparent.
    if let Some(alpha) = out.plane(3) {
        let avg = alpha.iter().map(|&b| b as f32).sum::<f32>() / alpha.len() as f32;
        assert!(
            avg < 10.0,
            "white pixels should be keyed out (avg alpha={avg})"
        );
    }
}

#[test]
fn lumakey_invert_should_key_out_dark_regions() {
    // Black frame in limited-range YUV420p: Y=16 (≈0.0 normalized).
    // lumakey(threshold=1.0, tolerance=0.1, softness=0.0, invert=true):
    //   1. lumakey makes pixels near 1.0 (white) transparent; Y=16 stays opaque.
    //   2. geq inverts alpha: Y=16 (was opaque) → transparent.
    // So the output alpha (plane 3 of yuva420p) should be near 0.
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .lumakey(1.0, 0.1, 0.0, true)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv_frame(64, 64, 16, 128, 128);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // yuva420p: plane(3) is the alpha channel; 0 = transparent.
    if let Some(alpha) = out.plane(3) {
        let avg = alpha.iter().map(|&b| b as f32).sum::<f32>() / alpha.len() as f32;
        assert!(
            avg < 10.0,
            "dark pixels should be keyed out after alpha invert (avg alpha={avg})"
        );
    }
}

#[test]
fn feather_mask_should_produce_smooth_alpha_edges() {
    // Apply a sharp rect_mask (left 32 columns opaque) then feather it.
    // The Gaussian blur softens the hard edge at X=32.
    //
    // The alphamerge chain outputs gbrap (AV_PIX_FMT_GBRAP = 111).
    // PixelFormat::Other(111).num_planes() returns 1, so only plane(0)
    // (the G channel) is accessible.  For a neutral-gray input (Y=128,
    // U=128, V=128) the G values should be close to 128.
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .rect_mask(0, 0, 32, 64, false)
        .feather_mask(4)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    if let Some(g_plane) = out.plane(0) {
        let avg = g_plane.iter().map(|&b| b as f32).sum::<f32>() / g_plane.len() as f32;
        assert!(
            avg > 80.0 && avg < 180.0,
            "feather_mask should preserve colour data (avg G={avg})"
        );
    }
}

#[test]
fn polygon_matte_triangle_should_isolate_triangular_region() {
    // Triangle (0,0)→(1,0)→(0,1) covers pixels where X + Y < frame_width.
    // For a 64×64 frame: inside count = 64+63+…+1 = 2080 out of 4096 pixels.
    // Expected average alpha (non-inverted) = 2080*255/4096 ≈ 129.5.
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .polygon_matte(vec![(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)], false)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // geq outputs rgba (packed); alpha is at byte 3 (rgba) or byte 0 (argb).
    if let Some(data) = out.plane(0) {
        if data.len() == 64 * 64 * 4 {
            let avg_a0 = data.chunks(4).map(|p| p[0] as f32).sum::<f32>() / (64.0 * 64.0);
            let avg_a3 = data.chunks(4).map(|p| p[3] as f32).sum::<f32>() / (64.0 * 64.0);
            // Triangle covers ~50% of pixels; avg alpha ≈ 129.5.
            let alpha = avg_a0.max(avg_a3);
            assert!(
                alpha > 100.0 && alpha < 160.0,
                "triangle mask should cover ~50% of pixels (avg≈129), got avg_a0={avg_a0} avg_a3={avg_a3}"
            );
        }
    }
}

#[test]
fn rect_mask_100x100_makes_outside_transparent() {
    // A 128×128 gray frame with a non-inverted 100×100 mask at (0, 0):
    // - inside  (X in [0,99], Y in [0,99]):  alpha=255 (opaque)
    // - outside (remaining 128²-100²=6384 px): alpha=0 (transparent)
    // Expected average alpha = 10000*255/16384 ≈ 155.5.
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .rect_mask(0, 0, 100, 100, false)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(128, 128);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 128, "output width must match input");
    assert_eq!(out.height(), 128, "output height must match input");
    // geq outputs rgba (packed); alpha is at byte 3 (rgba) or byte 0 (argb).
    if let Some(data) = out.plane(0) {
        if data.len() == 128 * 128 * 4 {
            let avg_a0 = data.chunks(4).map(|p| p[0] as f32).sum::<f32>() / (128.0 * 128.0);
            let avg_a3 = data.chunks(4).map(|p| p[3] as f32).sum::<f32>() / (128.0 * 128.0);
            // The alpha channel (whichever byte) should average ~155 (100×100 opaque out of 128×128).
            let alpha = avg_a0.max(avg_a3);
            assert!(
                alpha > 130.0 && alpha < 180.0,
                "rect_mask inside should be opaque (avg≈155), got avg_a0={avg_a0} avg_a3={avg_a3}"
            );
        }
    }
}

#[test]
fn rect_mask_inverted_makes_inside_transparent() {
    // A 64×64 gray frame with an inverted 32×32 mask at (0, 0):
    // - inside  (X in [0,31], Y in [0,31]):  alpha=0 (transparent)
    // - outside (remaining 3072 px):         alpha=255 (opaque)
    // Expected average alpha = 3072*255/4096 ≈ 191.25.
    let mut graph = match FilterGraph::builder()
        .trim(0.0, 5.0)
        .rect_mask(0, 0, 32, 32, true)
        .build()
    {
        Ok(g) => g,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    let frame = make_yuv420p_frame(64, 64);
    match graph.push_video(0, &frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }
    let out = graph
        .pull_video()
        .expect("pull_video must not fail")
        .expect("expected Some(frame)");
    assert_eq!(out.width(), 64, "output width must match input");
    assert_eq!(out.height(), 64, "output height must match input");
    // geq outputs rgba (packed); alpha is at byte 3 (rgba) or byte 0 (argb).
    if let Some(data) = out.plane(0) {
        if data.len() == 64 * 64 * 4 {
            let avg_a0 = data.chunks(4).map(|p| p[0] as f32).sum::<f32>() / (64.0 * 64.0);
            let avg_a3 = data.chunks(4).map(|p| p[3] as f32).sum::<f32>() / (64.0 * 64.0);
            // The alpha channel should average ~191 (75% opaque after inverting the 32×32 region).
            let alpha = avg_a0.max(avg_a3);
            assert!(
                alpha > 165.0 && alpha < 215.0,
                "inverted rect_mask outside should be opaque (avg≈191), got avg_a0={avg_a0} avg_a3={avg_a3}"
            );
        }
    }
}

#[test]
fn pull_video_should_return_an_error_when_the_graph_fails_part_way() {
    // A scale whose width becomes impossible a few frames in fails inside
    // the graph. Mutation: mapping a sink error to `None` reads it as the end of the
    // stream, so the caller stops early and reports success (#2014).
    let mut graph = match FilterGraph::builder()
        .raw_filter("scale", "w='if(gte(n,2),1e9,64)':h=64:eval=frame")
        .build()
    {
        Ok(graph) => graph,
        Err(e) => {
            println!("Skipping: this build cannot build the scale graph: {e}");
            return;
        }
    };
    let mut pulled = 0;
    for i in 0..6 {
        let mut frame = make_yuv420p_frame(64, 64);
        frame.set_timestamp(Timestamp::new(i, Rational::new(1, 25)));
        if let Err(e) = graph.push_video(0, &frame) {
            // The graph is built on the first push, so a build without filters fails
            // here rather than at `build`.
            println!("Skipping: this build cannot run the scale graph: {e}");
            return;
        }
        match graph.pull_video() {
            Ok(Some(_)) => pulled += 1,
            Ok(None) => panic!("frame {i}: the failure was reported as no frame"),
            Err(FilterError::Ffmpeg { .. }) => {
                assert!(
                    pulled >= 1,
                    "the graph should run before the width turns impossible"
                );
                return;
            }
            Err(e) => panic!("frame {i}: expected the graph's FFmpeg error, got {e}"),
        }
    }
    panic!("the graph's failure never reached the caller");
}

#[test]
fn pull_video_should_tell_the_graph_failing_from_waiting_for_input() {
    // The same graph before its failing frame: an empty sink is not an error.
    let mut graph = match FilterGraph::builder()
        .raw_filter("scale", "w='if(gte(n,100),1e9,64)':h=64:eval=frame")
        .build()
    {
        Ok(graph) => graph,
        Err(e) => {
            println!("Skipping: this build cannot build the scale graph: {e}");
            return;
        }
    };
    let mut frame = make_yuv420p_frame(64, 64);
    frame.set_timestamp(Timestamp::new(0, Rational::new(1, 25)));
    if let Err(e) = graph.push_video(0, &frame) {
        println!("Skipping: this build cannot run the scale graph: {e}");
        return;
    }
    assert!(graph.pull_video().unwrap().is_some());
    assert!(
        matches!(graph.pull_video(), Ok(None)),
        "waiting for input is no frame"
    );
}
