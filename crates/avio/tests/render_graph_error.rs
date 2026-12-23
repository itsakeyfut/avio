//! A filter-graph error on the CPU route fails the render (#2014).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod fixtures;

use avio::{Clip, ClipEffect, EffectKind, EncoderConfig, FilterStep, Timeline};
use fixtures::{FileGuard, make_source_file, test_output_path};

#[test]
fn a_graph_that_fails_part_way_should_fail_the_render() {
    // The clip's effect makes the scale's width impossible a few frames in.
    // Mutation: reading the sink's error as the end of the stream renders a few frames
    // and returns Ok.
    let src = test_output_path("render_graph_error_src.mp4");
    let _src = FileGuard::new(src.clone());
    if make_source_file(&src, 64, 64, 25.0, 25, 128, 128, 128).is_none() {
        return;
    }
    let mut clip = Clip::new(&src);
    clip.effects.push(ClipEffect::new(EffectKind::Raw {
        step: FilterStep::Raw {
            filter: "scale".to_string(),
            args: "w='if(gte(n,2),1e9,64)':h=64:eval=frame".to_string(),
        },
    }));
    let timeline = Timeline::builder().video_track(vec![clip]).build().unwrap();
    let out = test_output_path("render_graph_error_out.mp4");
    let _out = FileGuard::new(out.clone());
    match timeline.render_forcing_cpu(&out, EncoderConfig::builder().build()) {
        Err(avio::TimelineError::Filter(avio::FilterError::Ffmpeg { .. })) => {}
        Err(e) if e.to_string().contains("filter graph") => {
            println!("Skipping: this build cannot build the composition graph: {e}");
        }
        other => panic!("expected the graph's error, got {other:?}"),
    }
}
