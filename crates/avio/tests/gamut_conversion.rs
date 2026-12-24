//! A source graded in other primaries is converted to BT.709 (#2015).
//!
//! The fixture holds the BT.2020 values of a saturated BT.709 colour, worked out
//! here with the standard conversion. Read with its BT.2020 primaries, by tag or by
//! override, it renders as the BT.709 colour; read as BT.709 it does not.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use avio::{
    Clip, EncoderConfig, FrameSink, Pacing, PlayerHandle, Timeline, TimelineError, TimelinePlayer,
};
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::FilterError;
use ff_format::{ColorPrimaries, ColorSpace, ColorTransfer, PixelFormat, VideoFrame};
use fixtures::{FileGuard, test_output_path};

/// The BT.709 colour the fixture stands for.
const WANT: [f64; 3] = [200.0, 40.0, 40.0];
const TOLERANCE: f64 = 8.0;

/// `WANT` as BT.2020 primaries hold it: BT.709 transfer undone, the 709 to 2020
/// matrix applied, the transfer done again.
fn in_bt2020() -> [u8; 3] {
    let linear = |v: f64| {
        let v = v / 255.0;
        if v < 0.081 {
            v / 4.5
        } else {
            ((v + 0.099) / 1.099).powf(1.0 / 0.45)
        }
    };
    let encode = |l: f64| {
        let v = if l < 0.018 {
            4.5 * l
        } else {
            1.099 * l.powf(0.45) - 0.099
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let level = (v * 255.0).round().clamp(0.0, 255.0) as u8;
        level
    };
    let [r, g, b] = WANT.map(linear);
    let m = [
        [0.6274, 0.3293, 0.0433],
        [0.0691, 0.9195, 0.0114],
        [0.0164, 0.0880, 0.8956],
    ];
    m.map(|row| encode(row[0] * r + row[1] * g + row[2] * b))
}

/// A lossless 64x64 source of the BT.2020 values, tagged with `primaries`.
fn source(
    tag: &str,
    primaries: ColorPrimaries,
    transfer: ColorTransfer,
) -> Option<(PathBuf, FileGuard)> {
    source_in(tag, primaries, transfer, PixelFormat::Yuv444p, false)
}

/// As [`source`], in `format`, with a second of sound when `sound`.
fn source_in(
    tag: &str,
    primaries: ColorPrimaries,
    transfer: ColorTransfer,
    format: PixelFormat,
    sound: bool,
) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("gamut_{tag}.mkv"));
    let guard = FileGuard::new(path.clone());
    let mut builder = VideoEncoder::create(&path)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Ffv1)
        .pixel_format(format)
        .color_space(ColorSpace::Bt709)
        .color_primaries(primaries)
        .color_transfer(transfer);
    if sound {
        builder = builder
            .audio(48_000, 2)
            .audio_codec(ff_encode::AudioCodec::Flac);
    }
    let mut encoder = builder.build().ok()?;
    let rgba: Vec<u8> = in_bt2020()
        .into_iter()
        .chain([255])
        .cycle()
        .take(64 * 64 * 4)
        .collect();
    for _ in 0..30 {
        encoder
            .push_video(&VideoFrame::from_rgba(64, 64, rgba.clone()).ok()?)
            .ok()?;
    }
    if sound {
        for _ in 0..47 {
            encoder
                .push_audio(&fixtures::silent_audio_frame(1024, 48_000))
                .ok()?;
        }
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

fn centre(rgba: &[u8], w: u32, h: u32) -> [f64; 3] {
    let i = ((h / 2 * w + w / 2) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2]].map(f64::from)
}

/// The colour the export shows, `None` where this build cannot build the graph.
fn exported(t: &Timeline, tag: &str, converts: bool) -> Option<[f64; 3]> {
    let out = test_output_path(&format!("gamut_out_{tag}.mp4"));
    let _g = FileGuard::new(out.clone());
    fixtures::route::install();
    match t.clone().render(&out, EncoderConfig::builder().build()) {
        Ok(()) => {}
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping {tag}: the graph could not be built here");
            return None;
        }
        Err(e) => panic!("{tag}: render failed: {e}"),
    }
    // The GPU route has no gamut conversion, so a converting clip must have
    // declined it (#2015).
    assert!(
        !converts
            || fixtures::route::taken()
                .last()
                .is_some_and(|r| r.starts_with("export compositor path=cpu")),
        "{tag}: the export took the CPU route: {:?}",
        fixtures::route::taken()
    );
    let mut d = ff_decode::VideoDecoder::open(&out)
        .output_format(PixelFormat::Rgba)
        .build()
        .unwrap();
    let f = d.decode_one().unwrap().unwrap();
    Some(centre(&f.to_rgba().unwrap(), f.width(), f.height()))
}

struct Sample {
    out: Arc<Mutex<Option<[f64; 3]>>>,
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

/// The colour the preview shows, on whichever compositor it picks.
fn previewed(t: &Timeline) -> [f64; 3] {
    let (mut runner, handle) = TimelinePlayer::open(t).expect("the preview opens");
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
        .expect("the preview delivered its frames")
}

fn off(got: [f64; 3]) -> f64 {
    got.iter()
        .zip(WANT)
        .map(|(g, w)| (g - w).abs())
        .fold(0.0, f64::max)
}

#[test]
fn a_bt2020_source_should_render_as_its_bt709_colour_by_tag_or_override() {
    // Mutation: no conversion step leaves the BT.2020 values as they are, a
    // visibly different colour; a GPU route that kept the clip would skip it.
    let (Some((tagged, _g1)), Some((mistagged, _g2))) = (
        source("tagged", ColorPrimaries::Bt2020, ColorTransfer::Bt709),
        source("mistagged", ColorPrimaries::Bt709, ColorTransfer::Bt709),
    ) else {
        return;
    };
    let mut overridden = Clip::new(&mistagged);
    overridden.interpretation.color_primaries = Some(ColorPrimaries::Bt2020);
    for (label, clip) in [("by tag", Clip::new(&tagged)), ("by override", overridden)] {
        let t = timeline(clip);
        let Some(export) = exported(&t, label, true) else {
            return;
        };
        assert!(
            off(export) <= TOLERANCE,
            "{label}: export shows {export:?}, want {WANT:?}"
        );
        let preview = previewed(&t);
        assert!(
            off(preview) <= TOLERANCE,
            "{label}: preview shows {preview:?}, want {WANT:?}"
        );
    }
    // Read as BT.709, the same values are the wrong colour.
    let Some(as_709) = exported(&timeline(Clip::new(&mistagged)), "as 709", false) else {
        return;
    };
    assert!(off(as_709) > 2.0 * TOLERANCE, "read as BT.709: {as_709:?}");
}

#[test]
fn an_hdr_transfer_should_be_refused_on_a_build_without_zscale() {
    if ff_filter::filter_available("zscale") {
        println!("Skipping: this build has zscale");
        return;
    }
    let Some((pq, _g)) = source("pq", ColorPrimaries::Bt2020, ColorTransfer::Pq) else {
        return;
    };
    let out = test_output_path("gamut_out_pq.mp4");
    let _go = FileGuard::new(out.clone());
    match timeline(Clip::new(&pq)).render(&out, EncoderConfig::builder().build()) {
        Err(TimelineError::SourceUnusable { reason, .. }) => {
            assert!(reason.contains("zimg"), "{reason}");
        }
        other => panic!("expected the PQ source refused, got {other:?}"),
    }
}

#[test]
fn a_10_bit_444_source_should_be_converted_by_its_tag() {
    // The probe names this format `Other`. Mutation: taking tags only from a format
    // `PixelFormat` names as YUV leaves it unconverted, its BT.2020 values shown.
    let Some((src, _g)) = source_in(
        "ten_bit",
        ColorPrimaries::Bt2020,
        ColorTransfer::Bt709,
        PixelFormat::Yuv444p10le,
        false,
    ) else {
        return;
    };
    let Some(export) = exported(&timeline(Clip::new(&src)), "ten_bit", true) else {
        return;
    };
    assert!(
        off(export) <= TOLERANCE,
        "export shows {export:?}, want {WANT:?}"
    );
}

#[test]
fn an_hdr_file_used_for_its_sound_should_render() {
    // Its picture is never shown, so its transfer is neither converted nor refused.
    // Mutation: checking every clip's video tags refuses the export.
    let Some((pq, _g)) = source_in(
        "pq_sound",
        ColorPrimaries::Bt2020,
        ColorTransfer::Pq,
        PixelFormat::Yuv444p,
        true,
    ) else {
        return;
    };
    let Some((plain, _g2)) = source("plain", ColorPrimaries::Bt709, ColorTransfer::Bt709) else {
        return;
    };
    let half = Duration::from_millis(500);
    let t = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&plain).trim(Duration::ZERO, half)])
        .audio_track(vec![Clip::new(&pq).trim(Duration::ZERO, half)])
        .build()
        .unwrap();
    let out = test_output_path("gamut_out_pq_sound.mp4");
    let _go = FileGuard::new(out.clone());
    match t.render(&out, EncoderConfig::builder().build()) {
        Ok(()) | Err(TimelineError::Filter(FilterError::BuildFailed)) => {}
        Err(e) => panic!("a file used for its sound renders: {e}"),
    }
}

#[test]
fn a_source_with_alpha_should_not_be_converted_silently() {
    // `colorspace` has no alpha, so the conversion would make the clip opaque.
    // Mutation: no check renders it with its transparency lost.
    let Some((src, _g)) = source_in(
        "alpha",
        ColorPrimaries::Bt2020,
        ColorTransfer::Bt709,
        PixelFormat::Yuva444p10le,
        false,
    ) else {
        return;
    };
    let out = test_output_path("gamut_out_alpha.mp4");
    let _go = FileGuard::new(out.clone());
    let result =
        timeline(Clip::new(&src)).render_forcing_cpu(&out, EncoderConfig::builder().build());
    assert!(
        matches!(result, Err(TimelineError::SourceUnusable { ref reason, .. }) if reason.contains("alpha")),
        "{result:?}"
    );
}
