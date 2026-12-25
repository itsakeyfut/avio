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
    /// The frame to keep, counted from 1.
    at: usize,
}

impl FrameSink for Sample {
    fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, _pts: Duration) {
        self.seen += 1;
        if self.seen == self.at {
            *self.out.lock().unwrap() = Some(rgba.to_vec());
            self.handle.stop();
        }
    }
}

/// The sixth frame the preview delivers for `t`, on its CPU compositor (`cpu`) or
/// the automatic one.
fn preview(t: &Timeline, cpu: bool) -> Vec<u8> {
    preview_at(t, cpu, 6)
}

/// Frame `at` (counted from 1) the preview delivers for `t`.
fn preview_at(t: &Timeline, cpu: bool, at: usize) -> Vec<u8> {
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
        at,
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
    // Under an opaque base the layer is hidden on every route, and each renders the
    // canvas. Where a placement goes is not visible here: the CPU canvas is opaque,
    // so an Under layer cannot show on the CPU routes at all (#2060).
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
    let gpu = export(&t, false, "under").unwrap();
    let (pv_cpu, pv) = (preview(&t, true), preview(&t, false));
    assert_eq!((cpu[5].0, cpu[5].1), (64, 64));
    assert_eq!((gpu[5].0, gpu[5].1), (64, 64));
    for (route, img) in [
        ("cpu", &cpu[5].2),
        ("auto", &gpu[5].2),
        ("preview cpu", &pv_cpu),
        ("preview", &pv),
    ] {
        assert_eq!(img.len(), 64 * 64 * 4, "{route}: a canvas-sized frame");
        for (x, y) in [(10, 10), (40, 40), (2, 60)] {
            let p = rgb(img, 64, x, y);
            assert!(
                (luma(p) - 126.0).abs() < 12.0,
                "{route}: ({x}, {y}) shows the base: {p:?}"
            );
        }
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

/// The left edge of the first run of red in row `y`, or `None`.
fn red_left(img: &Img, y: u32) -> Option<u32> {
    (0..img.0).find(|&x| rgb(&img.2, img.0, x, y)[0] > 150)
}

fn ramp(from: f64, to: f64, start: Duration, end: Duration) -> ff_filter::AnimationTrack<f64> {
    use ff_filter::{AnimationTrack, Easing, Keyframe};
    AnimationTrack::new()
        .push(Keyframe::new(start, from, Easing::Linear))
        .push(Keyframe::new(end, to, Easing::Linear))
}

#[test]
fn a_clip_should_keep_moving_after_a_transition_into_it() {
    // The incoming clip's x runs 0 to 32 over its second; after the fade it moves.
    // Mutation: a placement that reads the position at zero freezes it at x = 0.
    let Some((a, _a)) = source("move_a", 64, 64, BLUE) else {
        return;
    };
    let Some((b, _b)) = source("move_b", 16, 16, RED) else {
        return;
    };
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&a).trim(Duration::ZERO, SECOND),
            Clip::new(&b)
                .offset(SECOND)
                .trim(Duration::ZERO, SECOND)
                .with_x_track(ramp(0.0, 32.0, SECOND, 2 * SECOND))
                .with_transition(XfadeTransition::Fade, Duration::from_millis(200)),
        ])
        .build()
        .unwrap();
    let Some(cpu) = export(&t, true, "move") else {
        return;
    };
    let (early, late) = (red_left(&cpu[44], 8), red_left(&cpu[57], 8));
    assert!(
        matches!((early, late), (Some(e), Some(l)) if l >= e + 8),
        "the clip moves after the fade: left edge {early:?} at frame 44, {late:?} at frame 57"
    );
}

#[test]
fn a_moving_multiply_layer_should_move_on_both_export_routes() {
    // Mutation: a placement that reads the position at zero keeps the CPU layer at 0
    // while the GPU route moves it.
    let Some((top, _t)) = source("move_mul_top", 16, 16, RED) else {
        return;
    };
    let layer = Clip::new(&top)
        .with_blend_mode(BlendMode::Multiply)
        .with_x_track(ramp(0.0, 32.0, Duration::ZERO, SECOND));
    let Some((t, _g)) = over_grey("move_mul", layer) else {
        return;
    };
    let Some(cpu) = export(&t, true, "move_mul") else {
        return;
    };
    let gpu = export(&t, false, "move_mul").unwrap();
    // Multiplied by red, the box is dark against the grey around it.
    let dark_left = |img: &Img| (0..img.0).find(|&x| luma(rgb(&img.2, img.0, x, 8)) < 80.0);
    for (route, frames) in [("cpu", &cpu), ("auto", &gpu)] {
        let (e, l) = (dark_left(&frames[3]), dark_left(&frames[27]));
        assert!(
            matches!((e, l), (Some(e), Some(l)) if l >= e + 16),
            "{route}: the layer moves: {e:?} at frame 3, {l:?} at frame 27"
        );
    }
}

#[test]
fn a_dip_to_black_on_an_upper_track_should_leave_the_tracks_below_visible() {
    // Two 16x16 clips on V2 over a grey base, joined by a fade through black.
    // Outside V2's box the base stays grey through the dip. Mutation: the dip's own
    // alpha turns the transparent surround opaque black.
    let Some((base, _g)) = source("dip_base", 64, 64, GREY) else {
        return;
    };
    let Some((a, _a)) = source("dip_a", 16, 16, RED) else {
        return;
    };
    let Some((b, _b)) = source("dip_b", 16, 16, BLUE) else {
        return;
    };
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&base).trim(Duration::ZERO, 2 * SECOND)])
        .video_track(vec![
            Clip::new(&a).trim(Duration::ZERO, SECOND),
            Clip::new(&b)
                .offset(SECOND)
                .trim(Duration::ZERO, SECOND)
                .with_transition(XfadeTransition::FadeBlack, Duration::from_millis(500)),
        ])
        .build()
        .unwrap();
    let Some(cpu) = export(&t, true, "dip") else {
        return;
    };
    let outside: Vec<i32> = cpu
        .iter()
        .map(|f| luma(rgb(&f.2, 64, 40, 40)) as i32)
        .collect();
    assert!(
        outside.iter().all(|&l| (l - 126).abs() < 14),
        "the base outside the dipping box stays grey: {outside:?}"
    );
    let inside: Vec<i32> = cpu
        .iter()
        .map(|f| luma(rgb(&f.2, 64, 8, 8)) as i32)
        .collect();
    assert!(
        inside.iter().any(|&l| l < 20),
        "the box itself dips to black: {inside:?}"
    );
}

#[test]
fn a_scale_should_apply_after_the_framing_on_both_export_routes() {
    // A 32x32 clip stretched to the 64x64 canvas, then scaled by 0.5, is 32x32 on
    // both routes. Mutation: a scale before the framing is undone by the stretch on
    // the CPU while the GPU keeps it.
    let Some((src, _s)) = source("fit", 32, 32, RED) else {
        return;
    };
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(&src)
                .trim(Duration::ZERO, SECOND)
                .with_fit(avio::FitMode::Stretch)
                .with_scale(0.5),
        ])
        .build()
        .unwrap();
    let Some(cpu) = export(&t, true, "fit") else {
        return;
    };
    let gpu = export(&t, false, "fit").unwrap();
    for (route, img) in [("cpu", &cpu[5]), ("auto", &gpu[5])] {
        let red = (0..64).filter(|&x| rgb(&img.2, 64, x, 8)[0] > 150).count();
        assert!(
            (30..=34).contains(&red),
            "{route}: {red} red columns, not 32"
        );
    }
}

#[test]
fn a_scale_track_should_mean_what_the_same_static_scale_means() {
    // A track holding 0.5 and a static 0.5 both give a 64x32 frame a 32x16 box, on
    // every route. Mutation: a track sized from the canvas makes the track's box 32x32.
    use ff_filter::{AnimationTrack, Easing, Keyframe};
    let Some((top, _t)) = source("track_top", 64, 32, RED) else {
        return;
    };
    let held = AnimationTrack::new()
        .push(Keyframe::new(Duration::ZERO, 0.5, Easing::Linear))
        .push(Keyframe::new(SECOND, 0.5, Easing::Linear));
    let Some((t, _g)) = over_grey("track", Clip::new(&top).with_scale_track(held)) else {
        return;
    };
    let Some(cpu) = export(&t, true, "track") else {
        return;
    };
    let gpu = export(&t, false, "track").unwrap();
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
            "{route}: below it, where a canvas-sized 32x32 box would reach"
        );
        assert!(!red(40, 8), "{route}: right of it");
    }
}

#[test]
fn a_growing_scale_track_should_grow_the_box_over_the_clip() {
    // From 0.25 to 1.0 over the second: the box widens on the CPU export and the GPU
    // export alike. Mutation: a track read once, at zero, keeps it 16 wide.
    let Some((top, _t)) = source("grow_top", 64, 64, RED) else {
        return;
    };
    let grow = ramp(0.25, 1.0, Duration::ZERO, SECOND);
    let Some((t, _g)) = over_grey("grow", Clip::new(&top).with_scale_track(grow)) else {
        return;
    };
    let Some(cpu) = export(&t, true, "grow") else {
        return;
    };
    let gpu = export(&t, false, "grow").unwrap();
    let width = |img: &[u8]| (0..64).filter(|&x| rgb(img, 64, x, 4)[0] > 150).count();
    for (route, frames) in [("cpu", &cpu), ("auto", &gpu)] {
        let (early, late) = (width(&frames[1].2), width(&frames[27].2));
        assert!(
            early < 24 && late > 48,
            "{route}: {early} wide early, {late} wide late"
        );
    }
    // The previews read the track on the same timeline clock.
    for (route, cpu_side) in [("preview cpu", true), ("preview", false)] {
        let early = width(&preview_at(&t, cpu_side, 2));
        let late = width(&preview_at(&t, cpu_side, 28));
        assert!(
            early < 24 && late > 48,
            "{route}: {early} wide early, {late} wide late"
        );
    }
}

#[test]
fn a_scale_track_from_zero_should_export_on_both_routes() {
    // A zoom from nothing: the first frame's layer is a pixel, not a failed export.
    // Mutation: a GPU transform that declines a zero scale fails the automatic
    // export mid-render.
    let Some((top, _t)) = source("zero_top", 64, 64, RED) else {
        return;
    };
    let zoom = ramp(0.0, 1.0, Duration::ZERO, SECOND);
    let Some((t, _g)) = over_grey("zero", Clip::new(&top).with_scale_track(zoom)) else {
        return;
    };
    let Some(cpu) = export(&t, true, "zero") else {
        return;
    };
    let gpu = export(&t, false, "zero").unwrap();
    assert_eq!(cpu.len(), gpu.len(), "both routes write every frame");
    let reds = |img: &Img| (0..64).filter(|&x| rgb(&img.2, 64, x, 0)[0] > 150).count();
    for (route, frames) in [("cpu", &cpu), ("auto", &gpu)] {
        let first: Vec<usize> = frames.iter().take(6).map(reds).collect();
        // The encoder spreads a one-pixel layer over its neighbours.
        assert!(
            first[0] <= 4,
            "{route}: next to nothing at the start: {first:?}"
        );
        assert!(
            reds(&frames[28]) > 48,
            "{route}: nearly full size at the end"
        );
    }
}
