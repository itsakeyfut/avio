//! A clip can read its source differently from what the file records (#1978).
//!
//! The pixel aspect ratio is checked off the rendered frames, as the #1976 tests do: a
//! 720x576 raster displayed at 64:45 is 1024 wide. The field order is checked through a
//! `yadif` effect on a source whose two fields hold opposite values and swap every
//! frame, so keeping the top field and keeping the bottom one give frames far apart in
//! brightness, and not deinterlacing at all leaves the stripes.
//!
//! The renders need the composition graph, which CI's minimal Linux FFmpeg cannot
//! build; they skip on that reason alone.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avio::{
    Clip, Command, EncoderConfig, FieldOrder, FitMode, Interpretation, Timeline, TimelineError,
};
use ff_common::PooledBuffer;
use ff_encode::{VideoCodec, VideoEncoder};
use ff_filter::{FilterError, FilterStep, RealtimeComposer, YadifMode};
use ff_format::{PixelFormat, Rational, Timestamp, VideoFrame};
use fixtures::{FileGuard, test_output_path, yuv420p_frame};

const WIDE: Rational = Rational::new(64, 45);

/// A 720x576 bright MPEG-4 source tagged `sar`. `None` where this build cannot write it
/// or read it back.
fn sd_source(tag: &str, sar: Rational) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("interp_{tag}.mp4"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(720, 576, 30.0)
        .video_codec(VideoCodec::Mpeg4)
        .sample_aspect_ratio(sar)
        .build()
        .ok()?;
    for _ in 0..30 {
        encoder
            .push_video(&yuv420p_frame(720, 576, 200, 128, 128))
            .ok()?;
    }
    encoder.finish().ok()?;
    ff_decode::VideoDecoder::open(&path).build().ok()?;
    Some((path, guard))
}

/// A lossless 64x64 source whose even rows are `a` and odd rows `b`, swapped on every
/// other frame. Lossless, so each field keeps its own value line by line.
fn striped_source(tag: &str) -> Option<(PathBuf, FileGuard)> {
    let path = test_output_path(&format!("interp_{tag}.mkv"));
    let guard = FileGuard::new(path.clone());
    let mut encoder = VideoEncoder::create(&path)
        .video(64, 64, 30.0)
        .video_codec(VideoCodec::Ffv1)
        .build()
        .ok()?;
    for n in 0..30u32 {
        let (a, b) = if n % 2 == 0 { (50, 200) } else { (200, 50) };
        let luma: Vec<u8> = (0..64 * 64)
            .map(|i| if (i / 64) % 2 == 0 { a } else { b })
            .collect();
        let frame = VideoFrame::new(
            vec![
                PooledBuffer::standalone(luma),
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

fn render_or_skip(result: Result<(), TimelineError>) -> Option<()> {
    match result {
        Ok(()) => Some(()),
        Err(TimelineError::Filter(FilterError::CompositionFailed { ref reason }))
            if reason.contains("filter not found") =>
        {
            println!("Skipping: this build lacks a filter the chain needs: {reason}");
            None
        }
        Err(TimelineError::Filter(FilterError::BuildFailed)) => {
            println!("Skipping: the graph could not be built here");
            None
        }
        Err(ref e @ (TimelineError::Encode(_) | TimelineError::Decode(_))) => {
            println!("Skipping: this build cannot run the pipeline: {e}");
            None
        }
        Err(e) => panic!("render failed: {e}"),
    }
}

fn first_frame(path: &Path) -> VideoFrame {
    ff_decode::VideoDecoder::open(path)
        .output_format(PixelFormat::Yuv420p)
        .build()
        .expect("the render decodes")
        .decode_one()
        .expect("decode")
        .expect("a frame")
}

/// The first and last column of the middle row whose luma reads as the bright source.
fn bright_columns(path: &Path) -> (usize, usize) {
    let frame = first_frame(path);
    let stride = frame.stride(0).unwrap_or(frame.width() as usize);
    let row = frame.height() as usize / 2;
    let plane = frame.plane(0).expect("a luma plane");
    let line = &plane[row * stride..row * stride + frame.width() as usize];
    let lit: Vec<usize> = line
        .iter()
        .enumerate()
        .filter(|(_, v)| **v > 128)
        .map(|(i, _)| i)
        .collect();
    (*lit.first().expect("some picture"), *lit.last().unwrap())
}

/// Mean luma of the first frame's central 32x32, away from any edge handling.
fn centre_mean(path: &Path) -> f64 {
    let frame = first_frame(path);
    let stride = frame.stride(0).unwrap_or(frame.width() as usize);
    let plane = frame.plane(0).expect("a luma plane");
    let sum: u64 = (16..48)
        .flat_map(|y| (16..48).map(move |x| u64::from(plane[y * stride + x])))
        .sum();
    sum as f64 / (32.0 * 32.0)
}

fn native(clip: Clip, canvas: (u32, u32)) -> Timeline {
    Timeline::builder()
        .canvas(canvas.0, canvas.1)
        .frame_rate(30.into())
        .video_track(vec![
            clip.trim(Duration::ZERO, Duration::from_millis(500))
                .with_fit(FitMode::None),
        ])
        .build()
        .expect("the timeline builds")
}

fn with_ratio(path: &Path, ratio: Rational) -> Clip {
    let mut clip = Clip::new(path);
    clip.interpretation.pixel_aspect_ratio = Some(ratio);
    clip
}

fn render_cpu(timeline: Timeline, tag: &str) -> Option<(PathBuf, FileGuard)> {
    let out = test_output_path(&format!("interp_{tag}_out.mp4"));
    let guard = FileGuard::new(out.clone());
    render_or_skip(timeline.render_forcing_cpu(&out, EncoderConfig::builder().build()))?;
    Some((out, guard))
}

#[test]
fn an_override_should_stretch_a_square_tagged_source_to_its_display_width() {
    let Some((src, _g)) = sd_source("square", Rational::new(1, 1)) else {
        return;
    };
    let Some((out, _go)) = render_cpu(native(with_ratio(&src, WIDE), (1280, 720)), "wide") else {
        return;
    };
    let (l, r) = bright_columns(&out);
    assert!(
        l <= 2 && r.abs_diff(1023) <= 2,
        "overridden: {l}..={r}, want 0..=1023"
    );

    let Some((out, _go)) = render_cpu(native(Clip::new(&src), (1280, 720)), "plain") else {
        return;
    };
    let (l, r) = bright_columns(&out);
    assert!(
        l <= 2 && r.abs_diff(719) <= 2,
        "no override: {l}..={r}, want 0..=719"
    );

    // The preview, measured off a composited frame rather than its step list.
    let layer = with_ratio(&src, WIDE).realtime_layer(720, 576, PixelFormat::Yuv420p);
    let Ok(mut composer) = RealtimeComposer::with_canvas(&[layer], Some((1280, 720))) else {
        println!("Skipping: the preview graph could not be built here");
        return;
    };
    composer
        .push_layer(0, &yuv420p_frame(720, 576, 200, 128, 128))
        .unwrap();
    let rgba = composer.pull().unwrap().unwrap().to_rgba().unwrap();
    let row = &rgba[360 * 1280 * 4..361 * 1280 * 4];
    let lit: Vec<usize> = (0..1280).filter(|x| row[x * 4] > 128).collect();
    let (l, r) = (lit[0], *lit.last().unwrap());
    assert!(
        l <= 2 && r.abs_diff(1023) <= 2,
        "preview: {l}..={r}, want 0..=1023"
    );
}

#[test]
fn a_square_override_should_undo_a_wide_tag() {
    let Some((src, _g)) = sd_source("wide_tagged", WIDE) else {
        return;
    };
    let clip = with_ratio(&src, Rational::new(1, 1));
    let Some((out, _go)) = render_cpu(native(clip.clone(), (1280, 720)), "square_override") else {
        return;
    };
    let (l, r) = bright_columns(&out);
    assert!(
        l <= 2 && r.abs_diff(719) <= 2,
        "square override: {l}..={r}, want 0..=719"
    );

    let report = clip.source_interpretation().expect("the source probes");
    assert_eq!(report.pixel_aspect_ratio.file, Some(WIDE));
    assert_eq!(report.pixel_aspect_ratio.used, Some(Rational::new(1, 1)));
    // The MPEG-4 encoder writes no field order, so the file says nothing; an override
    // is what the clip uses.
    let mut clip = clip;
    clip.interpretation.field_order = Some(FieldOrder::BottomFieldFirst);
    let report = clip.source_interpretation().expect("the source probes");
    assert_ne!(report.field_order.file, Some(FieldOrder::BottomFieldFirst));
    assert_eq!(report.field_order.used, Some(FieldOrder::BottomFieldFirst));
}

#[test]
fn source_interpretation_should_name_a_source_it_cannot_read() {
    let missing = Clip::new(test_output_path("interp_missing.mp4"));
    assert!(matches!(
        missing.source_interpretation(),
        Err(TimelineError::SourceUnusable { .. })
    ));
}

/// The GPU route takes a single unity-speed clip at native size, and maps the squaring
/// `Scale` to its own scale node.
#[cfg(feature = "gpu")]
#[test]
fn the_gpu_route_should_stretch_an_overridden_clip_too() {
    if avio::GpuCompositor::new().is_none() {
        return;
    }
    let Some((src, _g)) = sd_source("square_gpu", Rational::new(1, 1)) else {
        return;
    };
    let out = test_output_path("interp_gpu_out.mp4");
    let _go = FileGuard::new(out.clone());
    if render_or_skip(
        native(with_ratio(&src, WIDE), (1280, 720)).render(&out, EncoderConfig::builder().build()),
    )
    .is_none()
    {
        return;
    }
    let (l, r) = bright_columns(&out);
    assert!(
        l <= 2 && r.abs_diff(1023) <= 2,
        "GPU: {l}..={r}, want 0..=1023"
    );
}

#[test]
fn the_field_order_should_decide_what_yadif_keeps_and_progressive_should_skip_it() {
    let Some((src, _g)) = striped_source("striped") else {
        return;
    };
    let mean = |order: FieldOrder, tag: &str| -> Option<f64> {
        let mut clip = Clip::new(&src).with_video_effect(FilterStep::Yadif {
            mode: YadifMode::Frame,
        });
        clip.interpretation.field_order = Some(order);
        let (out, _go) = render_cpu(native(clip, (64, 64)), tag)?;
        Some(centre_mean(&out))
    };
    let Some(top) = mean(FieldOrder::TopFieldFirst, "tff") else {
        return;
    };
    let Some(bottom) = mean(FieldOrder::BottomFieldFirst, "bff") else {
        return;
    };
    let Some(progressive) = mean(FieldOrder::Progressive, "prog") else {
        return;
    };
    assert!(
        (top - bottom).abs() > 60.0,
        "top first {top:.1} and bottom first {bottom:.1} keep different fields"
    );
    assert!(
        (progressive - 125.0).abs() < 25.0,
        "progressive leaves the stripes, whose mean is 125: {progressive:.1}"
    );
}

#[test]
fn interpret_source_should_set_every_clip_of_the_file_and_undo_as_one() {
    let a = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1));
    let b = Clip::new("b.mp4")
        .trim(Duration::ZERO, Duration::from_secs(1))
        .offset(Duration::from_secs(1));
    let a2 = Clip::new("a.mp4")
        .trim(Duration::ZERO, Duration::from_secs(1))
        .offset(Duration::from_secs(2));
    let timeline = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![a, b, a2])
        .build()
        .unwrap();
    let interpretation = Interpretation {
        pixel_aspect_ratio: Some(WIDE),
        field_order: None,
        color_range: None,
        frame_rate: None,
        alpha_mode: None,
        channels: None,
        color_space: None,
        color_primaries: None,
        color_transfer: None,
    };
    let mut editor = avio::Editor::new(timeline.clone());
    editor
        .apply(&timeline.interpret_source(Path::new("a.mp4"), interpretation))
        .unwrap();
    let clips = &editor.current().video_tracks()[0].clips;
    let set: Vec<bool> = clips
        .iter()
        .map(|c| c.interpretation == interpretation)
        .collect();
    assert_eq!(set, [true, false, true], "only the clips of a.mp4 change");

    editor.undo().unwrap();
    assert!(
        editor.current().video_tracks()[0]
            .clips
            .iter()
            .all(|c| c.interpretation == Interpretation::default()),
        "one undo reverts every clip"
    );
}

fn one_track(clips: Vec<Clip>) -> Timeline {
    Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(clips)
        .build()
        .unwrap()
}

fn second(offset: u64, clip: Clip) -> Clip {
    clip.trim(Duration::ZERO, Duration::from_secs(1))
        .offset(Duration::from_secs(offset))
}

#[test]
fn set_interpretation_should_refuse_a_ratio_that_is_not_positive() {
    let timeline = one_track(vec![second(0, Clip::new("a.mp4"))]);
    let clip = timeline.video_tracks()[0].clips[0].id;
    for ratio in [
        Rational::new(0, 1),
        Rational::new(-1, 1),
        Rational::new(1, 0),
    ] {
        let bad = Command::SetInterpretation {
            clip,
            interpretation: Interpretation {
                pixel_aspect_ratio: Some(ratio),
                field_order: None,
                color_range: None,
                frame_rate: None,
                alpha_mode: None,
                channels: None,
                color_space: None,
                color_primaries: None,
                color_transfer: None,
            },
        };
        assert!(
            matches!(
                avio::apply(&timeline, &bad),
                Err(avio::EditError::InvalidPixelAspectRatio(_))
            ),
            "{ratio} is refused"
        );
    }
}

#[test]
fn interpret_source_should_leave_a_proxy_use_alone_and_accept_an_unused_path() {
    let mut proxied = Clip::new("b.mp4");
    proxied.proxy = Some("a.mp4".into());
    let timeline = one_track(vec![second(0, Clip::new("a.mp4")), second(1, proxied)]);
    let interpretation = Interpretation {
        pixel_aspect_ratio: Some(WIDE),
        field_order: None,
        color_range: None,
        frame_rate: None,
        alpha_mode: None,
        channels: None,
        color_space: None,
        color_primaries: None,
        color_transfer: None,
    };
    let next = avio::apply(
        &timeline,
        &timeline.interpret_source(Path::new("a.mp4"), interpretation),
    )
    .unwrap();
    let clips = &next.video_tracks()[0].clips;
    assert_eq!(clips[0].interpretation, interpretation);
    assert_eq!(
        clips[1].interpretation,
        Interpretation::default(),
        "a proxy of a.mp4 reads its own source"
    );

    let unused = timeline.interpret_source(Path::new("nowhere.mp4"), interpretation);
    assert!(matches!(&unused, Command::Batch(cmds) if cmds.is_empty()));
    avio::apply(&timeline, &unused).expect("an empty batch changes nothing and succeeds");
}

#[test]
fn interpret_source_should_be_refused_whole_when_a_clip_is_on_a_locked_track() {
    let timeline = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![second(0, Clip::new("a.mp4"))])
        .video_track(vec![second(0, Clip::new("a.mp4"))])
        .build()
        .unwrap();
    let locked = avio::apply(
        &timeline,
        &Command::SetTrackLock {
            track: timeline.video_tracks()[1].id,
            lock: true,
        },
    )
    .unwrap();
    let interpretation = Interpretation {
        pixel_aspect_ratio: Some(WIDE),
        field_order: None,
        color_range: None,
        frame_rate: None,
        alpha_mode: None,
        channels: None,
        color_space: None,
        color_primaries: None,
        color_transfer: None,
    };
    let result = avio::apply(
        &locked,
        &locked.interpret_source(Path::new("a.mp4"), interpretation),
    );
    assert!(
        matches!(&result, Err(e) if matches!(e.root(), avio::EditError::TrackLocked { .. })),
        "{result:?}"
    );
}

#[cfg(feature = "serde")]
#[test]
fn the_interpretation_should_survive_a_save_and_an_older_project_should_load_without_one() {
    let mut clip = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1));
    clip.interpretation = Interpretation {
        pixel_aspect_ratio: Some(WIDE),
        field_order: Some(FieldOrder::BottomFieldFirst),
        color_range: Some(avio::ColorRange::Full),
        frame_rate: None,
        alpha_mode: None,
        channels: None,
        color_space: None,
        color_primaries: None,
        color_transfer: None,
    };
    let timeline = Timeline::builder()
        .canvas(64, 64)
        .frame_rate(30.into())
        .video_track(vec![clip.clone()])
        .build()
        .unwrap();
    let text = avio::Project::new(timeline).to_json_string().unwrap();
    let back = avio::Project::from_json_str(&text).unwrap().into_timeline();
    assert_eq!(
        back.video_tracks()[0].clips[0].interpretation,
        clip.interpretation
    );

    // A document written before the field existed has no `interpretation` key.
    let mut document: serde_json::Value = serde_json::from_str(&text).unwrap();
    let clip_json = &mut document["timeline"]["video_tracks"][0]["clips"][0];
    clip_json.as_object_mut().unwrap().remove("interpretation");
    let older = avio::Project::from_json_str(&document.to_string())
        .unwrap()
        .into_timeline();
    assert_eq!(
        older.video_tracks()[0].clips[0].interpretation,
        Interpretation::default()
    );
}
