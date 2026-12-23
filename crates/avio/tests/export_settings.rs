//! The output settings on `EncoderConfig` reach the written file (#1888).
//!
//! Each setting is read back off the file rather than off the config. Where this
//! build cannot encode or compose, the test skips on that reason.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{H264Options, VideoCodecOptions};
use ff_filter::FilterError;
use ff_format::{ColorPrimaries, ColorRange, ColorSpace, ColorTransfer};
use fixtures::{FileGuard, make_source_file, test_output_path, write_tone_wav};

fn source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("export_settings_{tag}_src.mp4"));
    let guard = FileGuard::new(path.clone());
    make_source_file(&path, 64, 64, 30.0, 60, 120, 128, 128)?;
    Some((path, guard))
}

/// A lossless 64x64 source holding one fixed noise texture: costly as a key frame,
/// next to free as a repeat of the frame before it.
fn textured_source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    use ff_common::PooledBuffer;
    use ff_encode::{VideoCodec, VideoEncoder};
    use ff_format::{PixelFormat, Timestamp, VideoFrame};
    let path = test_output_path(&format!("export_settings_{tag}_src.mkv"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Ffv1)
        .build()
        .ok()?;
    let mut state = 0x1234_5678_u32;
    let luma: Vec<u8> = (0..64 * 64)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect();
    for _ in 0..60 {
        let frame = VideoFrame::new(
            vec![
                PooledBuffer::standalone(luma.clone()),
                PooledBuffer::standalone(vec![128; 32 * 32]),
                PooledBuffer::standalone(vec![128; 32 * 32]),
            ],
            vec![64, 32, 32],
            64,
            64,
            PixelFormat::Yuv420p,
            Timestamp::default(),
            true,
        )
        .ok()?;
        encoder.push_video(&frame).ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn timeline(src: &Path, sound: Option<&Path>) -> Timeline {
    let mut b = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![
            Clip::new(src).trim(Duration::ZERO, Duration::from_secs(2)),
        ]);
    if let Some(sound) = sound {
        b = b.audio_track(vec![
            Clip::new(sound).trim(Duration::ZERO, Duration::from_secs(2)),
        ]);
    }
    b.build().unwrap()
}

/// Renders `t` with `config`, `None` where this build cannot.
fn render(t: &Timeline, config: EncoderConfig, tag: &str) -> Option<(PathBuf, FileGuard)> {
    let out = test_output_path(&format!("export_settings_{tag}.mp4"));
    let guard = FileGuard::new(out.clone());
    match t.clone().render_forcing_cpu(&out, config) {
        Ok(()) => Some((out, guard)),
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping {tag}: the graph could not be built here");
            None
        }
        Err(TimelineError::Encode(e)) => {
            println!("Skipping {tag}: this build cannot encode it: {e}");
            None
        }
        Err(e) => panic!("{tag}: render failed: {e}"),
    }
}

#[test]
fn colour_tags_should_be_written_to_the_video_stream() {
    // Mutation: not passing a tag to the encoder leaves the stream unspecified.
    let Some((src, _g)) = source("colour") else {
        return;
    };
    let config = EncoderConfig::builder()
        .color(
            ColorPrimaries::Bt709,
            ColorTransfer::Bt709,
            ColorSpace::Bt709,
            ColorRange::Limited,
        )
        .build();
    let Some((out, _go)) = render(&timeline(&src, None), config, "colour") else {
        return;
    };
    let info = ff_probe::open(&out).unwrap();
    let video = &info.video_streams()[0];
    assert_eq!(video.color_primaries(), ColorPrimaries::Bt709);
    assert_eq!(video.color_space(), ColorSpace::Bt709);
    assert_eq!(video.color_range(), ColorRange::Limited);
}

/// Where the first `atom` starts in `file`.
fn atom_at(file: &[u8], atom: &[u8; 4]) -> Option<usize> {
    file.windows(4).position(|w| w == atom)
}

#[test]
fn faststart_should_put_the_index_before_the_media() {
    // Mutation: not passing faststart leaves `moov` after `mdat`, where the muxer
    // writes it by default.
    let Some((src, _g)) = source("faststart") else {
        return;
    };
    let t = timeline(&src, None);
    let Some((plain, _gp)) = render(&t, EncoderConfig::builder().build(), "plain") else {
        return;
    };
    let Some((fast, _gf)) = render(&t, EncoderConfig::builder().faststart().build(), "fast") else {
        return;
    };
    let order = |path: &Path| {
        let bytes = std::fs::read(path).unwrap();
        (
            atom_at(&bytes, b"moov").unwrap(),
            atom_at(&bytes, b"mdat").unwrap(),
        )
    };
    let (moov, mdat) = order(&plain);
    assert!(
        moov > mdat,
        "the default writes the index last: moov={moov} mdat={mdat}"
    );
    let (moov, mdat) = order(&fast);
    assert!(
        moov < mdat,
        "faststart writes it first: moov={moov} mdat={mdat}"
    );
}

#[test]
fn codec_options_should_reach_the_encoder() {
    // A still picture costs one key frame per group of pictures and next to nothing
    // between them, so a group of one frame makes the file several times larger.
    // Mutation: not passing the options keeps the default group of 250.
    let Some((src, _g)) = textured_source("gop") else {
        return;
    };
    let t = timeline(&src, None);
    let Some((default, _gd)) = render(&t, EncoderConfig::builder().build(), "gop_default") else {
        return;
    };
    let every_frame = VideoCodecOptions::H264(H264Options {
        gop_size: 1,
        bframes: 0,
        ..H264Options::default()
    });
    let config = EncoderConfig::builder()
        .video_codec_options(every_frame)
        .build();
    let Some((intra, _gi)) = render(&t, config, "gop_one") else {
        return;
    };
    let size = |p: &Path| std::fs::metadata(p).unwrap().len();
    let (default, intra) = (size(&default), size(&intra));
    assert!(
        intra > default * 3,
        "a key frame on every frame is much larger: default={default} intra={intra}"
    );
}

#[test]
fn audio_bitrate_should_reach_the_encoder() {
    // Mutation: not passing it keeps the encoder's default for both renders.
    let Some((src, _g)) = source("abr") else {
        return;
    };
    let wav = test_output_path("export_settings_abr.wav");
    let _gw = FileGuard::new(wav.clone());
    write_tone_wav(&wav, 48_000, 2, 16, 2.0);
    let t = timeline(&src, Some(&wav));
    let rate = |bitrate: u64, tag: &str| {
        let config = EncoderConfig::builder().audio_bitrate(bitrate).build();
        let (out, guard) = render(&t, config, tag)?;
        let info = ff_probe::open(&out).unwrap();
        let measured = info.audio_streams()[0].bitrate();
        drop(guard);
        measured
    };
    let (Some(low), Some(high)) = (rate(48_000, "abr_low"), rate(256_000, "abr_high")) else {
        return;
    };
    assert!(
        high > low * 2,
        "the higher bitrate is used: low={low} high={high}"
    );
}

#[test]
fn metadata_should_be_written_as_file_tags() {
    // Mutation: not passing the tags writes none.
    let Some((src, _g)) = source("meta") else {
        return;
    };
    let config = EncoderConfig::builder()
        .metadata("title", "A Title")
        .metadata("artist", "Someone")
        .build();
    let Some((out, _go)) = render(&timeline(&src, None), config, "meta") else {
        return;
    };
    let info = ff_probe::open(&out).unwrap();
    assert_eq!(info.metadata_value("title"), Some("A Title"));
    assert_eq!(info.metadata_value("artist"), Some("Someone"));
}

#[test]
fn a_range_tag_should_replace_the_encoders_own() {
    // The stream is tagged limited without being asked, so the range is checked with
    // the other value. Mutation: not passing the range leaves it limited.
    let Some((src, _g)) = source("range") else {
        return;
    };
    let config = EncoderConfig::builder()
        .color(
            ColorPrimaries::Bt709,
            ColorTransfer::Bt709,
            ColorSpace::Bt709,
            ColorRange::Full,
        )
        .build();
    let Some((out, _go)) = render(&timeline(&src, None), config, "range") else {
        return;
    };
    let info = ff_probe::open(&out).unwrap();
    assert_eq!(info.video_streams()[0].color_range(), ColorRange::Full);
}
