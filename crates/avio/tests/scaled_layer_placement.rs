//! A scaled layer keeps its own frame's proportions, and a layer whose size is not
//! the canvas's is placed before a stage that needs equal sizes (#1790).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use avio::{
    BlendMode, Clip, CompositeOp, EncoderConfig, FrameSink, Pacing, PlayerHandle, Timeline,
    TimelineError, TimelinePlayer, XfadeTransition,
};
use ff_filter::FilterError;
use ff_format::PixelFormat;
use fixtures::{FileGuard, make_source_file, test_output_path};

const SECOND: Duration = Duration::from_secs(1);
/// BT.709 limited-range YUV for the fixtures' colours.
const GREY: (u8, u8, u8) = (126, 128, 128);
const RED: (u8, u8, u8) = (63, 102, 240);
const BLUE: (u8, u8, u8) = (32, 240, 118);

type Img = (u32, u32, Vec<u8>);

/// A flat source `w` x `h`, two seconds at 30 fps (a transition needs material past
/// a one-second trim), or `None` where it cannot be written.
fn source(tag: &str, w: u32, h: u32, (y, u, v): (u8, u8, u8)) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("scaled_placement_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, w, h, 30.0, 60, y, u, v)?;
    Some((path, guard))
}

fn decode(path: &std::path::Path) -> Vec<Img> {
    let mut d = ff_decode::VideoDecoder::open(path)
        .output_format(PixelFormat::Rgba)
        .build()
        .unwrap();
    let mut out = Vec::new();
    while let Ok(Some(f)) = d.decode_one() {
        out.push((f.width(), f.height(), f.to_rgba().unwrap()));
    }
    out
}

/// Every frame of `t`'s export on the CPU route (`cpu`) or the automatic one, or
/// `None` where the graph cannot be built here.
fn export(t: &Timeline, cpu: bool, tag: &str) -> Option<Vec<Img>> {
    let out = test_output_path(&format!("scaled_placement_{tag}_{cpu}.mp4"));
    let _g = FileGuard::new(out.clone());
    let result = if cpu {
        t.clone()
            .render_forcing_cpu(&out, EncoderConfig::builder().build())
    } else {
        t.clone().render(&out, EncoderConfig::builder().build())
    };
    match result {
        Ok(()) => Some(decode(&out)),
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping {tag}: the graph could not be built here");
            None
        }
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping {tag}: {reason}");
            None
        }
        Err(e) => panic!("{tag}: render failed: {e}"),
    }
}

struct Sample {
    out: Arc<Mutex<Option<Vec<u8>>>>,
    handle: PlayerHandle,
    seen: usize,
}

impl FrameSink for Sample {
    fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, _pts: Duration) {
        self.seen += 1;
        if self.seen == 6 {
            *self.out.lock().unwrap() = Some(rgba.to_vec());
            self.handle.stop();
        }
    }
}

/// The sixth frame the preview delivers for `t`, on its CPU compositor (`cpu`) or
/// the automatic one.
fn preview(t: &Timeline, cpu: bool) -> Vec<u8> {
    let (mut runner, handle) = if cpu {
        TimelinePlayer::open_forcing_cpu(t)
    } else {
        TimelinePlayer::open(t)
    }
    .expect("the preview opens");
    let out = Arc::new(Mutex::new(None));
    runner.set_pacing(Pacing::Unpaced);
    runner.set_sink(Box::new(Sample {
        out: Arc::clone(&out),
        handle,
        seen: 0,
    }));
    runner.run().expect("the preview runs");
    out.lock()
        .unwrap()
        .clone()
        .expect("the preview delivered frames")
}

fn rgb(rgba: &[u8], w: u32, x: u32, y: u32) -> [i32; 3] {
    let i = ((y * w + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2]].map(i32::from)
}

fn luma(p: [i32; 3]) -> f64 {
    0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
}

/// A grey 64x64 base with `top` over it.
fn over_grey(tag: &str, top: Clip) -> Option<(Timeline, FileGuard)> {
    let (base, g) = source(&format!("{tag}_base"), 64, 64, GREY)?;
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&base).trim(Duration::ZERO, SECOND)])
        .video_track(vec![top.trim(Duration::ZERO, SECOND)])
        .build()
        .unwrap();
    Some((t, g))
}

#[test]
fn a_frame_of_another_aspect_should_scale_from_its_own_size_on_every_route() {
    // A 64x32 frame at 0.5 is 32x16. Mutation: a canvas-relative scale makes it 32x32.
    let Some((top, _t)) = source("aspect_top", 64, 32, RED) else {
        return;
    };
    let Some((t, _g)) = over_grey("aspect", Clip::new(&top).with_scale(0.5)) else {
        return;
    };
    let Some(cpu) = export(&t, true, "aspect") else {
        return;
    };
    let gpu = export(&t, false, "aspect").unwrap();
    let (pv_cpu, pv) = (preview(&t, true), preview(&t, false));
    for (route, img) in [
        ("cpu", &cpu[5].2),
        ("auto", &gpu[5].2),
        ("preview cpu", &pv_cpu),
        ("preview", &pv),
    ] {
        let red = |x, y| rgb(img, 64, x, y)[0] > 150;
        assert!(red(16, 8), "{route}: inside the 32x16 box");
        assert!(
            !red(16, 24),
            "{route}: below it, where a 32x32 box would reach"
        );
        assert!(!red(40, 8), "{route}: right of it");
    }
}

#[test]
fn a_smaller_multiply_layer_should_change_only_its_own_box() {
    // A 16x16 red layer at (3, 3), multiplied over grey: inside darkens, outside
    // stays grey, and the box starts at column 3, not 2. Mutations: no placement
    // (the blend cannot take two sizes), placement in yuva420p (the box snaps to 2).
    let Some((top, _t)) = source("mul_top", 16, 16, RED) else {
        return;
    };
    let layer = Clip::new(&top)
        .with_position(3.0, 3.0)
        .with_blend_mode(BlendMode::Multiply);
    let Some((t, _g)) = over_grey("mul", layer) else {
        return;
    };
    let Some(cpu) = export(&t, true, "mul") else {
        return;
    };
    let gpu = export(&t, false, "mul").unwrap();
    let (pv_cpu, pv) = (preview(&t, true), preview(&t, false));
    for (route, img) in [
        ("cpu", &cpu[5].2),
        ("auto", &gpu[5].2),
        ("preview cpu", &pv_cpu),
        ("preview", &pv),
    ] {
        let (inside, left, far) = (
            rgb(img, 64, 10, 10),
            rgb(img, 64, 2, 10),
            rgb(img, 64, 40, 40),
        );
        assert!(
            luma(inside) < luma(far) - 40.0,
            "{route}: inside darkens: {inside:?} vs {far:?}"
        );
        assert!(
            (luma(left) - luma(far)).abs() < 12.0,
            "{route}: column 2 is outside: {left:?}"
        );
        assert!(
            (luma(far) - 126.0).abs() < 12.0,
            "{route}: outside stays grey: {far:?}"
        );
    }
}

#[test]
fn an_under_layer_smaller_than_the_canvas_should_render_the_canvas() {
    // Under an opaque base the layer is hidden, and the frame stays the canvas.
    // Mutation: no placement fails the build on unequal sizes.
    let Some((top, _t)) = source("under_top", 16, 16, RED) else {
        return;
    };
    let layer = Clip::new(&top)
        .with_position(3.0, 3.0)
        .with_composite_op(CompositeOp::Under);
    let Some((t, _g)) = over_grey("under", layer) else {
        return;
    };
    let Some(cpu) = export(&t, true, "under") else {
        return;
    };
    assert_eq!((cpu[5].0, cpu[5].1), (64, 64));
    for (x, y) in [(10, 10), (40, 40), (2, 60)] {
        let p = rgb(&cpu[5].2, 64, x, y);
        assert!(
            (luma(p) - 126.0).abs() < 12.0,
            "({x}, {y}) shows the base: {p:?}"
        );
    }
}

#[test]
fn a_layer_larger_than_the_canvas_should_blend_over_all_of_it() {
    // A 96x96 Multiply layer at (-16, -16) covers the whole 64x64 canvas.
    let Some((top, _t)) = source("big_top", 96, 96, RED) else {
        return;
    };
    let layer = Clip::new(&top)
        .with_position(-16.0, -16.0)
        .with_blend_mode(BlendMode::Multiply);
    let Some((t, _g)) = over_grey("big", layer) else {
        return;
    };
    let Some(cpu) = export(&t, true, "big") else {
        return;
    };
    for (x, y) in [(0, 0), (32, 32), (63, 63)] {
        let p = rgb(&cpu[5].2, 64, x, y);
        assert!(luma(p) < 86.0, "({x}, {y}) is multiplied: {p:?}");
    }
}

#[test]
fn a_fade_between_scaled_clips_of_different_sizes_should_show_both() {
    // A 64x64 red and a 64x32 blue clip, both at 0.5, so 32x32 and 32x16 boxes; the
    // second fades in over 500 ms. Mutations: a canvas starting at zero for the
    // incoming side loses the blue clip; a straight-alpha fade darkens the part of
    // the red box the blue one does not cover to about a quarter rather than half.
    let Some((a, _a)) = source("fade_a", 64, 64, RED) else {
        return;
    };
    let Some((b, _b)) = source("fade_b", 64, 32, BLUE) else {
        return;
    };
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&a).trim(Duration::ZERO, SECOND).with_scale(0.5),
            Clip::new(&b)
                .offset(SECOND)
                .trim(Duration::ZERO, SECOND)
                .with_scale(0.5)
                .with_transition(XfadeTransition::Fade, Duration::from_millis(500)),
        ])
        .build()
        .unwrap();
    let Some(cpu) = export(&t, true, "fade") else {
        return;
    };
    let blue: Vec<i32> = cpu.iter().map(|f| rgb(&f.2, 64, 8, 8)[2]).collect();
    let final_blue = *blue.last().unwrap();
    assert!(
        final_blue > 150,
        "the second clip shows after the fade: {blue:?}"
    );
    let last = cpu.last().unwrap();
    assert!(
        rgb(&last.2, 64, 8, 24)[2] < 60,
        "below the 32x16 blue box is not blue"
    );
    let mid = blue
        .iter()
        .enumerate()
        .min_by_key(|(_, b)| (**b - final_blue / 2).abs())
        .map(|(i, _)| i)
        .unwrap();
    let red_only = rgb(&cpu[mid].2, 64, 8, 24)[0];
    let red_full = rgb(&cpu[2].2, 64, 8, 24)[0];
    assert!(
        f64::from(red_only) > 0.38 * f64::from(red_full),
        "mid-fade, where only the red clip covers, it is half way: {red_only} of {red_full} (frame {mid})"
    );
}

#[test]
fn an_anamorphic_source_should_scale_from_its_display_size_on_both_export_routes() {
    // 128x64 stored with 2:1 pixels displays 256x64; at 0.5 it is 128 wide. Mutation:
    // the scale before the square-pixel step lets that step stretch the scaled frame
    // back to the full 256.
    use ff_encode::{VideoCodec, VideoEncoder};
    let path = test_output_path("scaled_placement_anamorphic.mp4");
    let _g = FileGuard::new(path.clone());
    let built = VideoEncoder::create(&path)
        .video(128, 64, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .sample_aspect_ratio(ff_format::Rational::new(2, 1))
        .build();
    let Ok(mut enc) = built else {
        println!("Skipping: cannot build the encoder");
        return;
    };
    for _ in 0..30 {
        enc.push_video(&fixtures::yuv420p_frame(128, 64, 200, 128, 128))
            .unwrap();
    }
    enc.finish().unwrap();
    if ff_decode::VideoDecoder::open(&path).build().is_err() {
        println!("Skipping: this build cannot read the source back");
        return;
    }
    let t = Timeline::builder()
        .canvas(256, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&path)
                .trim(Duration::ZERO, SECOND)
                .with_scale(0.5),
        ])
        .build()
        .unwrap();
    let Some(cpu) = export(&t, true, "anamorphic") else {
        return;
    };
    let gpu = export(&t, false, "anamorphic").unwrap();
    for (route, img) in [("cpu", &cpu[5]), ("auto", &gpu[5])] {
        let bright = (0..img.0)
            .filter(|&x| luma(rgb(&img.2, img.0, x, 10)) > 120.0)
            .count();
        assert!(
            (126..=130).contains(&bright),
            "{route}: {bright} bright columns, not 128"
        );
    }
}
