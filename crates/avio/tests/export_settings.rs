//! The output settings on `EncoderConfig` reach the written file (#1888).
//!
//! Each setting is read back off the file rather than off the config. Where this
//! build cannot encode or compose, the test skips on that reason.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{Clip, EncoderConfig, Timeline, TimelineError};
use ff_encode::{H264Options, H264Profile, H265Options, VideoCodecOptions};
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

/// Renders `t` with `config`, or `None` where this build cannot run the export at
/// all. Whether it can is decided by a render with the default config; once that
/// one succeeds, the configured render has to succeed too, so a setting that breaks
/// the encode fails the test rather than skipping it.
fn render(t: &Timeline, config: EncoderConfig, tag: &str) -> Option<(PathBuf, FileGuard)> {
    let baseline = test_output_path(&format!("export_settings_{tag}_baseline.mp4"));
    let _gb = FileGuard::new(baseline.clone());
    match t
        .clone()
        .render_forcing_cpu(&baseline, EncoderConfig::builder().build())
    {
        Ok(()) => {}
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping {tag}: the graph could not be built here");
            return None;
        }
        Err(TimelineError::Encode(e)) => {
            println!("Skipping {tag}: this build cannot encode the default export: {e}");
            return None;
        }
        Err(e) => panic!("{tag}: the default render failed: {e}"),
    }
    let out = test_output_path(&format!("export_settings_{tag}.mp4"));
    let guard = FileGuard::new(out.clone());
    t.clone()
        .render_forcing_cpu(&out, config)
        .unwrap_or_else(|e| panic!("{tag}: the configured render failed: {e}"));
    Some((out, guard))
}

/// Where the first `atom` starts in `file`.
fn atom_at(file: &[u8], atom: &[u8; 4]) -> Option<usize> {
    file.windows(4).position(|w| w == atom)
}

#[test]
fn colour_tags_should_be_written_to_the_video_stream() {
    // Mutation: not passing a tag to the encoder leaves it unspecified.
    let Some((src, _g)) = source("colour") else {
        return;
    };
    let config = EncoderConfig::builder()
        .color(
            ColorPrimaries::Bt709,
            ColorTransfer::Smpte170m,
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
    // The probe reads no transfer, so it is read off the MP4 `colr` atom: `nclx`, then
    // primaries, transfer and matrix as big-endian codes (1 = BT.709, 6 = SMPTE 170M).
    // A transfer that differs from the others also shows a swapped argument.
    let bytes = std::fs::read(&out).unwrap();
    let colr = atom_at(&bytes, b"colr").expect("a colr atom");
    assert_eq!(&bytes[colr + 4..colr + 14], b"nclx\x00\x01\x00\x06\x00\x01");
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
        println!("Skipping: this build cannot write the lossless source");
        return;
    };
    let t = timeline(&src, None);
    let Some((default, _gd)) = render(&t, EncoderConfig::builder().build(), "gop_default") else {
        return;
    };
    let every_frame = VideoCodecOptions::H264({
        let mut opts = H264Options::default();
        opts.gop_size = 1;
        opts.bframes = 0;
        opts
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
        println!("Skipping: the export or its bitrate could not be read here");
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

#[test]
fn a_profile_and_level_should_be_written_to_the_stream() {
    // Read off the `avcC` record: profile at +5, level at +7 from the atom's name.
    // Mutation: not passing the options writes the default High profile.
    let Some((src, _g)) = source("profile") else {
        return;
    };
    let options = VideoCodecOptions::H264({
        let mut opts = H264Options::default();
        opts.profile = H264Profile::Baseline;
        opts.level = Some(30);
        opts.bframes = 0;
        opts
    });
    let config = EncoderConfig::builder()
        .video_codec_options(options)
        .build();
    let Some((out, _go)) = render(&timeline(&src, None), config, "profile") else {
        return;
    };
    let bytes = std::fs::read(&out).unwrap();
    let avcc = atom_at(&bytes, b"avcC").expect("an avcC record");
    assert_eq!(
        (bytes[avcc + 5], bytes[avcc + 7]),
        (66, 30),
        "Baseline at level 3.0"
    );
}

#[test]
fn codec_options_of_another_codec_should_be_refused() {
    // H.265 options on an H.264 export would set H.265's profile on libx264 and
    // report success. Mutation: no check renders it.
    let Some((src, _g)) = source("mismatch") else {
        return;
    };
    let config = EncoderConfig::builder()
        .video_codec_options(VideoCodecOptions::H265(H265Options::default()))
        .build();
    let out = test_output_path("export_settings_mismatch.mp4");
    let _go = FileGuard::new(out.clone());
    let result = timeline(&src, None).render_forcing_cpu(&out, config);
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

#[test]
fn a_default_export_should_be_tagged_bt709_limited() {
    // Every route writes BT.709 limited (#1986), so that is what an export says it is
    // without being asked. Mutation: not tagging leaves the stream unspecified, and a
    // player reads a 64-line file as BT.601.
    let Some((src, _g)) = source("default_tags") else {
        return;
    };
    let Some((out, _go)) = render(
        &timeline(&src, None),
        EncoderConfig::builder().build(),
        "default_tags",
    ) else {
        return;
    };
    let info = ff_probe::open(&out).unwrap();
    let video = &info.video_streams()[0];
    assert_eq!(video.color_primaries(), ColorPrimaries::Bt709);
    assert_eq!(video.color_space(), ColorSpace::Bt709);
    assert_eq!(video.color_range(), ColorRange::Limited);
    let bytes = std::fs::read(&out).unwrap();
    let colr = atom_at(&bytes, b"colr").expect("a colr atom");
    assert_eq!(&bytes[colr + 4..colr + 14], b"nclx\x00\x01\x00\x01\x00\x01");
}
