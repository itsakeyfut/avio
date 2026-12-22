//! A transport stream file is seekable, and a seek lands on the frame it asks for
//! (#1996).
//!
//! MPEG-TS allows timestamp discontinuities, which once read as "live" and refused
//! every seek; and its demuxer seeks by searching timestamps rather than an index,
//! so a seek can land on a predicted frame that decodes to wrong pixels with the
//! right timestamp. The sources are written here; each test skips where this
//! FFmpeg build cannot write or read them.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ff_decode::{AudioDecoder, DecodeError, SeekMode, VideoDecoder};
use ff_encode::{AudioCodec, VideoCodec, VideoEncoder};
use ff_format::{PixelFormat, PooledBuffer, Timestamp, VideoFrame};
use fixtures::{FileGuard, test_output_path};

/// A frame with detail in every block, so a predicted frame decoded without its
/// references comes out visibly wrong. A flat frame has no residual to get wrong.
fn textured(w: u32, h: u32, n: u32) -> VideoFrame {
    let mut y = vec![0u8; (w * h) as usize];
    for r in 0..h {
        for c in 0..w {
            let v = ((c * 7) ^ (r * 13)).wrapping_add(n * 5 + (c + n * 3) / 4) % 200 + 20;
            y[(r * w + c) as usize] = u8::try_from(v).unwrap();
        }
    }
    let chroma = (w / 2 * h / 2) as usize;
    VideoFrame::new(
        vec![
            PooledBuffer::standalone(y),
            PooledBuffer::standalone(vec![128; chroma]),
            PooledBuffer::standalone(vec![128; chroma]),
        ],
        vec![w as usize, (w / 2) as usize, (w / 2) as usize],
        w,
        h,
        PixelFormat::Yuv420p,
        Timestamp::default(),
        true,
    )
    .unwrap()
}

fn textured_ts(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("ts_seek_{tag}.ts"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(160, 120, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .build()
        .ok()?;
    for n in 0..30 {
        encoder.push_video(&textured(160, 120, n)).ok()?;
    }
    encoder.finish().ok()?;
    VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

fn luma(frame: &VideoFrame) -> Vec<u8> {
    frame.plane(0).unwrap().to_vec()
}

#[test]
fn an_exact_seek_on_a_transport_stream_should_return_the_frame_a_sequential_read_does() {
    // Mutation: decoding from wherever the timestamp search lands, without waiting
    // for a keyframe and backing off when it is late, returns 24 of these 30 frames
    // with the right timestamp and wrong pixels.
    let Some((src, _g)) = textured_ts("exact") else {
        return;
    };
    let mut decoder = VideoDecoder::open(&src).build().unwrap();
    assert!(!decoder.is_live(), "a transport stream file is not live");
    let mut sequential = Vec::new();
    while let Some(frame) = decoder.decode_one().unwrap() {
        sequential.push((frame.timestamp().as_duration(), luma(&frame)));
    }
    assert_eq!(sequential.len(), 30);
    for (i, (at, pixels)) in sequential.iter().enumerate() {
        let mut decoder = VideoDecoder::open(&src).build().unwrap();
        decoder.seek(*at, SeekMode::Exact).unwrap();
        let frame = decoder.decode_one().unwrap().unwrap();
        assert_eq!(frame.timestamp().as_duration(), *at, "frame {i}");
        assert!(
            luma(&frame) == *pixels,
            "frame {i} decoded wrong after a seek"
        );
    }
}

#[test]
fn an_audio_seek_on_a_transport_stream_file_should_land_at_the_target() {
    // The audio decoder reads "live" the same way. Mutation: the flag alone refuses
    // this seek with `SeekNotSupported`.
    let path = test_output_path("ts_seek_audio.ts");
    let _g = FileGuard::new(path.clone());
    let Ok(mut encoder) = VideoEncoder::create(&path)
        .audio(48_000, 2)
        .audio_codec(AudioCodec::Aac)
        .build()
    else {
        return;
    };
    for _ in 0..(2 * 48_000 / 1024) {
        if encoder
            .push_audio(&fixtures::silent_audio_frame(1024, 48_000))
            .is_err()
        {
            return;
        }
    }
    if encoder.finish().is_err() {
        return;
    }
    let Ok(mut decoder) = AudioDecoder::open(&path).build() else {
        return;
    };
    assert!(!decoder.is_live(), "a transport stream file is not live");
    decoder
        .seek(Duration::from_secs(1), SeekMode::Backward)
        .expect("a transport stream file seeks");
    let at = decoder
        .decode_one()
        .unwrap()
        .expect("a frame after the seek")
        .timestamp()
        .as_duration();
    // One AAC frame is about 21 ms; the seek may land a frame or two early.
    assert!(
        at <= Duration::from_secs(1) && at >= Duration::from_millis(950),
        "landed at {at:?}"
    );
}

fn write_playlist(path: &Path, segment: &str, ended: bool) {
    let end = if ended { "#EXT-X-ENDLIST\n" } else { "" };
    std::fs::write(
        path,
        format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:0\n\
             #EXTINF:1.0,\n{segment}\n{end}"
        ),
    )
    .unwrap();
}

#[test]
fn a_live_playlist_should_refuse_a_seek_and_an_ended_one_should_not() {
    // A playlist with no end has no known length, which is what keeps a live
    // stream live. Mutation: reading every input as not live lets the live
    // playlist seek; the flag alone refuses the ended one.
    let Some((segment, _g)) = textured_ts("hls_segment") else {
        return;
    };
    let name = segment.file_name().unwrap().to_str().unwrap().to_owned();
    for ended in [false, true] {
        let playlist = segment.with_file_name(format!("ts_seek_{ended}.m3u8"));
        let _gp = FileGuard::new(playlist.clone());
        write_playlist(&playlist, &name, ended);
        let Ok(mut decoder) = VideoDecoder::open(&playlist).build() else {
            println!("Skipping: this build cannot read an HLS playlist");
            return;
        };
        let seek = decoder.seek(Duration::from_millis(500), SeekMode::Keyframe);
        if ended {
            assert!(!decoder.is_live(), "an ended playlist is not live");
            assert!(seek.is_ok(), "an ended playlist seeks: {seek:?}");
        } else {
            assert!(decoder.is_live(), "a playlist with no end is live");
            assert!(
                matches!(seek, Err(DecodeError::SeekNotSupported)),
                "{seek:?}"
            );
        }
    }
}
