//! Every route reads a source with its own YCbCr matrix and writes BT.709 (#1986).
//!
//! The same saturated colour is written three ways: as BT.709 tagged BT.709, as
//! BT.601 tagged BT.601, and as BT.709 with no tag on a frame short enough that an
//! untagged file is read as BT.601. Each is rendered on the CPU export, the GPU
//! export (the route shown to run) and both previews, and the colour read back is
//! compared with the colour written.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use avio::{
    Clip, EncoderConfig, FrameSink, Interpretation, Pacing, PlayerHandle, Timeline, TimelineError,
    TimelinePlayer,
};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use ff_format::{ColorSpace, PixelFormat, VideoFrame};
use fixtures::{FileGuard, test_output_path};

/// The colour written, saturated so the two matrices put it far apart.
const PATCH: [u8; 3] = [200, 40, 40];
/// How far a route may land from it: two conversions and an encode.
const TOLERANCE: i32 = 8;

/// A 64x64 lossless source of `PATCH`, encoded with the matrix `tag` names.
fn source(name: &str, tag: Option<ColorSpace>) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("ycbcr_{name}.mkv"));
    let guard = FileGuard::new(path.clone());
    let mut builder = VideoEncoder::create(&path)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Ffv1)
        .pixel_format(PixelFormat::Yuv444p);
    if let Some(tag) = tag {
        builder = builder.color_space(tag);
    }
    let mut encoder = builder.build().ok()?;
    let rgba: Vec<u8> = PATCH
        .iter()
        .copied()
        .chain([255])
        .cycle()
        .take(64 * 64 * 4)
        .collect();
    for _ in 0..30 {
        encoder
            .push_video(&VideoFrame::from_rgba(64, 64, rgba.clone()).ok()?)
            .ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

/// A 64x64 lossless source of `PATCH` holding BT.709 values and no matrix tag, so a
/// reader takes its 64 lines for BT.601. The values are computed here, because the
/// encoder writes an untagged frame of this height as BT.601.
fn untagged_bt709_source(name: &str) -> Option<(PathBuf, FileGuard)> {
    use ff_common::PooledBuffer;
    let path = test_output_path(&format!("ycbcr_{name}.mkv"));
    let guard = FileGuard::new(path.clone());
    let [r, g, b] = PATCH.map(|c| f64::from(c) / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let (cb, cr) = ((b - y) / 1.8556, (r - y) / 1.5748);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let level = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    let (y, u, v) = (
        level(16.0 + 219.0 * y),
        level(128.0 + 224.0 * cb),
        level(128.0 + 224.0 * cr),
    );
    let mut encoder = VideoEncoder::create(&path)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Ffv1)
        .pixel_format(PixelFormat::Yuv444p)
        .build()
        .ok()?;
    for _ in 0..30 {
        let frame = VideoFrame::new(
            vec![
                PooledBuffer::standalone(vec![y; 64 * 64]),
                PooledBuffer::standalone(vec![u; 64 * 64]),
                PooledBuffer::standalone(vec![v; 64 * 64]),
            ],
            vec![64, 64, 64],
            64,
            64,
            PixelFormat::Yuv444p,
            ff_format::Timestamp::default(),
            true,
        )
        .ok()?;
        encoder.push_video(&frame).ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn timeline(clip: Clip) -> Timeline {
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![clip.trim(Duration::ZERO, Duration::from_millis(500))])
        .build()
        .unwrap()
}

/// The centre pixel of an RGBA frame.
fn centre(rgba: &[u8], w: u32, h: u32) -> [u8; 3] {
    let i = ((h / 2 * w + w / 2) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2]]
}

/// The colour an export shows, read back with the matrix it is tagged with.
fn exported(t: &Timeline, cpu: bool, tag: &str) -> Option<[u8; 3]> {
    let out = test_output_path(&format!("ycbcr_out_{tag}_{cpu}.mp4"));
    let _g = FileGuard::new(out.clone());
    fixtures::route::install();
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
    if !cpu
        && !fixtures::route::taken()
            .last()
            .is_some_and(|r| r.starts_with("export compositor path=gpu"))
    {
        println!("Skipping {tag}: the GPU route did not run here");
        return None;
    }
    let info = ff_probe::open(&out).unwrap();
    assert_eq!(
        info.video_streams()[0].color_space(),
        ColorSpace::Bt709,
        "{tag}: the output's tag"
    );
    let mut decoder = ff_decode::VideoDecoder::open(&out)
        .output_format(PixelFormat::Rgba)
        .build()
        .unwrap();
    let frame = decoder.decode_one().unwrap().unwrap();
    let rgba = frame.to_rgba().unwrap();
    Some(centre(&rgba, frame.width(), frame.height()))
}

struct Sample {
    out: Arc<Mutex<Option<[u8; 3]>>>,
    handle: PlayerHandle,
    seen: usize,
}

impl FrameSink for Sample {
    fn push_frame(&mut self, rgba: &[u8], w: u32, h: u32, _pts: Duration) {
        self.seen += 1;
        if self.seen == 3 {
            *self.out.lock().unwrap() = Some(centre(rgba, w, h));
            self.handle.stop();
        }
    }
}

/// The colour a preview shows.
fn previewed(t: &Timeline, cpu: bool) -> Option<[u8; 3]> {
    let opened = if cpu {
        TimelinePlayer::open_forcing_cpu(t)
    } else {
        TimelinePlayer::open(t)
    };
    // Only the GPU preview may be absent, on a machine with no adapter; the CPU
    // preview has to run, or a broken route would read as skipped.
    let (mut runner, handle) = if cpu {
        opened.expect("the CPU preview opens")
    } else {
        opened.ok()?
    };
    if !cpu && !runner.has_gpu_compositor() {
        return None;
    }
    let out = Arc::new(Mutex::new(None));
    runner.set_pacing(Pacing::Unpaced);
    runner.set_sink(Box::new(Sample {
        out: Arc::clone(&out),
        handle,
        seen: 0,
    }));
    let ran = runner.run();
    let sampled = *out.lock().unwrap();
    if cpu {
        ran.expect("the CPU preview runs");
        assert!(sampled.is_some(), "the CPU preview delivered its frames");
    }
    sampled
}

fn assert_near(label: &str, got: [u8; 3], want: [u8; 3]) {
    let off = got
        .iter()
        .zip(want)
        .map(|(&g, w)| (i32::from(g) - i32::from(w)).abs())
        .max()
        .unwrap();
    assert!(off <= TOLERANCE, "{label}: got {got:?}, wrote {want:?}");
}

/// Renders `clip` on every route that can run here and returns each route's colour,
/// empty where this build cannot export at all. Once the CPU export runs, the CPU
/// preview must too; only the GPU routes may be missing.
fn every_route(label: &str, clip: &Clip) -> Vec<(String, [u8; 3])> {
    let t = timeline(clip.clone());
    let mut got = Vec::new();
    for (route, colour) in [
        ("export cpu", exported(&t, true, label)),
        ("export gpu", exported(&t, false, label)),
        ("preview cpu", previewed(&t, true)),
        ("preview gpu", previewed(&t, false)),
    ] {
        match colour {
            Some(c) => got.push((format!("{label} {route}"), c)),
            None if route == "export cpu" => {
                println!("Skipping {label}: this build cannot export");
                return Vec::new();
            }
            None => println!("{label}: {route} skipped"),
        }
    }
    got
}

#[test]
fn each_source_should_be_read_with_its_own_matrix_on_every_route() {
    // Mutation: dropping the input matrix on one route reads the BT.709 file as
    // BT.601 there and shifts its colour.
    for (name, tag) in [
        ("bt709", Some(ColorSpace::Bt709)),
        ("bt601", Some(ColorSpace::Smpte170m)),
    ] {
        let Some((src, _g)) = source(name, tag) else {
            return;
        };
        for (label, colour) in every_route(name, &Clip::new(&src)) {
            assert_near(&label, colour, PATCH);
        }
    }
}

#[test]
fn a_matrix_override_should_correct_an_untagged_source_on_every_route() {
    // BT.709 values with no tag, on a frame below 720 lines, are read as BT.601 and
    // shifted; the override reads them as they were written.
    let Some((src, _g)) = untagged_bt709_source("untagged709") else {
        return;
    };
    let assumed = every_route("assumed", &Clip::new(&src));
    for (label, colour) in &assumed {
        let off = colour
            .iter()
            .zip(PATCH)
            .map(|(&g, w)| (i32::from(g) - i32::from(w)).abs())
            .max()
            .unwrap();
        assert!(
            off > TOLERANCE,
            "{label}: an untagged SD file is read as BT.601: {colour:?}"
        );
    }
    let mut clip = Clip::new(&src);
    clip.interpretation = Interpretation {
        color_space: Some(ColorSpace::Bt709),
        ..Interpretation::default()
    };
    for (label, colour) in every_route("overridden", &clip) {
        assert_near(&label, colour, PATCH);
    }
}

#[test]
fn a_matrix_no_route_can_convert_should_be_refused() {
    let Some((src, _g)) = source("refused", Some(ColorSpace::Bt709)) else {
        return;
    };
    let mut clip = Clip::new(&src);
    clip.interpretation.color_space = Some(ColorSpace::Bt2020Ncl);
    let out = test_output_path("ycbcr_refused.mp4");
    let _g2 = FileGuard::new(out.clone());
    let result = timeline(clip).render_forcing_cpu(&out, EncoderConfig::builder().build());
    assert!(
        matches!(result, Err(TimelineError::SourceUnusable { .. })),
        "{result:?}"
    );
}

#[test]
fn an_output_matrix_other_than_bt709_should_be_refused() {
    // Every route writes BT.709; a BT.601 tag would mislabel the CPU route's values
    // while the encoder converted the GPU route's. Mutation: no check lets the two
    // exports disagree.
    let Some((src, _g)) = source("tag", Some(ColorSpace::Bt709)) else {
        return;
    };
    let out = test_output_path("ycbcr_tag.mp4");
    let _g2 = FileGuard::new(out.clone());
    let config = EncoderConfig::builder()
        .color(
            ff_format::ColorPrimaries::Bt709,
            ff_format::ColorTransfer::Bt709,
            ColorSpace::Smpte170m,
            ff_format::ColorRange::Limited,
        )
        .build();
    let result = timeline(Clip::new(&src)).render_forcing_cpu(&out, config);
    assert!(
        matches!(
            result,
            Err(TimelineError::Encode(
                ff_encode::EncodeError::InvalidConfig { .. }
            ))
        ),
        "{result:?}"
    );
}
