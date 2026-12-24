//! A source whose alpha is premultiplied composites as it should once overridden,
//! on both export routes and the preview (#1981).
//!
//! The source is a ProRes 4444 clip of red premultiplied at half alpha (RGB 64,
//! alpha 128; straight, 128) over a black clip: a moving picture, because the GPU
//! route declines a still. Read as straight, as every route reads a source by
//! default, it is multiplied by its alpha a second time and comes out near 32; read
//! as premultiplied, near 64. A straight colour below full keeps a clamp from
//! hiding a wrong division. At half opacity the levels halve. The renders need the
//! composition graph, which CI's minimal Linux FFmpeg cannot build; they skip on
//! that alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::PathBuf;
use std::time::Duration;

use avio::{AlphaMode, Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{ProResOptions, ProResProfile, VideoCodec, VideoCodecOptions, VideoEncoder};
use ff_filter::FilterError;
use ff_format::VideoFrame;
use fixtures::{FileGuard, test_output_path, yuv420p_frame};

/// `(alpha mode, opacity)`, in the order [`LEVELS`] expects.
const CASES: [(Option<AlphaMode>, f32); 4] = [
    (None, 1.0),
    (Some(AlphaMode::Premultiplied), 1.0),
    (None, 0.5),
    (Some(AlphaMode::Premultiplied), 0.5),
];

/// The red level each case composites to over black.
const LEVELS: [u8; 4] = [32, 64, 16, 32];

fn assert_levels(red: &[u8], route: &str) {
    for ((level, expected), (alpha, opacity)) in red.iter().zip(LEVELS).zip(CASES) {
        assert!(
            level.abs_diff(expected) <= 3,
            "{route}, {alpha:?} at opacity {opacity}: {level}, expected {expected}: {red:?}"
        );
    }
}

/// The graphic and the black clip under it.
struct Sources {
    graphic: PathBuf,
    black: PathBuf,
    _guards: [FileGuard; 2],
}

/// The sources, or `None` where this build cannot write or read them.
fn sources(tag: &str) -> Option<Sources> {
    let graphic = test_output_path(&format!("alpha_mode_{tag}.mov"));
    let gg = FileGuard::new(graphic.clone());
    let Ok(mut encoder) = VideoEncoder::create(&graphic)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::ProRes)
        .codec_options(VideoCodecOptions::ProRes({
            let mut opts = ProResOptions::default();
            opts.profile = ProResProfile::P4444;
            opts
        }))
        .build()
    else {
        println!("Skipping: this build cannot write ProRes 4444");
        return None;
    };
    let red: Vec<u8> = (0..64 * 64).flat_map(|_| [64u8, 0, 0, 128]).collect();
    for _ in 0..30 {
        encoder
            .push_video(&VideoFrame::from_rgba(64, 64, red.clone()).unwrap())
            .unwrap();
    }
    encoder.finish().unwrap();
    let black = test_output_path(&format!("alpha_mode_{tag}_black.mp4"));
    let gb = FileGuard::new(black.clone());
    let Ok(mut encoder) = VideoEncoder::create(&black)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .build()
    else {
        println!("Skipping: this build cannot write the black clip");
        return None;
    };
    for _ in 0..30 {
        encoder
            .push_video(&yuv420p_frame(64, 64, 16, 128, 128))
            .unwrap();
    }
    encoder.finish().unwrap();
    for path in [&graphic, &black] {
        if let Err(e) = ff_decode::VideoDecoder::open(path).build() {
            println!("Skipping: this build cannot decode the sources: {e}");
            return None;
        }
    }
    Some(Sources {
        graphic,
        black,
        _guards: [gg, gb],
    })
}

fn timeline(s: &Sources, alpha: Option<AlphaMode>, opacity: f32) -> Timeline {
    let second = Duration::from_secs(1);
    let mut graphic = Clip::new(&s.graphic).trim(Duration::ZERO, second);
    graphic.interpretation.alpha_mode = alpha;
    graphic.opacity = opacity;
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![Clip::new(&s.black).trim(Duration::ZERO, second)])
        .video_track(vec![graphic])
        .build()
        .unwrap()
}

/// The red level at the centre of the export's first frame, or `None` where this
/// build cannot run the composition.
fn exported_red(t: Timeline, out: &PathBuf, cpu: bool) -> Option<u8> {
    let config = EncoderConfig::builder().build();
    let result = if cpu {
        t.render_forcing_cpu(out, config)
    } else {
        t.render(out, config)
    };
    match result {
        Ok(()) => {}
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping: this build lacks a filter the chain needs: {reason}");
            return None;
        }
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping: the graph could not be built here");
            return None;
        }
        Err(e) => panic!("render failed: {e}"),
    }
    let mut decoder = ff_decode::VideoDecoder::open(out)
        .output_format(ff_format::PixelFormat::Rgba)
        .build()
        .expect("the export decodes");
    let frame = decoder.decode_one().unwrap().unwrap();
    Some(frame.plane(0).unwrap()[(32 * 64 + 32) * 4])
}

#[test]
fn an_alpha_override_should_change_the_composite_on_both_export_routes() {
    // Mutations: leaving out the unpremultiply step, or mapping it to nothing on the
    // GPU route, composites the overridden graphic as if straight; dividing after
    // the CPU composite's opacity pre-step cancels the opacity.
    #[cfg(feature = "gpu")]
    let gpu = avio::GpuCompositor::new().is_some();
    #[cfg(not(feature = "gpu"))]
    let gpu = false;
    #[cfg(feature = "gpu")]
    fixtures::route::install();
    let Some(s) = sources("export") else {
        return;
    };
    for cpu in [true, false] {
        if !cpu && !gpu {
            continue;
        }
        let mut red = Vec::new();
        for (alpha, opacity) in CASES {
            let out = test_output_path(&format!(
                "alpha_mode_{cpu}_{}_{opacity}.mp4",
                alpha.is_some()
            ));
            let _go = FileGuard::new(out.clone());
            let Some(level) = exported_red(timeline(&s, alpha, opacity), &out, cpu) else {
                return;
            };
            #[cfg(feature = "gpu")]
            if !cpu {
                let routes = fixtures::route::taken();
                assert!(
                    routes
                        .last()
                        .is_some_and(|r| r.starts_with("export compositor path=gpu")),
                    "the graphic has to take the GPU route: {routes:?}"
                );
            }
            red.push(level);
        }
        assert_levels(&red, &format!("cpu: {cpu}"));
    }
}

#[test]
fn a_frame_in_a_format_no_pixel_format_names_should_decode_to_its_colour() {
    // ProRes 4444 decodes to 12-bit 4:4:4 with alpha, which no `PixelFormat`
    // names. Asked for no particular format, the decoder converts it, to RGBA since
    // it has alpha (#2005). Mutation: handing the frame out labelled as 8-bit 4:2:0
    // reads its 12-bit planes as such and returns the wrong colour.
    let Some(s) = sources("decode") else {
        return;
    };
    let mut decoder = ff_decode::VideoDecoder::open(&s.graphic).build().unwrap();
    let frame = decoder.decode_one().unwrap().unwrap();
    assert_eq!(frame.format(), ff_format::PixelFormat::Rgba);
    let px = &frame.plane(0).unwrap()[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4];
    for (got, want) in px.iter().zip([64u8, 0, 0, 128]) {
        assert!(got.abs_diff(want) <= 2, "{px:?}");
    }
}

#[cfg(feature = "preview")]
mod preview {
    use super::*;
    use std::sync::{Arc, Mutex};

    use avio::{PlayerHandle, TimelinePlayer};
    use ff_preview::FrameSink;

    struct Centre {
        red: Arc<Mutex<Option<u8>>>,
        handle: PlayerHandle,
    }

    impl FrameSink for Centre {
        fn push_frame(&mut self, rgba: &[u8], w: u32, _h: u32, pts: Duration) {
            if pts >= Duration::from_millis(300) {
                let i = (32 * w as usize + 32) * 4;
                self.red.lock().unwrap().get_or_insert(rgba[i]);
                self.handle.stop();
            }
        }
    }

    #[test]
    fn an_alpha_override_should_change_the_preview() {
        // The moving graphic and a PNG still of the same pixels, which the preview
        // decodes by different paths. Mutations: building the preview layer without
        // the head steps the export uses composites the overridden graphic as if
        // straight; decoding a ProRes 4444 frame without converting it from a
        // format no `PixelFormat` names reads its planes as 8-bit 4:2:0 and gets
        // the colour wrong (#2005).
        let Some(mut s) = sources("preview") else {
            return;
        };
        let png = test_output_path("alpha_mode_preview.png");
        let _gp = FileGuard::new(png.clone());
        let mut img = image::RgbaImage::new(64, 64);
        for p in img.pixels_mut() {
            *p = image::Rgba([64, 0, 0, 128]);
        }
        img.save(&png).unwrap();
        for (graphic, name) in [(s.graphic.clone(), "ProRes 4444"), (png, "PNG still")] {
            s.graphic = graphic;
            let mut red = Vec::new();
            for (alpha, opacity) in CASES {
                let slot = Arc::new(Mutex::new(None));
                let (mut runner, handle) =
                    TimelinePlayer::open(&timeline(&s, alpha, opacity)).expect("opens");
                runner.set_pacing(avio::Pacing::Unpaced);
                runner.set_sink(Box::new(Centre {
                    red: Arc::clone(&slot),
                    handle,
                }));
                runner.run().expect("runs");
                red.push(slot.lock().unwrap().expect("the preview rendered a frame"));
            }
            assert_levels(&red, &format!("preview, {name}"));
        }
    }
}
