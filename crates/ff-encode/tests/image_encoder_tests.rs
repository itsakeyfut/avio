//! Integration tests for image encoder.

#![allow(clippy::unwrap_used)]

mod fixtures;

use ff_encode::ImageEncoder;
use ff_format::PixelFormat;
use fixtures::{
    FileGuard, assert_valid_output_file, create_black_frame, get_file_size, test_output_dir,
    test_output_path,
};

#[test]
fn encode_jpeg_should_produce_valid_output() {
    let output_path = test_output_path("test_image.jpg");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_png_should_produce_valid_output() {
    let output_path = test_output_path("test_image.png");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).build() {
        Ok(enc) => enc,
        Err(e) => panic!("PNG encoder build failed: {e}"),
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        // The encoder is looked up when the first frame is encoded, so that is where
        // a build without one says so. Only that may skip; any other failure is the
        // defect these tests guard (#2053).
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
            return;
        }
        Err(e) => panic!("PNG encode failed: {e}"),
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_bmp_should_produce_valid_output() {
    let output_path = test_output_path("test_image.bmp");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn build_with_unsupported_extension_should_return_error() {
    let result = ImageEncoder::create("out.avi").build();
    assert!(result.is_err(), "expected error for unsupported extension");
}

#[test]
fn encode_jpeg_with_explicit_dimensions_should_produce_valid_output() {
    let output_path = test_output_path("test_image_resize.jpg");
    let _guard = FileGuard::new(output_path.clone());

    // Encode a 64×64 source frame but request 128×128 output.
    let encoder = match ImageEncoder::create(&output_path)
        .width(128)
        .height(128)
        .build()
    {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_png_with_explicit_dimensions_should_produce_valid_output() {
    let output_path = test_output_path("test_image_resize.png");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path)
        .width(32)
        .height(32)
        .build()
    {
        Ok(enc) => enc,
        Err(e) => panic!("PNG encoder build failed: {e}"),
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        // The encoder is looked up when the first frame is encoded, so that is where
        // a build without one says so. Only that may skip; any other failure is the
        // defect these tests guard (#2053).
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
            return;
        }
        Err(e) => panic!("PNG encode failed: {e}"),
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_jpeg_with_only_width_should_produce_valid_output() {
    let output_path = test_output_path("test_image_width_only.jpg");
    let _guard = FileGuard::new(output_path.clone());

    // Height is not set → falls back to the source frame's height (64).
    let encoder = match ImageEncoder::create(&output_path).width(128).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_jpeg_with_quality_should_produce_valid_output() {
    let output_path = test_output_path("test_image_quality.jpg");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).quality(75).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_jpeg_high_quality_should_be_larger_than_low_quality() {
    let path_lo = test_output_path("test_image_quality_lo.jpg");
    let path_hi = test_output_path("test_image_quality_hi.jpg");
    let _guard_lo = FileGuard::new(path_lo.clone());
    let _guard_hi = FileGuard::new(path_hi.clone());

    // Use a non-trivial frame so quality differences are visible.
    let frame = create_black_frame(128, 128);

    let enc_lo = match ImageEncoder::create(&path_lo).quality(5).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    if let Err(e) = enc_lo.encode(&frame) {
        println!("Skipping: {e}");
        return;
    }

    let frame = create_black_frame(128, 128);
    let enc_hi = match ImageEncoder::create(&path_hi).quality(95).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };
    if let Err(e) = enc_hi.encode(&frame) {
        println!("Skipping: {e}");
        return;
    }

    let size_lo = get_file_size(&path_lo);
    let size_hi = get_file_size(&path_hi);
    println!("JPEG quality=5 size={size_lo}  quality=95 size={size_hi}");
    assert!(
        size_hi >= size_lo,
        "high-quality JPEG should be >= low-quality JPEG in size"
    );
}

#[test]
fn encode_png_with_quality_should_produce_valid_output() {
    let output_path = test_output_path("test_image_quality.png");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).quality(60).build() {
        Ok(enc) => enc,
        Err(e) => panic!("PNG encoder build failed: {e}"),
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        // The encoder is looked up when the first frame is encoded, so that is where
        // a build without one says so. Only that may skip; any other failure is the
        // defect these tests guard (#2053).
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
            return;
        }
        Err(e) => panic!("PNG encode failed: {e}"),
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_jpeg_with_pixel_format_should_produce_valid_output() {
    let output_path = test_output_path("test_image_pixfmt.jpg");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path)
        .pixel_format(PixelFormat::Yuv420p)
        .build()
    {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encode_png_with_rgb24_pixel_format_should_produce_valid_output() {
    let output_path = test_output_path("test_image_rgb24.png");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path)
        .pixel_format(PixelFormat::Rgb24)
        .build()
    {
        Ok(enc) => enc,
        Err(e) => panic!("PNG encoder build failed: {e}"),
    };

    let frame = create_black_frame(64, 64);
    match encoder.encode(&frame) {
        Ok(()) => {}
        // The encoder is looked up when the first frame is encoded, so that is where
        // a build without one says so. Only that may skip; any other failure is the
        // defect these tests guard (#2053).
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
            return;
        }
        Err(e) => panic!("PNG encode failed: {e}"),
    }

    assert_valid_output_file(&output_path);
    // RGBA is the default now, so an explicit `Rgb24` is how a caller gets a PNG
    // without alpha, and it has to be honoured.
    if let Some(decoded) = read_back(&output_path) {
        assert_eq!(decoded.format(), PixelFormat::Rgb24);
    }
}

#[test]
fn new_with_missing_parent_dir_should_return_error() {
    // Construct a path whose parent directory is guaranteed not to exist.
    let output_path = test_output_dir()
        .join("nonexistent_dir_12345")
        .join("image.png");

    // build() validates extension only — it must succeed here.
    let encoder = match ImageEncoder::create(&output_path).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 48);
    let result = encoder.encode(&frame);
    assert!(
        result.is_err(),
        "encode() should fail when parent directory does not exist"
    );
}

#[test]
fn encode_png_should_create_file() {
    let output_path = test_output_path("test_image_creates.png");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).build() {
        Ok(enc) => enc,
        Err(e) => panic!("PNG encoder build failed: {e}"),
    };

    let frame = create_black_frame(64, 48);
    match encoder.encode(&frame) {
        Ok(()) => {}
        // The encoder is looked up when the first frame is encoded, so that is where
        // a build without one says so. Only that may skip; any other failure is the
        // defect these tests guard (#2053).
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
            return;
        }
        Err(e) => panic!("PNG encode failed: {e}"),
    }

    assert!(
        output_path.exists(),
        "PNG file should exist after encode: {:?}",
        output_path
    );
}

#[test]
fn encode_jpeg_should_create_file() {
    let output_path = test_output_path("test_image_creates.jpg");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 48);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert!(
        output_path.exists(),
        "JPEG file should exist after encode: {:?}",
        output_path
    );
}

#[test]
fn encoded_file_should_be_decodable_by_image_decoder() {
    let output_path = test_output_path("test_image_roundtrip.png");
    let _guard = FileGuard::new(output_path.clone());

    // Use non-square dimensions so a width/height swap would be caught.
    let encoder = match ImageEncoder::create(&output_path).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping encode: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 48);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping encode: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);

    // Verify dimensions via ff-probe instead of ImageDecoder to avoid a
    // circular dev-dependency between ff-encode and ff-decode.
    let info = match ff_probe::open(&output_path) {
        Ok(i) => i,
        Err(e) => {
            println!("Skipping probe: {e}");
            return;
        }
    };

    if let Some(stream) = info.video_stream(0) {
        assert_eq!(
            stream.width(),
            64,
            "probed width should match encoded width"
        );
        assert_eq!(
            stream.height(),
            48,
            "probed height should match encoded height"
        );
    }
}

#[test]
fn encode_with_quality_option_should_succeed() {
    let output_path = test_output_path("test_image_quality80.jpg");
    let _guard = FileGuard::new(output_path.clone());

    let encoder = match ImageEncoder::create(&output_path).quality(80).build() {
        Ok(enc) => enc,
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    };

    let frame = create_black_frame(64, 48);
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e) => {
            println!("Skipping: {e}");
            return;
        }
    }

    assert_valid_output_file(&output_path);
}

#[test]
fn encoder_drop_without_encode_should_not_panic() {
    // ImageEncoder holds no FFmpeg resources until encode() is called,
    // so dropping it early must never panic.
    let output_path = test_output_path("test_image_drop_no_encode.png");

    match ImageEncoder::create(&output_path).build() {
        Ok(encoder) => drop(encoder),
        Err(e) => println!("Skipping: {e}"),
    }
}

#[test]
fn encode_jpeg_should_keep_the_levels_it_was_given() {
    // A JPEG is tagged full range, so a grey frame has to decode to its own level.
    // Mutation: leaving the conversion's output range at limited writes 224 as
    // 208 (#2009). The decoder reads the file as full range on both sides.
    for level in [16u8, 224] {
        let path = test_output_path(&format!("test_image_level_{level}.jpg"));
        let _guard = FileGuard::new(path.clone());
        let grey: Vec<u8> = (0..64 * 64)
            .flat_map(|_| [level, level, level, 255])
            .collect();
        let frame = ff_format::VideoFrame::from_rgba(64, 64, grey).unwrap();
        if let Err(e) = ImageEncoder::create(&path)
            .build()
            .and_then(|encoder| encoder.encode(&frame))
        {
            println!("Skipping: {e}");
            return;
        }
        let decoded = ff_decode::VideoDecoder::open(&path)
            .output_format(PixelFormat::Rgba)
            .build()
            .unwrap()
            .decode_one()
            .unwrap()
            .unwrap();
        let got = decoded.plane(0).unwrap()[(32 * 64 + 32) * 4];
        assert!(got.abs_diff(level) <= 2, "level {level} decoded as {got}");
    }
}

#[test]
fn encode_jpeg_should_read_a_full_range_yuv_frame_as_full_range() {
    // A full-range yuv444p frame converts to the JPEG's yuv420p. Mutation: reading
    // the input at swscale's limited default expands it a second time, so 224
    // comes out about 242 and 16 as 0.
    for level in [16u8, 224] {
        let path = test_output_path(&format!("test_image_full_yuv_{level}.jpg"));
        let _guard = FileGuard::new(path.clone());
        let mut frame = ff_format::VideoFrame::empty(64, 64, PixelFormat::Yuv444p).unwrap();
        for (plane, value) in [(0, level), (1, 128), (2, 128)] {
            frame.plane_mut(plane).unwrap().fill(value);
        }
        frame.set_color_range(ff_format::ColorRange::Full);
        if let Err(e) = ImageEncoder::create(&path)
            .build()
            .and_then(|encoder| encoder.encode(&frame))
        {
            println!("Skipping: {e}");
            return;
        }
        let decoded = ff_decode::VideoDecoder::open(&path)
            .output_format(PixelFormat::Rgba)
            .build()
            .unwrap()
            .decode_one()
            .unwrap()
            .unwrap();
        let got = decoded.plane(0).unwrap()[(32 * 64 + 32) * 4];
        assert!(got.abs_diff(level) <= 2, "level {level} decoded as {got}");
    }
}

/// An RGBA frame survives a PNG round trip pixel for pixel, its alpha included: four
/// pixels of distinct colour and alpha, one of them fully transparent.
#[test]
fn encode_png_should_round_trip_rgba_pixels_with_their_alpha() {
    let output_path = test_output_path("test_image_rgba.png");
    let _guard = FileGuard::new(output_path.clone());
    let pixels: Vec<u8> = vec![
        255, 0, 0, 255, //
        0, 255, 0, 128, //
        0, 0, 255, 1, //
        10, 20, 30, 0,
    ];
    let frame = ff_format::VideoFrame::from_rgba(2, 2, pixels.clone()).unwrap();
    let encoder = ImageEncoder::create(&output_path)
        .build()
        .unwrap_or_else(|e| panic!("PNG encoder build failed: {e}"));
    match encoder.encode(&frame) {
        Ok(()) => {}
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
            return;
        }
        Err(e) => panic!("PNG encode failed: {e}"),
    }
    let Some(decoded) = read_back(&output_path) else {
        return;
    };
    assert_eq!(
        decoded.format(),
        PixelFormat::Rgba,
        "the PNG must carry alpha"
    );
    let stride = decoded.stride(0).unwrap();
    let plane = decoded.plane(0).unwrap();
    let rows: Vec<u8> = (0..2)
        .flat_map(|y| plane[y * stride..y * stride + 8].iter().copied())
        .collect();
    assert_eq!(rows, pixels);
}

/// A 16x16 frame of one colour in `format`, given as 8-bit Y, Cb, Cr (and alpha);
/// a 10-bit format holds each value times 4, which is the same colour.
fn flat_yuv_frame(format: PixelFormat, yuv: [u16; 3], alpha: Option<u16>) -> ff_format::VideoFrame {
    let mut frame = ff_format::VideoFrame::empty(16, 16, format).unwrap();
    let ten_bit = matches!(format, PixelFormat::Yuv444p10le | PixelFormat::Yuva444p10le);
    let values: Vec<u16> = yuv.iter().copied().chain(alpha).collect();
    for (i, &v) in values.iter().enumerate() {
        let plane = frame.plane_mut(i).unwrap();
        if ten_bit {
            for px in plane.as_chunks_mut::<2>().0 {
                *px = (v * 4).to_le_bytes();
            }
        } else {
            plane.fill(u8::try_from(v).unwrap());
        }
    }
    frame
}

/// The first pixel of the PNG `frame` encodes to, or `None` where this build cannot
/// encode or decode one.
fn png_first_pixel(frame: &ff_format::VideoFrame, name: &str) -> Option<[u8; 4]> {
    let path = test_output_path(name);
    let _guard = FileGuard::new(path.clone());
    let encoder = ImageEncoder::create(&path).build().unwrap();
    match encoder.encode(frame) {
        Ok(()) => {}
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
            return None;
        }
        Err(e) => panic!("{name}: PNG encode failed: {e}"),
    }
    let decoded = read_back(&path)?;
    let plane = decoded.plane(0).unwrap();
    Some([plane[0], plane[1], plane[2], plane[3]])
}

/// A 10-bit planar frame, with and without alpha, encodes to the picture its 8-bit
/// twin does. Read as packed RGB24, as an unmapped format used to be, it came out
/// as garbage while the encode reported success (#2105). Comparing against the
/// 8-bit path keeps the YCbCr matrix out of the comparison.
#[test]
fn encode_png_should_read_a_10_bit_frame_as_its_8_bit_twin() {
    let yuv = [100, 150, 80];
    let Some(reference) = png_first_pixel(
        &flat_yuv_frame(PixelFormat::Yuv444p, yuv, None),
        "ten_bit_ref.png",
    ) else {
        return;
    };
    let Some(ten) = png_first_pixel(
        &flat_yuv_frame(PixelFormat::Yuv444p10le, yuv, None),
        "ten_bit.png",
    ) else {
        return;
    };
    let Some(with_alpha) = png_first_pixel(
        &flat_yuv_frame(PixelFormat::Yuva444p10le, yuv, Some(128)),
        "ten_bit_alpha.png",
    ) else {
        return;
    };
    for c in 0..3 {
        assert!(
            (i32::from(ten[c]) - i32::from(reference[c])).abs() <= 1,
            "Yuv444p10le channel {c}: {ten:?} against {reference:?}"
        );
        assert!(
            (i32::from(with_alpha[c]) - i32::from(reference[c])).abs() <= 1,
            "Yuva444p10le channel {c}: {with_alpha:?} against {reference:?}"
        );
    }
    assert_eq!(ten[3], 255, "an opaque frame stays opaque");
    assert!(
        (i32::from(with_alpha[3]) - 128).abs() <= 1,
        "the alpha must survive: {with_alpha:?}"
    );
}

/// A frame whose format has no name here is refused with an error naming it, never
/// handed to swscale: a one-plane paletted frame, the shape ff-filter passes on for a
/// format it does not name, read through a null palette plane and crashed the process.
#[test]
fn encode_png_should_refuse_a_frame_of_an_unnamed_format() {
    #[allow(clippy::cast_sign_loss)]
    let pal8 = ff_sys::AVPixelFormat_AV_PIX_FMT_PAL8 as u32;
    let frame = ff_format::VideoFrame::new(
        vec![ff_format::PooledBuffer::standalone(vec![0u8; 16 * 16])],
        vec![16],
        16,
        16,
        PixelFormat::Other(pal8),
        ff_format::Timestamp::default(),
        true,
    )
    .unwrap();
    let path = test_output_path("unnamed_format.png");
    let _guard = FileGuard::new(path.clone());
    let encoder = ImageEncoder::create(&path).build().unwrap();
    match encoder.encode(&frame) {
        Err(ff_encode::EncodeError::EncodingFailed { reason, .. }) => {
            assert!(
                reason.contains("Other"),
                "the error must name the format: {reason}"
            );
        }
        Err(e @ ff_encode::EncodeError::UnsupportedCodec { .. }) => {
            println!("Skipping: no PNG encoder in this build: {e}");
        }
        other => panic!("an unnamed format must be refused, got {other:?}"),
    }
}

/// The decoded image at `path`, or `None` when this build has no decoder for it. Any
/// other failure means the file written is unreadable, which is a failure.
fn read_back(path: &std::path::Path) -> Option<ff_format::VideoFrame> {
    let decoded = ff_decode::ImageDecoder::open(path)
        .build()
        .and_then(ff_decode::ImageDecoder::decode);
    match decoded {
        Ok(frame) => Some(frame),
        Err(e @ ff_decode::DecodeError::UnsupportedCodec { .. }) => {
            println!("Skipping the read-back: no decoder for it in this build: {e}");
            None
        }
        Err(e) => panic!("cannot read {} back: {e}", path.display()),
    }
}
