//! A frame in a format no `PixelFormat` names is converted, not relabelled, when the
//! decoder is asked for no particular output format (#2005); a format it does name
//! passes through with its range.
//!
//! The ProRes 4444 case, with alpha, is in `alpha_mode.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use ff_format::{ColorRange, PixelFormat};
use fixtures::{FileGuard, test_output_path};

#[test]
fn a_full_range_jpeg_frame_should_pass_through_with_its_range() {
    // A JPEG decodes to yuvj420p, whose planes are yuv420p's. For grey at full
    // range the luma is the RGB level, which the decoder's RGBA output reads off
    // the same file. Mutation: leaving the JPEG formats unnamed converts the frame,
    // which squeezes the luma towards limited range and drops the full-range tag.
    let path = test_output_path("unnamed_formats_grey.jpg");
    let _g = FileGuard::new(path.clone());
    let grey: Vec<u8> = (0..64 * 64).flat_map(|_| [224u8, 224, 224, 255]).collect();
    let frame = ff_format::VideoFrame::from_rgba(64, 64, grey).unwrap();
    let encoded = ff_encode::ImageEncoder::create(&path)
        .build()
        .and_then(|encoder| encoder.encode(&frame));
    if let Err(e) = encoded {
        println!("Skipping: this build cannot write a JPEG: {e}");
        return;
    }
    let Ok(mut decoder) = ff_decode::VideoDecoder::open(&path).build() else {
        println!("Skipping: this build cannot decode a JPEG");
        return;
    };
    let frame = decoder.decode_one().unwrap().unwrap();
    assert_eq!(frame.format(), PixelFormat::Yuv420p);
    assert_eq!(frame.color_range(), ColorRange::Full);
    let luma = frame.plane(0).unwrap()[32 * frame.stride(0).unwrap() + 32];
    let rgba = ff_decode::VideoDecoder::open(&path)
        .output_format(PixelFormat::Rgba)
        .build()
        .unwrap()
        .decode_one()
        .unwrap()
        .unwrap();
    let level = rgba.plane(0).unwrap()[(32 * 64 + 32) * 4];
    assert!(luma.abs_diff(level) <= 1, "luma {luma}, RGB level {level}");
}

#[test]
fn a_frame_in_an_unnamed_format_without_alpha_should_decode_to_its_colour() {
    // A 16-bit RGB PNG decodes to rgb48be, which no `PixelFormat` names and which
    // has no alpha, so it is converted to yuv420p. Mutation: relabelling it reads
    // its 16-bit samples as 8-bit 4:2:0 planes.
    let path = test_output_path("unnamed_formats_red16.png");
    let _g = FileGuard::new(path.clone());
    image::ImageBuffer::<image::Rgb<u16>, Vec<u16>>::from_pixel(64, 64, image::Rgb([65_535, 0, 0]))
        .save(&path)
        .unwrap();
    let Ok(mut decoder) = ff_decode::VideoDecoder::open(&path).build() else {
        println!("Skipping: this build cannot decode a PNG");
        return;
    };
    let frame = decoder.decode_one().unwrap().unwrap();
    assert_eq!(frame.format(), PixelFormat::Yuv420p);
    // Full red in limited BT.601: Y 81, U 90, V 240.
    let centre =
        |plane: usize, x: usize| frame.plane(plane).unwrap()[x * frame.stride(plane).unwrap() + x];
    let (y, u, v) = (centre(0, 32), centre(1, 16), centre(2, 16));
    for (got, want) in [(y, 81u8), (u, 90), (v, 240)] {
        assert!(got.abs_diff(want) <= 3, "yuv ({y}, {u}, {v})");
    }
}
