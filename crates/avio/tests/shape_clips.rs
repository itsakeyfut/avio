//! A shape is a layer like any other, drawn the same on every route (#1906).
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use avio::{
    Clip, EncoderConfig, FrameSink, Pacing, PlayerHandle, Timeline, TimelineError, TimelinePlayer,
};
use ff_filter::{AnimationTrack, Easing, FilterError, Keyframe};
use ff_format::{Color, PixelFormat, ShapeKind, ShapeSpec};
use fixtures::{FileGuard, make_source_file, test_output_path};

const HALF: Duration = Duration::from_millis(500);

/// A 48x32 red plate with rounded corners at (8, 16), half transparent.
fn plate() -> ShapeSpec {
    ShapeSpec::filled(
        ShapeKind::Rectangle {
            x: 8.0,
            y: 16.0,
            width: 48.0,
            height: 32.0,
            corner_radius: 8.0,
        },
        Color::rgba(255, 0, 0, 128),
    )
}

/// A grey base with the plate over it, or `None` where the source cannot be written.
fn timeline(plate_clip: Clip, tag: &str) -> Option<(Timeline, FileGuard)> {
    let src = test_output_path(&format!("shape_clips_base_{tag}.mp4"));
    let guard = FileGuard::new(src.clone());
    make_source_file(&src, 64, 64, 30.0, 30, 126, 128, 128)?;
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&src).trim(Duration::ZERO, HALF)])
        .video_track(vec![plate_clip.trim(Duration::ZERO, HALF)])
        .build()
        .unwrap();
    Some((t, guard))
}

fn pixel(rgba: &[u8], w: u32, x: u32, y: u32) -> [i32; 3] {
    let i = ((y * w + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2]].map(i32::from)
}

/// Frame `n` of `t`'s export, as RGBA, `None` where the graph cannot be built.
fn exported(t: &Timeline, n: usize, cpu: bool, tag: &str) -> Option<Vec<u8>> {
    let out = test_output_path(&format!("shape_clips_{tag}_{cpu}.mp4"));
    let _g = FileGuard::new(out.clone());
    let result = if cpu {
        t.clone()
            .render_forcing_cpu(&out, EncoderConfig::builder().build())
    } else {
        t.clone().render(&out, EncoderConfig::builder().build())
    };
    match result {
        Ok(()) => {}
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping {tag}: the graph could not be built here");
            return None;
        }
        Err(e) => panic!("{tag}: render failed: {e}"),
    }
    let mut d = ff_decode::VideoDecoder::open(&out)
        .output_format(PixelFormat::Rgba)
        .build()
        .unwrap();
    let mut frame = None;
    for _ in 0..=n {
        frame = d.decode_one().unwrap();
    }
    Some(frame.unwrap().to_rgba().unwrap())
}

fn near(a: [i32; 3], b: [i32; 3], tolerance: i32) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tolerance)
}

#[test]
fn a_rounded_plate_should_draw_its_inside_and_leave_its_corners_and_outside() {
    const TAG: &str = "plate";
    // Mutation: an ignored radius covers the corner; a dropped alpha paints solid red.
    let Some((t, _g)) = timeline(Clip::shape(plate()), TAG) else {
        return;
    };
    let Some(img) = exported(&t, 5, true, "plate") else {
        return;
    };
    let grey = pixel(&img, 64, 2, 2);
    let inside = pixel(&img, 64, 32, 32);
    assert!(near(grey, [126, 126, 126], 6), "the base outside: {grey:?}");
    assert!(
        near(pixel(&img, 64, 8, 16), grey, 6),
        "the rounded corner shows the base"
    );
    assert!(
        inside[0] > grey[0] + 40 && inside[1] < grey[1] - 40,
        "half red over grey inside: {inside:?}"
    );
    assert!(inside[0] < 240, "not opaque red: {inside:?}");
}

#[test]
fn a_shape_should_take_opacity_automation_like_any_layer() {
    // Faded from 0 to 1 over the half second: early frames show the base, late ones
    // the plate.
    let fade = AnimationTrack::new()
        .push(Keyframe::new(Duration::ZERO, 0.0, Easing::Linear))
        .push(Keyframe::new(HALF, 1.0, Easing::Linear));
    let Some((t, _g)) = timeline(Clip::shape(plate()).with_opacity_track(fade), "fade") else {
        return;
    };
    let (Some(early), Some(late)) = (
        exported(&t, 0, true, "fade_early"),
        exported(&t, 13, true, "fade_late"),
    ) else {
        return;
    };
    let (e, l) = (pixel(&early, 64, 32, 32), pixel(&late, 64, 32, 32));
    assert!(near(e, [126, 126, 126], 8), "faded out at the start: {e:?}");
    assert!(
        l[0] > e[0] + 20,
        "faded in later: {early:?} -> {l:?}",
        early = e
    );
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

#[test]
fn every_route_should_draw_the_shape_alike() {
    const TAG: &str = "routes";
    // The GPU export takes the CPU path for a generated source; the preview draws the
    // same still. Mutation: a route that ignored the shape shows the bare base.
    let Some((t, _g)) = timeline(Clip::shape(plate()), TAG) else {
        return;
    };
    let Some(cpu) = exported(&t, 5, true, "routes") else {
        return;
    };
    let auto = exported(&t, 5, false, "routes").unwrap();
    let (mut runner, handle) = TimelinePlayer::open(&t).expect("the preview opens");
    let out = Arc::new(Mutex::new(None));
    runner.set_pacing(Pacing::Unpaced);
    runner.set_sink(Box::new(Sample {
        out: Arc::clone(&out),
        handle,
        seen: 0,
    }));
    runner.run().expect("the preview runs");
    let preview = out
        .lock()
        .unwrap()
        .clone()
        .expect("the preview delivered frames");
    for (x, y) in [(32, 32), (8, 16), (2, 2), (55, 47)] {
        let c = pixel(&cpu, 64, x, y);
        assert!(
            near(pixel(&auto, 64, x, y), c, 4),
            "export routes at ({x}, {y})"
        );
        assert!(
            near(pixel(&preview, 64, x, y), c, 8),
            "preview at ({x}, {y}): {:?} vs {c:?}",
            pixel(&preview, 64, x, y)
        );
    }
}

struct Collect {
    frames: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl FrameSink for Collect {
    fn push_frame(&mut self, rgba: &[u8], _w: u32, _h: u32, _pts: Duration) {
        self.frames.lock().unwrap().push(rgba.to_vec());
    }
}

/// Every frame the preview delivers for `t`, played to its end.
fn previewed(t: &Timeline) -> Vec<Vec<u8>> {
    let (mut runner, _handle) = TimelinePlayer::open(t).expect("the preview opens");
    let frames = Arc::new(Mutex::new(Vec::new()));
    runner.set_pacing(Pacing::Unpaced);
    runner.set_sink(Box::new(Collect {
        frames: Arc::clone(&frames),
    }));
    runner.run().expect("the preview runs");
    let out = frames.lock().unwrap().clone();
    out
}

#[test]
fn a_trimmed_shape_should_show_in_every_preview_frame() {
    // The right half of a split starts past zero. A shape played as a one-frame file
    // seeks past its only frame and shows nothing. Mutation: projecting the shape as
    // its still file shows the bare base on every frame.
    let src = test_output_path("shape_clips_base_trimmed.mp4");
    let _g = FileGuard::new(src.clone());
    if make_source_file(&src, 64, 64, 30.0, 30, 126, 128, 128).is_none() {
        return;
    }
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&src).trim(Duration::ZERO, HALF)])
        .video_track(vec![
            Clip::shape(plate()).trim(Duration::from_millis(200), Duration::from_millis(700)),
        ])
        .build()
        .unwrap();
    let frames = previewed(&t);
    assert!(frames.len() >= 10, "{} frames", frames.len());
    for (i, f) in frames.iter().enumerate() {
        let inside = pixel(f, 64, 32, 32);
        assert!(inside[0] > 160, "frame {i} shows the plate: {inside:?}");
    }
}

#[test]
fn a_shape_alone_should_last_its_clip_in_the_preview() {
    // A shape on the only track is held for the clip's length, as the export writes
    // it. Mutation: projecting it as its still file delivers one frame.
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::shape(plate()).trim(Duration::ZERO, HALF)])
        .build()
        .unwrap();
    let frames = previewed(&t);
    assert!(
        frames.len() >= 14,
        "{} frames for half a second",
        frames.len()
    );
    let inside = pixel(frames.last().unwrap(), 64, 32, 32);
    assert!(
        inside[0] > 60 && inside[1] < 40,
        "the plate on the last frame: {inside:?}"
    );
}
