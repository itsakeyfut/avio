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

/// The first pixel of `path` as the image decoder hands it out.
fn image_decoded(path: &std::path::Path) -> Option<(PixelFormat, Vec<u8>)> {
    let decoder = match ff_decode::ImageDecoder::open(path).build() {
        Ok(decoder) => decoder,
        Err(e) => {
            println!("Skipping: this build cannot decode the image: {e}");
            return None;
        }
    };
    let frame = decoder.decode().expect("the image decodes");
    let bytes = match frame.format() {
        PixelFormat::Rgba => 4,
        _ => 3,
    };
    Some((frame.format(), frame.plane(0).unwrap()[..bytes].to_vec()))
}

#[test]
fn the_image_decoder_should_convert_a_16_bit_image_to_rgb() {
    // rgb48be, which no `PixelFormat` names. Mutation: labelling it RGB24 and
    // copying its first bytes reads red's high and low bytes as red and green
    // (#2008).
    let path = test_output_path("unnamed_formats_image_red16.png");
    let _g = FileGuard::new(path.clone());
    image::ImageBuffer::<image::Rgb<u16>, Vec<u16>>::from_pixel(64, 64, image::Rgb([65_535, 0, 0]))
        .save(&path)
        .unwrap();
    let Some((format, pixel)) = image_decoded(&path) else {
        return;
    };
    assert_eq!((format, pixel), (PixelFormat::Rgb24, vec![255, 0, 0]));
}

#[test]
fn the_image_decoder_should_keep_the_alpha_of_a_grey_image() {
    // ya8, one byte of grey and one of alpha a pixel: narrower than the RGB24
    // label, so relabelled its rows were read past the end of the plane (#2008).
    let path = test_output_path("unnamed_formats_image_grey_alpha.png");
    let _g = FileGuard::new(path.clone());
    image::ImageBuffer::<image::LumaA<u8>, Vec<u8>>::from_pixel(64, 64, image::LumaA([200, 128]))
        .save(&path)
        .unwrap();
    let Some((format, pixel)) = image_decoded(&path) else {
        return;
    };
    assert_eq!(format, PixelFormat::Rgba);
    for (got, want) in pixel.iter().zip([200u8, 200, 200, 128]) {
        assert!(got.abs_diff(want) <= 1, "{pixel:?}");
    }
}

#[test]
fn the_image_decoder_should_read_a_full_range_frame_as_full_range() {
    // 10-bit 4:2:0 tagged full range, luma 64 of 1023: grey 16 at full range, but
    // black if the conversion read it as limited. Mutation: leaving the input range
    // at its limited default gives [0, 0, 0].
    let path = test_output_path("unnamed_formats_image_full10.y4m");
    let _g = FileGuard::new(path.clone());
    let mut bytes =
        b"YUV4MPEG2 W64 H64 F1:1 Ip A1:1 C420p10 XYSCSS=420P10 XCOLORRANGE=FULL\nFRAME\n".to_vec();
    bytes.extend(64u16.to_le_bytes().repeat(64 * 64));
    bytes.extend(512u16.to_le_bytes().repeat(2 * 32 * 32));
    std::fs::write(&path, bytes).unwrap();
    let Some((format, pixel)) = image_decoded(&path) else {
        return;
    };
    assert_eq!(format, PixelFormat::Rgb24);
    for got in &pixel {
        assert!(got.abs_diff(16) <= 1, "{pixel:?}");
    }
}

#[test]
fn the_image_decoder_should_convert_a_palette_image_with_its_palette() {
    // A 1x1 palette PNG, colour (200, 40, 10) with tRNS alpha 128. pal8 keeps its
    // palette in a second plane, and FFmpeg flags it as carrying alpha, so it comes
    // out RGBA. Relabelled RGB24, its one index byte was read as a whole pixel.
    const PALETTE_PNG: [u8; 95] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 3,
        0, 0, 0, 40, 203, 52, 187, 0, 0, 0, 3, 80, 76, 84, 69, 200, 40, 10, 133, 78, 189, 150, 0,
        0, 0, 1, 116, 82, 78, 83, 128, 173, 94, 91, 70, 0, 0, 0, 10, 73, 68, 65, 84, 120, 156, 99,
        96, 0, 0, 0, 2, 0, 1, 72, 175, 164, 113, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let path = test_output_path("unnamed_formats_image_palette.png");
    let _g = FileGuard::new(path.clone());
    std::fs::write(&path, PALETTE_PNG).unwrap();
    let Some((format, pixel)) = image_decoded(&path) else {
        return;
    };
    assert_eq!((format, pixel), (PixelFormat::Rgba, vec![200, 40, 10, 128]));
}

/// Encodes a grey JPEG at `level` and returns its path's guard.
fn grey_jpeg(name: &str, level: u8) -> Option<FileGuard> {
    let path = test_output_path(name);
    let guard = FileGuard::new(path.clone());
    let grey: Vec<u8> = (0..64 * 64)
        .flat_map(|_| [level, level, level, 255])
        .collect();
    let frame = ff_format::VideoFrame::from_rgba(64, 64, grey).unwrap();
    if let Err(e) = ff_encode::ImageEncoder::create(&path)
        .build()
        .and_then(|encoder| encoder.encode(&frame))
    {
        println!("Skipping: this build cannot write a JPEG: {e}");
        return None;
    }
    Some(guard)
}

#[test]
fn the_image_decoder_should_report_a_jpeg_as_full_range() {
    // Mutation: leaving the image decoder's frame untagged reports Unknown (#2012).
    let Some(jpeg) = grey_jpeg("unnamed_formats_image_range.jpg", 128) else {
        return;
    };
    let frame = ff_decode::ImageDecoder::open(jpeg.path())
        .build()
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(frame.format(), PixelFormat::Yuv420p);
    assert_eq!(frame.color_range(), ColorRange::Full);
}

#[test]
fn a_resized_jpeg_copy_should_keep_its_levels() {
    // Decoded by the image decoder and written back at half size, a JPEG keeps its
    // levels: read as limited range it was expanded, 224 to about 242 and 16 to 0.
    for level in [16u8, 224] {
        let Some(jpeg) = grey_jpeg(&format!("unnamed_formats_copy_src_{level}.jpg"), level) else {
            return;
        };
        let frame = ff_decode::ImageDecoder::open(jpeg.path())
            .build()
            .unwrap()
            .decode()
            .unwrap();
        let copy = test_output_path(&format!("unnamed_formats_copy_{level}.jpg"));
        let _g = FileGuard::new(copy.clone());
        ff_encode::ImageEncoder::create(&copy)
            .width(32)
            .height(32)
            .build()
            .and_then(|encoder| encoder.encode(&frame))
            .unwrap();
        let rgba = ff_decode::VideoDecoder::open(&copy)
            .output_format(PixelFormat::Rgba)
            .build()
            .unwrap()
            .decode_one()
            .unwrap()
            .unwrap();
        let got = rgba.plane(0).unwrap()[(16 * 32 + 16) * 4];
        assert!(got.abs_diff(level) <= 2, "level {level} copied as {got}");
    }
}
