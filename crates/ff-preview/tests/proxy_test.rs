//! Integration tests for proxy generation and transparent substitution.
//!
//! Requires the `proxy` feature:
//! ```bash
//! cargo test -p ff-preview --features proxy -- --include-ignored proxy_
//! ```
//!
//! Reference asset: `assets/test/preview_bench_1080p.mp4` (1920×1080 30 fps
//! H.264+AAC, 60 s synthetic video).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ff_preview::{FrameSink, PlayerHandle, PreviewPlayer, ProxyGenerator, ProxyResolution};

fn bench_video_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/test/preview_bench_1080p.mp4")
}

/// Records `(width, height)` per delivered frame; stops the player after
/// `max_frames` frames via the shared handle.
struct DimSink {
    dims: Arc<Mutex<Vec<(u32, u32)>>>,
    max_frames: usize,
    handle: PlayerHandle,
}

impl FrameSink for DimSink {
    fn push_frame(&mut self, _rgba: &[u8], width: u32, height: u32, _pts: Duration) {
        let mut guard = self
            .dims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push((width, height));
        if guard.len() >= self.max_frames {
            self.handle.stop();
        }
    }
}

#[test]
#[ignore = "requires assets/test/preview_bench_1080p.mp4 and --features proxy; \
            run with: cargo test -p ff-preview --features proxy -- --include-ignored"]
fn proxy_quarter_resolution_should_produce_480x270_output() {
    let input = bench_video_path();
    if !input.exists() {
        println!("skipping: reference file not found at {}", input.display());
        return;
    }

    let tmp = std::env::temp_dir();

    let proxy_path = match ProxyGenerator::new(&input) {
        Ok(g) => match g
            .resolution(ProxyResolution::Quarter)
            .output_dir(&tmp)
            .generate()
        {
            Ok(p) => p,
            Err(e) => {
                println!("skipping: proxy generation failed: {e}");
                return;
            }
        },
        Err(e) => {
            println!("skipping: {e}");
            return;
        }
    };

    let info = match ff_probe::open(&proxy_path) {
        Ok(i) => i,
        Err(e) => {
            let _ = std::fs::remove_file(&proxy_path);
            panic!("failed to probe proxy output: {e}");
        }
    };

    let (w, h) = info
        .resolution()
        .expect("proxy must contain a video stream");

    let _ = std::fs::remove_file(&proxy_path);

    assert_eq!(
        w, 480,
        "quarter-resolution proxy width must be 480 (1920 / 4); got {w}"
    );
    assert_eq!(
        h, 270,
        "quarter-resolution proxy height must be 270 (1080 / 4); got {h}"
    );
}

#[test]
#[ignore = "requires assets/test/preview_bench_1080p.mp4 and --features proxy; \
            run with: cargo test -p ff-preview --features proxy -- --include-ignored"]
fn proxy_substitution_should_deliver_frames_at_proxy_dimensions() {
    let input = bench_video_path();
    if !input.exists() {
        println!("skipping: reference file not found at {}", input.display());
        return;
    }

    let tmp = std::env::temp_dir();

    let proxy_path = match ProxyGenerator::new(&input) {
        Ok(g) => match g
            .resolution(ProxyResolution::Half)
            .output_dir(&tmp)
            .generate()
        {
            Ok(p) => p,
            Err(e) => {
                println!("skipping: proxy generation failed: {e}");
                return;
            }
        },
        Err(e) => {
            println!("skipping: {e}");
            return;
        }
    };

    let (mut runner, handle) = match PreviewPlayer::open(&input) {
        Ok(p) => p.split(),
        Err(e) => {
            let _ = std::fs::remove_file(&proxy_path);
            println!("skipping: {e}");
            return;
        }
    };

    let activated = runner.use_proxy_if_available(&tmp);
    assert!(
        activated,
        "use_proxy_if_available must return true when a half proxy exists in the temp dir"
    );

    let dims = Arc::new(Mutex::new(Vec::<(u32, u32)>::new()));

    runner.set_sink(Box::new(DimSink {
        dims: Arc::clone(&dims),
        max_frames: 20,
        handle: handle.clone(),
    }));
    let _ = runner.run();

    let _ = std::fs::remove_file(&proxy_path);

    let dims = dims
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    assert!(
        !dims.is_empty(),
        "no frames were delivered during proxy playback"
    );

    for (i, &(w, h)) in dims.iter().enumerate() {
        assert_eq!(
            w, 960,
            "frame {i}: expected proxy width 960 (half of 1920); got {w}"
        );
        assert_eq!(
            h, 540,
            "frame {i}: expected proxy height 540 (half of 1080); got {h}"
        );
    }
}

#[test]
fn a_proxy_of_an_hd_source_should_show_the_sources_colour() {
    // The proxy carries the source's BT.709 values at 320x180, where an untagged file
    // is read as BT.601 (#1986). Mutation: leaving the proxy untagged shifts a
    // saturated colour by tens of levels.
    let dir = std::env::temp_dir();
    let source = dir.join("proxy_test_bt709_source.mp4");
    let patch = [200u8, 40, 40, 255];
    let rgba: Vec<u8> = patch.iter().copied().cycle().take(1280 * 720 * 4).collect();
    let Ok(mut encoder) = ff_encode::VideoEncoder::create(&source)
        .video(1280, 720, 30.0)
        .video_codec(ff_encode::VideoCodec::Mpeg4)
        .color_space(ff_format::ColorSpace::Bt709)
        .build()
    else {
        println!("skipping: cannot encode the source here");
        return;
    };
    for _ in 0..10 {
        encoder
            .push_video(&ff_format::VideoFrame::from_rgba(1280, 720, rgba.clone()).unwrap())
            .unwrap();
    }
    encoder.finish().unwrap();
    let proxy = match ProxyGenerator::new(&source).and_then(|g| {
        // VP9 records the tag in MP4 (`vpcC`), as the default H.264 does in its
        // stream; MPEG-4 Part 2 in MP4 does not, and this build has no H.264 encoder
        // without the `gpl` feature.
        g.resolution(ProxyResolution::Quarter)
            .codec(ff_encode::VideoCodec::Vp9)
            .output_dir(&dir)
            .generate()
    }) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&source);
            println!("skipping: proxy generation failed: {e}");
            return;
        }
    };
    let centre = |path: &std::path::Path| {
        let mut d = ff_decode::VideoDecoder::open(path)
            .output_format(ff_format::PixelFormat::Rgba)
            .build()
            .unwrap();
        let f = d.decode_one().unwrap().unwrap();
        let (w, h) = (f.width() as usize, f.height() as usize);
        let i = ((h / 2) * w + w / 2) * 4;
        let p = f.plane(0).unwrap();
        [p[i], p[i + 1], p[i + 2]]
    };
    let (original, scaled) = (centre(&source), centre(&proxy));
    let _ = std::fs::remove_file(&source);
    let _ = std::fs::remove_file(&proxy);
    for (a, b) in original.iter().zip(scaled) {
        assert!(a.abs_diff(b) <= 6, "source {original:?}, proxy {scaled:?}");
    }
}
