//! Unsafe `FFmpeg` filter-graph builders for multi-track composition.

#![allow(unsafe_code)]
#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::cast_sign_loss)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_precision_loss)]

use std::fmt::Write as _;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::time::Duration;

use ff_format::ChannelLayout;

use crate::animation::{AnimatedValue, AnimationEntry};
use crate::blend::BlendMode;
use crate::composite::CompositeOp;
use crate::error::FilterError;
use crate::filter_inner::FilterGraphInner;
use crate::graph::FfmpegToken;
use crate::graph::filter_step::FilterStep;
use crate::graph::graph::FilterGraph;
use crate::graph::types::{DrawTextOptions, Rgb, ScaleAlgorithm};

use super::multi_track_composer::{LayerSource, VideoLayer};
use super::multi_track_mixer::AudioTrack;

/// Makes every converter the graph inserts on its own read and write YUV as BT.709,
/// the matrix each layer is converted to, with exact rounding (#1986). Without it
/// libavfilter's converters use BT.601, so a blend or an effect that needs RGB or
/// another format sees a BT.709 layer's colours shifted.
///
/// # Safety
///
/// `graph` is a live graph from `avfilter_graph_alloc` that has not been configured.
unsafe fn use_bt709_converters(graph: *mut ff_sys::AVFilterGraph) {
    // SAFETY: `graph` is live (the caller's contract) and begins with its AVClass, so
    // it is an AVOptions object. `av_opt_set` copies the value into the graph's
    // `scale_sws_opts` string option, which `avfilter_graph_free` releases; both
    // strings are static and NUL-terminated.
    let ret = unsafe {
        ff_sys::av_opt_set(
            graph.cast(),
            c"scale_sws_opts".as_ptr(),
            c"in_color_matrix=bt709:out_color_matrix=bt709:flags=accurate_rnd+full_chroma_int"
                .as_ptr(),
            0,
        )
    };
    if ret < 0 {
        log::warn!("graph converters left at BT.601 code={ret}");
    }
}

/// `scale`'s name for a YCbCr matrix it converts from, or `None` for one it cannot.
fn matrix_token(space: ff_format::ColorSpace) -> Option<&'static str> {
    match space {
        ff_format::ColorSpace::Bt709 => Some("bt709"),
        ff_format::ColorSpace::Bt470bg | ff_format::ColorSpace::Smpte170m => Some("bt601"),
        _ => None,
    }
}

/// The `setparams` name for a range, or `None` for one that names nothing.
fn range_token(range: ff_format::ColorRange) -> Option<&'static str> {
    match range {
        ff_format::ColorRange::Limited => Some("tv"),
        ff_format::ColorRange::Full => Some("pc"),
        _ => None,
    }
}

/// Maps a `BlendMode` to the `FFmpeg` `blend` filter `all_mode` name.
///
/// Delegates to [`FfmpegToken`] (the single source of the 40-mode mapping).
/// `BlendMode::Normal` is not normally routed here (it uses the `overlay` filter);
/// the `"normal"` fallback is a defensive default.
fn blend_mode_to_ffmpeg(mode: BlendMode) -> &'static str {
    mode.ffmpeg_token().unwrap_or("normal")
}

/// Whether the linked `FFmpeg` provides the `subtitles` filter (needs libass).
///
/// Test-only: the sole caller is `realtime_composer`'s subtitle regression test,
/// which skips when libass is absent. It lives here rather than in the test so
/// the FFI stays inside this module and the test file needs no `unsafe`.
///
/// # Safety argument
///
/// `avfilter_get_by_name` takes a `&CStr`-derived pointer and only looks the name
/// up in a static registry; it imposes nothing on the caller and cannot be made
/// to misbehave by any argument value, so the lookup is wrapped here rather than
/// exposing it as `unsafe` to every caller that wants to gate on availability.
#[cfg(test)]
pub(super) fn subtitles_filter_available() -> bool {
    // SAFETY: see above; the pointer comes from a `'static` C string literal.
    !unsafe { ff_sys::avfilter_get_by_name(c"subtitles".as_ptr()) }.is_null()
}

/// The `color` source arguments for the base canvas.
///
/// Split out so the one part of the graph that is a plain string can be asserted
/// without an `FFmpeg` able to build filters, which CI's Linux build is not.
///
/// `composition_duration` is what gives the canvas, and therefore the whole
/// composition, an end. Without it the `color` source runs forever and the graph
/// has to borrow its end from a layer instead.
pub(super) fn canvas_args(
    background: Rgb,
    canvas_width: u32,
    canvas_height: u32,
    fps_str: &str,
    composition_duration: Option<Duration>,
) -> String {
    // Rounded, not truncated: a channel given as `n / 255` can land a hair under
    // `n` in `f32`, and truncating it would hand `color` the level below.
    let r = (background.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g_ch = (background.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (background.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut args =
        format!("c=#{r:02x}{g_ch:02x}{b:02x}:s={canvas_width}x{canvas_height}:r={fps_str}");
    if let Some(d) = composition_duration {
        // Fixed precision rather than `{}`: a plain f64 Display can reach for
        // exponent notation, which `color` does not parse.
        let _ = write!(args, ":d={:.6}", d.as_secs_f64());
    }
    args
}

/// Safe entry point for [`build_video_composition_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_video_composition(
    canvas_width: u32,
    canvas_height: u32,
    background: Rgb,
    frame_rate: f64,
    layers: &[VideoLayer],
    composition_duration: Option<Duration>,
) -> Result<FilterGraph, FilterError> {
    // Refused before any FFmpeg allocation: the filter path cannot build these
    // operators correctly (#1753; the implementation is #1784).
    if let Some(layer) = layers
        .iter()
        .find(|l| !l.composite_op.is_filter_path_supported())
    {
        return Err(FilterError::UnsupportedCompositeOp {
            op: layer.composite_op,
        });
    }
    // SAFETY: see the safety argument above.
    unsafe {
        build_video_composition_unsafe(
            canvas_width,
            canvas_height,
            background,
            frame_rate,
            layers,
            composition_duration,
        )
    }
}

/// Builds the multi-track video composition graph.
///
/// # Safety
///
/// The graph from `avfilter_graph_alloc` is owned here until it is either freed
/// by the local `bail!` macro on an early return, or handed to
/// [`FilterGraphInner`], which frees it on drop. Every `AVFilterContext` is
/// created through `avfilter_graph_create_filter` and so is owned by the graph,
/// never freed separately. No raw pointer crosses the function boundary in
/// either direction, so these rules constrain this body alone and impose
/// nothing on a caller.
unsafe fn build_video_composition_unsafe(
    canvas_width: u32,
    canvas_height: u32,
    background: Rgb,
    frame_rate: f64,
    layers: &[VideoLayer],
    composition_duration: Option<Duration>,
) -> Result<FilterGraph, FilterError> {
    use std::ffi::CString;

    // The canvas and every per-layer `fps` conform are generated at this rate.
    // It must equal the rate the caller encodes at, or the composited video is
    // stretched/compressed relative to the audio. `{}` keeps full f64 precision
    // (FFmpeg parses it via av_d2q, matching the encoder's rational).
    let fps_str = format!("{frame_rate}");

    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }
    // SAFETY: `graph` was just allocated and is not configured yet.
    unsafe { use_bt709_converters(graph) };

    let color_args_str = canvas_args(
        background,
        canvas_width,
        canvas_height,
        &fps_str,
        composition_duration,
    );
    let Ok(color_args) = CString::new(color_args_str.as_str()) else {
        bail!(graph, "CString::new failed for color filter args");
    };
    let color_filter = ff_sys::avfilter_get_by_name(c"color".as_ptr());
    if color_filter.is_null() {
        bail!(graph, "filter not found: color");
    }
    let mut base_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut base_ctx,
        color_filter,
        c"base".as_ptr(),
        color_args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create color filter code={ret}"));
    }
    log::debug!("video composition color source args={color_args_str}");

    // `color` converts its colour to YUV with the matrix negotiated on its output
    // link, which is BT.601 unless something downstream asks otherwise. Black and grey
    // come out the same under either matrix, which is why the tag below was once
    // enough; a chromatic background did not (rgb(40, 120, 200) read back as
    // rgb(31, 117, 204), #1783). Asking for BT.709 here makes it draw in the matrix
    // the tag then states.
    let base_ctx = match crate::filter_inner::add_raw_filter_step(
        graph,
        base_ctx,
        "format",
        "color_spaces=bt709",
        0,
        "canvas_csp",
    ) {
        Ok(ctx) => ctx,
        Err(e) => bail!(graph, format!("canvas colour space: {e}")),
    };

    // Every layer meets the canvas in BT.709 (#1986), and a layer drawn onto it keeps
    // the canvas frame's properties, so an untagged canvas would have the result read
    // as BT.601 by every converter after it.
    let base_ctx = match crate::filter_inner::add_raw_filter_step(
        graph,
        base_ctx,
        "setparams",
        "colorspace=bt709",
        0,
        "canvas_matrix",
    ) {
        Ok(ctx) => ctx,
        Err(e) => bail!(graph, format!("canvas matrix: {e}")),
    };

    let mut prev_ctx = base_ctx;
    let layer_count = layers.len();
    let mut animations: Vec<AnimationEntry> = Vec::new();

    // Pre-compute which layers should skip their overlay because the next
    // layer will cross-fade from them.  skip_overlay[i] is true when
    // layers[i+1] carries a `FilterStep::XFade`. This relies on the caller placing a
    // layer that carries an XFade directly after the layer it fades from, so the
    // transition partner is always layers[i].
    let skip_overlay: Vec<bool> = (0..layer_count)
        .map(|i| {
            layers.get(i + 1).is_some_and(|next| {
                next.effects
                    .iter()
                    .any(|s| matches!(s, crate::FilterStep::XFade { .. }))
            })
        })
        .collect();
    // Saved chain_end from the preceding layer when skip_overlay was true.
    let mut saved_chain: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    // Where the saved chain starts and where its layer sits, for its placement
    // ahead of a cross-fade (#1790). A chain that came out of a cross-fade is
    // already placed, at (0, 0).
    let mut saved_start = 0.0_f64;
    let mut saved_xy = (AnimatedValue::Static(0.0), AnimatedValue::Static(0.0));

    for (idx, layer) in layers.iter().enumerate() {
        let is_last = idx == layer_count - 1;
        // The layer's start in the output and its position, for a placement.
        let layer_start = layer
            .effects
            .iter()
            .find_map(|s| match s {
                crate::FilterStep::OffsetPts { seconds } => Some(*seconds),
                _ => None,
            })
            .unwrap_or(0.0);
        let layer_xy = (layer.x.clone(), layer.y.clone());
        // Set once the layer has been laid onto a canvas-sized frame, so a later
        // stage neither places it again nor offsets it a second time.
        let mut placed = false;

        // Layer source node
        // File/Lavfi decode through a `movie` source; Text/Solid synthesize their
        // frames from `color`(+`drawtext`) nodes (the lavfi *demuxer* is
        // absent on dev/CI, so generated layers must not route through it).
        let mut chain_end = match &layer.source {
            LayerSource::File(path) => {
                let decode_path = match &layer.proxy {
                    Some(p) => p.path.as_path(),
                    None => path.as_path(),
                };
                let arg = movie_filename_arg(decode_path);
                let Some(ctx) = add_movie(graph, idx, &format!("filename={arg}")) else {
                    bail!(graph, format!("failed to build movie source layer={idx}"));
                };
                log::debug!("video composition layer={idx} movie source");
                ctx
            }
            LayerSource::Still(path) => {
                // One image, held for the whole composition. The frame is **cloned** after
                // the source ends rather than the source being looped: `movie:loop=0` was
                // measured to hang the export for a JPEG (an `image2` source), where the
                // same spelling worked for a PNG (`png_pipe`), so re-reading the file is
                // not something a still can rely on. `tpad` never reads it twice (#1802).
                //
                // A proxy substitutes for the source here as it does for `File`, so what is
                // held is the proxy's last frame. Nothing forbids pairing an image source
                // with a moving proxy, and that combination would freeze the proxy on its
                // final frame; a proxy for a still is not a shape this expects.
                let decode_path = match &layer.proxy {
                    Some(p) => p.path.as_path(),
                    None => path.as_path(),
                };
                let arg = movie_filename_arg(decode_path);
                let Some(src) = add_movie(graph, idx, &format!("filename={arg}")) else {
                    bail!(graph, format!("failed to build still source layer={idx}"));
                };
                // **Held only when something else ends the export.** A held still never
                // ends, and without a composition duration the canvas never ends either,
                // so holding here would leave nothing at all to stop the graph: the render
                // does not return (measured). The composition's length is what the other
                // endless sources rely on too, and `Solid`/`Text` are safe only because a
                // generated layer cannot exist without an `out_point` to bound it. A still
                // can, so the unbounded case falls back to its single frame, which is what
                // it did before #1802 rather than a hang.
                if composition_duration.is_none() {
                    log::warn!(
                        "still not held: composition has no length layer={idx} path={}",
                        path.display()
                    );
                    log::debug!("video composition layer={idx} still source (unheld)");
                    src
                } else {
                    let Some(src) = add_tpad(graph, &format!("still{idx}"), src) else {
                        bail!(graph, format!("failed to build still tpad layer={idx}"));
                    };
                    // The cloned frames are timestamped from the frame counter at the
                    // composition's rate, so they arrive one output frame apart whatever
                    // the image demuxer claimed (it reports 25 fps for a still). **An `fps`
                    // node is not a substitute**: with a source whose timestamps do not
                    // advance it reads every frame as one it has already passed, discards
                    // it and asks for another, and nothing ever reaches the overlay
                    // (measured; the render never returned).
                    let Some(ctx) = add_setpts(graph, &format!("still{idx}"), src, &fps_str) else {
                        bail!(graph, format!("failed to build still setpts layer={idx}"));
                    };
                    log::debug!("video composition layer={idx} still source");
                    ctx
                }
            }
            LayerSource::Lavfi(spec) => {
                // A lavfi filtergraph string opened via FFmpeg's lavfi demuxer;
                // escape "\" and ":" for the option parser.
                let Some(ctx) = add_movie(graph, idx, &lavfi_movie_args(spec)) else {
                    bail!(graph, format!("failed to build lavfi source layer={idx}"));
                };
                log::debug!("video composition layer={idx} lavfi source");
                ctx
            }
            LayerSource::Solid(color) => {
                let args = super::solid_source::solid_color_args(
                    *color,
                    canvas_width,
                    canvas_height,
                    frame_rate,
                );
                let Some(ctx) = add_color_rgba(graph, &format!("l{idx}"), &args) else {
                    bail!(graph, format!("failed to build solid source layer={idx}"));
                };
                log::debug!("video composition layer={idx} solid source");
                ctx
            }
            LayerSource::Text(spec) => {
                let color_args =
                    format!("c=black@0.0:s={canvas_width}x{canvas_height}:r={fps_str}");
                let Some(base) = add_color_rgba(graph, &format!("l{idx}"), &color_args) else {
                    bail!(graph, format!("failed to build text base layer={idx}"));
                };
                let dt_args = crate::FilterStep::DrawText {
                    opts: super::text_source::spec_to_drawtext(spec),
                }
                .args();
                let Some(ctx) = add_drawtext(graph, &format!("l{idx}"), base, &dt_args) else {
                    bail!(graph, format!("failed to build text drawtext layer={idx}"));
                };
                log::debug!("video composition layer={idx} text source");
                ctx
            }
        };

        // Proxy upscale
        // When decoding from a proxy, scale the low-resolution frames up to the
        // original source resolution immediately, so trim/effects/compositing
        // all operate as if the original were used.
        if let Some(proxy) = &layer.proxy {
            let scale_filter = ff_sys::avfilter_get_by_name(c"scale".as_ptr());
            if scale_filter.is_null() {
                bail!(graph, "filter not found: scale");
            }
            let Ok(ps_name) = CString::new(format!("proxy_scale{idx}")) else {
                bail!(graph, "CString::new failed for proxy scale name");
            };
            let Ok(ps_args) = CString::new(format!("{}:{}", proxy.width, proxy.height)) else {
                bail!(graph, "CString::new failed for proxy scale args");
            };
            let mut ps_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut ps_ctx,
                scale_filter,
                ps_name.as_ptr(),
                ps_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create proxy scale filter layer={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, ps_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: movie→proxy_scale layer={idx}"));
            }
            chain_end = ps_ctx;
        }

        // A decoded layer enters the composition in limited range, the range the
        // output is read as. `scale` reads each frame's own range (`in_range` unset),
        // so a full-range source is converted and a limited one passes through
        // untouched; before this a full-range source was treated as limited (#1985).
        // An override retags the frames first, for a file whose tag is wrong.
        if matches!(layer.source, LayerSource::File(_) | LayerSource::Still(_)) {
            if let Some(range) = layer.source_range.and_then(range_token) {
                let args = format!("range={range}");
                match crate::filter_inner::add_raw_filter_step(
                    graph,
                    chain_end,
                    "setparams",
                    &args,
                    idx,
                    "src_range",
                ) {
                    Ok(ctx) => chain_end = ctx,
                    Err(e) => bail!(graph, format!("source range layer={idx}: {e}")),
                }
            }
            // The same step converts the matrix to BT.709 when the source's is known,
            // so every layer meets the others, and the output, in one matrix (#1986).
            let to_limited = match layer.source_matrix.and_then(matrix_token) {
                // Exact rounding and full chroma: the default path moves a neutral
                // grey by a level or two, which a correct conversion leaves where it
                // is, and which a frame read back by its luma notices.
                Some(matrix) => format!(
                    "out_range=tv:in_color_matrix={matrix}:out_color_matrix=bt709:\
                     flags=accurate_rnd+full_chroma_int"
                ),
                None => "out_range=tv".to_string(),
            };
            match crate::filter_inner::add_raw_filter_step(
                graph,
                chain_end,
                "scale",
                &to_limited,
                idx,
                "to_limited",
            ) {
                Ok(ctx) => chain_end = ctx,
                Err(e) => bail!(graph, format!("limited range layer={idx}: {e}")),
            }
        }

        // A source trim (`Trim` + `ResetPts`) arrives as the leading entries in
        // `layer.effects` and the start offset (`OffsetPts`) follows any `Speed`,
        // which is where an offset has to sit to survive the retime. All of them are built by the per-layer effects loop
        // below; see `VideoLayer::effects` for the ordering contract.

        let sx = layer.scale_x.value_at(Duration::ZERO);
        let sy = layer.scale_y.value_at(Duration::ZERO);
        if (sx - 1.0).abs() > f64::EPSILON || (sy - 1.0).abs() > f64::EPSILON {
            // Relative to the layer's own frame, so 1.0 is its native size and 0.5
            // half of it on each axis; relative to the canvas, a frame of another
            // aspect was stretched and the rule jumped at exactly 1.0 (#1790).
            let scale_filter = ff_sys::avfilter_get_by_name(c"scale".as_ptr());
            if scale_filter.is_null() {
                bail!(graph, "filter not found: scale");
            }
            let Ok(sc_name) = CString::new(format!("scale{idx}")) else {
                bail!(graph, "CString::new failed for scale name");
            };
            let Ok(sc_args) = CString::new(format!(
                "w='max(1,round(iw*{sx}))':h='max(1,round(ih*{sy}))'"
            )) else {
                bail!(graph, "CString::new failed for scale args");
            };
            let mut sc_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut sc_ctx,
                scale_filter,
                sc_name.as_ptr(),
                sc_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create scale filter layer={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, sc_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: →scale layer={idx}"));
            }
            chain_end = sc_ctx;
        }

        let rotation_deg = layer.rotation.value_at(Duration::ZERO);
        if rotation_deg.abs() > f64::EPSILON {
            let angle_rad = rotation_deg.to_radians();
            let rotate_filter = ff_sys::avfilter_get_by_name(c"rotate".as_ptr());
            if rotate_filter.is_null() {
                bail!(graph, "filter not found: rotate");
            }
            let Ok(rot_name) = CString::new(format!("layer_{idx}_rotate")) else {
                bail!(graph, "CString::new failed for rotate name");
            };
            let Ok(rot_args) = CString::new(format!("{angle_rad}")) else {
                bail!(graph, "CString::new failed for rotate args");
            };
            let mut rot_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut rot_ctx,
                rotate_filter,
                rot_name.as_ptr(),
                rot_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create rotate filter layer={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, rot_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: →rotate layer={idx}"));
            }
            chain_end = rot_ctx;
            log::debug!("video composition layer={idx} rotate angle_deg={rotation_deg}");
        }

        // Optional opacity
        //
        // For BlendMode::Normal the opacity is applied via colorchannelmixer so
        // the overlay filter can blend the alpha channel.
        //
        // For photographic blend modes (Multiply, Screen, etc.) opacity is
        // forwarded to the blend filter's `all_opacity` parameter instead; the
        // colorchannelmixer step is skipped entirely.
        let use_blend_filter = !matches!(layer.blend_mode, BlendMode::Normal);
        let is_animated_opacity =
            !use_blend_filter && matches!(layer.opacity, AnimatedValue::Track(_));
        let opacity_initial = layer.opacity.value_at(Duration::ZERO).clamp(0.0, 1.0);
        // True for any Normal-mode layer whose opacity may be < 1.0 (static or animated).
        // Both cases require yuva420p + colorchannelmixer so the overlay can use alpha blending.
        // Only the default overlay path (composite_op == Over, Normal blend) needs the
        // colorchannelmixer alpha pre-step; a non-Over Porter-Duff op handles its own
        // opacity (via `all_opacity` for the expression operators) in its own branch.
        let needs_alpha = !use_blend_filter
            && matches!(layer.composite_op, CompositeOp::Over)
            && (is_animated_opacity || opacity_initial < 1.0);
        // The layer's effect chain can itself produce a spatially-varying alpha
        // (chroma/color key, luma/rect/polygon masks, feather, alpha matte). The
        // `overlay` must then blend with that alpha via `:format=auto`; without it
        // overlay defaults to a non-alpha format and the keyed/masked transparency
        // is dropped — so the effect shows in the realtime preview but not export.
        let layer_has_alpha_effects = layer.effects.iter().any(|e| {
            matches!(
                e,
                FilterStep::ChromaKey { .. }
                    | FilterStep::ColorKey { .. }
                    | FilterStep::LumaKey { .. }
                    | FilterStep::RectMask { .. }
                    | FilterStep::RectMaskAnimated { .. }
                    | FilterStep::LumaMask { .. }
                    | FilterStep::PolygonMatte { .. }
                    | FilterStep::FeatherMask { .. }
                    | FilterStep::AlphaMatte { .. }
                    // `rotate` with a transparent fill leaves alpha in the exposed
                    // corners; the overlay must blend it (`:format=auto`) so the layers
                    // below show through instead of the corners rendering as black.
                    | FilterStep::RotateAnimated { .. }
            )
        });

        // A premultiplied source is divided back to straight colour before the
        // opacity pre-step scales its alpha. Divided after, by the alpha the opacity
        // had already scaled, it cancelled the opacity (#1981). It is a per-pixel
        // step, so taking it ahead of the layer's temporal steps changes nothing else.
        let unpremultiply = layer
            .effects
            .iter()
            .position(|e| matches!(e, crate::FilterStep::Unpremultiply));
        if let Some(eff_idx) = unpremultiply {
            match crate::filter_inner::add_and_link_step(
                graph,
                chain_end,
                &crate::FilterStep::Unpremultiply,
                idx * 1000 + eff_idx,
                "veff",
                &mut animations,
            ) {
                Ok(ctx) => chain_end = ctx,
                Err(e) => bail!(
                    graph,
                    format!("failed to add unpremultiply layer={idx} error={e}")
                ),
            }
        }

        if needs_alpha {
            // format=yuva420p: add alpha plane before colorchannelmixer
            let fmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
            if fmt_filter.is_null() {
                bail!(graph, "filter not found: format");
            }
            let Ok(fmt_name) = CString::new(format!("opacity_fmt{idx}")) else {
                bail!(graph, "CString::new failed for format name");
            };
            let mut fmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut fmt_ctx,
                fmt_filter,
                fmt_name.as_ptr(),
                c"yuva420p".as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create format filter layer={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, fmt_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: →format layer={idx}"));
            }
            chain_end = fmt_ctx;

            // colorchannelmixer: scale alpha plane by opacity
            let ccm_filter = ff_sys::avfilter_get_by_name(c"colorchannelmixer".as_ptr());
            if ccm_filter.is_null() {
                bail!(graph, "filter not found: colorchannelmixer");
            }
            let Ok(ccm_name) = CString::new(format!("ccm{idx}")) else {
                bail!(graph, "CString::new failed for colorchannelmixer name");
            };
            let Ok(ccm_args) = CString::new(format!("aa={opacity_initial:.6}")) else {
                bail!(graph, "CString::new failed for colorchannelmixer args");
            };
            let mut ccm_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut ccm_ctx,
                ccm_filter,
                ccm_name.as_ptr(),
                ccm_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create colorchannelmixer filter layer={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, ccm_ctx, 0);
            if ret < 0 {
                bail!(
                    graph,
                    format!("link failed: →colorchannelmixer layer={idx}")
                );
            }
            chain_end = ccm_ctx;

            // Register animation entry so tick() can update alpha per-frame.
            if let AnimatedValue::Track(ref track) = layer.opacity {
                animations.push(AnimationEntry {
                    node_name: format!("ccm{idx}"),
                    param: "aa",
                    track: track.clone(),
                    suffix: "",
                });
            }
        }

        for (eff_idx, step) in layer.effects.iter().enumerate() {
            // XFade is a 2-input cross-fade whose second input is the preceding
            // layer; it is wired by the post-loop transition block below, not by
            // add_and_link_step (whose second-input feed is caller-supplied).
            if matches!(step, crate::FilterStep::XFade { .. }) {
                continue;
            }
            // Already linked ahead of the opacity pre-step.
            if matches!(step, crate::FilterStep::Unpremultiply) {
                continue;
            }
            let combined_idx = idx * 1000 + eff_idx;
            let result = crate::filter_inner::add_and_link_step(
                graph,
                chain_end,
                step,
                combined_idx,
                "veff",
                &mut animations,
            );
            match result {
                Ok(ctx) => {
                    chain_end = ctx;
                    // setpts=PTS/factor compresses timestamps but in a pull-based filter graph
                    // the overlay consumes one movie frame per output frame (arrival order).
                    // An fps filter after setpts forces PTS-based frame selection, dropping or
                    // duplicating frames so the overlay receives the correct N/factor frames.
                    if let crate::FilterStep::Speed { .. } | crate::FilterStep::Retime { .. } = step
                    {
                        let fps_filter = ff_sys::avfilter_get_by_name(c"fps".as_ptr());
                        if fps_filter.is_null() {
                            bail!(graph, "filter not found: fps (speed)");
                        }
                        let Ok(fps_name) = CString::new(format!("fps_spd{combined_idx}")) else {
                            bail!(graph, "CString::new failed for fps_spd name");
                        };
                        let mut fps_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                        // Must match the canvas rate (`fps_str`), not a hardcoded 30.
                        let Ok(fps_args) = CString::new(format!("fps={fps_str}")) else {
                            bail!(graph, "CString::new failed for fps args");
                        };
                        let ret = ff_sys::avfilter_graph_create_filter(
                            &raw mut fps_ctx,
                            fps_filter,
                            fps_name.as_ptr(),
                            fps_args.as_ptr(),
                            std::ptr::null_mut(),
                            graph,
                        );
                        if ret < 0 {
                            bail!(
                                graph,
                                format!(
                                    "failed to create fps filter for speed \
                                     layer={idx} combined_idx={combined_idx}"
                                )
                            );
                        }
                        let ret = ff_sys::avfilter_link(chain_end, 0, fps_ctx, 0);
                        if ret < 0 {
                            bail!(graph, "link failed: setpts→fps_spd");
                        }
                        chain_end = fps_ctx;
                    }
                }
                Err(e) => bail!(
                    graph,
                    format!("failed to apply video effect layer={idx} eff={eff_idx}: {e}")
                ),
            }
        }

        if let Some((transition, duration, offset)) = layer.effects.iter().find_map(|s| match s {
            crate::FilterStep::XFade {
                transition,
                duration,
                offset,
            } => Some((*transition, *duration, *offset)),
            _ => None,
        }) {
            if !saved_chain.is_null() {
                let xfade_filter = ff_sys::avfilter_get_by_name(c"xfade".as_ptr());
                if xfade_filter.is_null() {
                    bail!(graph, "filter not found: xfade");
                }
                let xfade_args_str = format!(
                    "transition={}:duration={}:offset={}",
                    transition.as_str(),
                    duration,
                    offset,
                );
                let Ok(xfade_args) = CString::new(xfade_args_str.as_str()) else {
                    bail!(graph, "CString::new failed for xfade args");
                };
                let Ok(xfade_name) = CString::new(format!("xfade{idx}")) else {
                    bail!(graph, "CString::new failed for xfade name");
                };
                let mut xfade_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                let ret = ff_sys::avfilter_graph_create_filter(
                    &raw mut xfade_ctx,
                    xfade_filter,
                    xfade_name.as_ptr(),
                    xfade_args.as_ptr(),
                    std::ptr::null_mut(),
                    graph,
                );
                if ret < 0 {
                    bail!(
                        graph,
                        format!("failed to create xfade filter layer={idx} code={ret}")
                    );
                }
                // Each side placed on its own canvas, the incoming one starting at
                // its layer's start, and the fade run premultiplied: `xfade` mixes
                // every plane linearly, and straight alpha darkens where only one
                // side covers the pixel (#1790, measured in #2052).
                let canvas = (canvas_width, canvas_height);
                let sides = add_placement(
                    graph,
                    saved_chain,
                    canvas,
                    &fps_str,
                    (&saved_xy.0, &saved_xy.1),
                    saved_start,
                    idx,
                    "xa",
                    &mut animations,
                )
                .and_then(|a| {
                    add_placement(
                        graph,
                        chain_end,
                        canvas,
                        &fps_str,
                        (&layer_xy.0, &layer_xy.1),
                        layer_start,
                        idx,
                        "xb",
                        &mut animations,
                    )
                    .map(|b| (a, b))
                })
                .and_then(|(a, b)| {
                    let pa =
                        create_filter(graph, c"premultiply", &format!("xpre_a{idx}"), "inplace=1")?;
                    let pb =
                        create_filter(graph, c"premultiply", &format!("xpre_b{idx}"), "inplace=1")?;
                    // The fade runs in 4:4:4 YUV, as it did before placement: the
                    // GPU's dip reproduces `fadeblack`'s dip to luma 0, which RGB
                    // does not reach. 4:4:4 keeps the placement's exact position.
                    let a =
                        crate::filter_inner::add_format_step(graph, a, "yuva444p", idx, "xa_yuv")?;
                    let b =
                        crate::filter_inner::add_format_step(graph, b, "yuva444p", idx, "xb_yuv")?;
                    link(a, pa, 0, "placed A→premultiply")?;
                    link(b, pb, 0, "placed B→premultiply")?;
                    Ok((pa, pb))
                });
                let (side_a, side_b) = match sides {
                    Ok(pair) => pair,
                    Err(e) => bail!(
                        graph,
                        format!("failed to place the cross-fade layer={idx}: {e}")
                    ),
                };
                // A dip through a colour (`fadeblack`, `fadewhite`) fills every
                // plane with the colour, alpha included, so the transparent surround
                // of a placed layer would turn opaque and cover the tracks below. Its
                // alpha is taken from a plain fade of the two sides' alphas instead,
                // so the dip shows only where the layers cover.
                let dip = matches!(
                    transition,
                    crate::XfadeTransition::FadeBlack | crate::XfadeTransition::FadeWhite
                );
                let faded = if dip {
                    coverage_faded(graph, xfade_ctx, (side_a, side_b), duration, offset, idx)
                } else {
                    link(side_a, xfade_ctx, 0, "A→xfade[0]")
                        .and_then(|()| link(side_b, xfade_ctx, 1, "B→xfade[1]"))
                        .map(|()| xfade_ctx)
                };
                let faded = match faded {
                    Ok(ctx) => ctx,
                    Err(e) => bail!(
                        graph,
                        format!("failed to link the cross-fade layer={idx}: {e}")
                    ),
                };
                saved_chain = std::ptr::null_mut();
                let unpre = create_filter(
                    graph,
                    c"unpremultiply",
                    &format!("xunpre{idx}"),
                    "inplace=1",
                )
                .and_then(|u| link(faded, u, 0, "xfade→unpremultiply").map(|()| u));
                chain_end = match unpre {
                    Ok(u) => u,
                    Err(e) => bail!(
                        graph,
                        format!("failed to unpremultiply the cross-fade layer={idx}: {e}")
                    ),
                };
                placed = true;
                log::debug!(
                    "video composition xfade layer={idx} kind={} dur={} offset={}",
                    transition.as_str(),
                    duration,
                    offset,
                );
            } else {
                log::warn!(
                    "video composition layer={idx} has a FilterStep::XFade but no preceding \
                     layer to cross-fade from; hard cut applied"
                );
            }
        }

        if skip_overlay[idx] {
            // The next layer will xfade from this one; defer the overlay. A chain
            // already placed by a cross-fade keeps the start of its first layer.
            saved_chain = chain_end;
            if placed {
                saved_xy = (AnimatedValue::Static(0.0), AnimatedValue::Static(0.0));
            } else {
                saved_start = layer_start;
                saved_xy = layer_xy.clone();
            }
        } else if layer.composite_op != CompositeOp::Over {
            // Porter-Duff alpha compositing (#1222)
            //
            // A non-`Over` composite op drives this layer's compositing; the colour
            // `blend_mode` is not additionally applied. `A` = bottom (canvas) = pad 0,
            // `B` = top (layer) = pad 1.
            //
            // Both inputs have to be the canvas's size, so the layer is laid at its
            // position onto a transparent canvas first (#1790).
            if !placed {
                match add_placement(
                    graph,
                    chain_end,
                    (canvas_width, canvas_height),
                    &fps_str,
                    (&layer_xy.0, &layer_xy.1),
                    0.0,
                    idx,
                    "op",
                    &mut animations,
                ) {
                    Ok(ctx) => chain_end = ctx,
                    Err(e) => bail!(graph, format!("failed to place layer={idx}: {e}")),
                }
            }
            if let Some(expr) = layer.composite_op.blend_all_expr() {
                // In/Out/Atop/Xor → `blend all_expr=<expr>`. Normalise the layer to
                // yuv420p so both blend inputs share a format (as the photographic
                // blend branch does). Opacity is forwarded via `all_opacity`.
                let fmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
                if fmt_filter.is_null() {
                    bail!(graph, "filter not found: format (composite pre-norm)");
                }
                let Ok(cfmt_name) = CString::new(format!("composite_fmt{idx}")) else {
                    bail!(graph, "CString::new failed for composite format name");
                };
                let mut cfmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                let ret = ff_sys::avfilter_graph_create_filter(
                    &raw mut cfmt_ctx,
                    fmt_filter,
                    cfmt_name.as_ptr(),
                    c"yuv420p".as_ptr(),
                    std::ptr::null_mut(),
                    graph,
                );
                if ret < 0 {
                    bail!(
                        graph,
                        format!("failed to create composite format filter layer={idx} code={ret}")
                    );
                }
                let ret = ff_sys::avfilter_link(chain_end, 0, cfmt_ctx, 0);
                if ret < 0 {
                    bail!(graph, format!("link failed: →composite_fmt layer={idx}"));
                }
                chain_end = cfmt_ctx;

                let blend_filter = ff_sys::avfilter_get_by_name(c"blend".as_ptr());
                if blend_filter.is_null() {
                    bail!(graph, "filter not found: blend (composite)");
                }
                let Ok(cbl_name) = CString::new(format!("composite_blend{idx}")) else {
                    bail!(graph, "CString::new failed for composite blend name");
                };
                // `endall` on the last layer terminates output when its finite input
                // EOFs (see the photographic blend branch); without it the blend runs
                // forever against the infinite canvas. A canvas given a
                // `composition_duration` is not infinite, so the composition ends there
                // instead and this layer no longer decides it (#1803).
                let eof_action = if is_last && composition_duration.is_none() {
                    "endall"
                } else {
                    "pass"
                };
                let cbl_args_str = if (opacity_initial - 1.0).abs() < f64::from(f32::EPSILON) {
                    format!("all_expr={expr}:eof_action={eof_action}")
                } else {
                    format!(
                        "all_expr={expr}:all_opacity={opacity_initial:.6}:eof_action={eof_action}"
                    )
                };
                let Ok(cbl_args) = CString::new(cbl_args_str.as_str()) else {
                    bail!(graph, "CString::new failed for composite blend args");
                };
                let mut cblend_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                let ret = ff_sys::avfilter_graph_create_filter(
                    &raw mut cblend_ctx,
                    blend_filter,
                    cbl_name.as_ptr(),
                    cbl_args.as_ptr(),
                    std::ptr::null_mut(),
                    graph,
                );
                if ret < 0 {
                    bail!(
                        graph,
                        format!(
                            "failed to create composite blend layer={idx} args={cbl_args_str} code={ret}"
                        )
                    );
                }
                let ret = ff_sys::avfilter_link(prev_ctx, 0, cblend_ctx, 0);
                if ret < 0 {
                    bail!(
                        graph,
                        format!("link failed: base→composite_blend[0] layer={idx}")
                    );
                }
                let ret = ff_sys::avfilter_link(chain_end, 0, cblend_ctx, 1);
                if ret < 0 {
                    bail!(
                        graph,
                        format!("link failed: layer→composite_blend[1] layer={idx}")
                    );
                }
                log::debug!(
                    "video composition layer={idx} composite_op={:?} opacity={opacity_initial:.3}",
                    layer.composite_op
                );
                prev_ctx = cblend_ctx;
            } else {
                // Under → `overlay` with swapped pads: layer = pad 0 (bottom),
                // canvas = pad 1 (top), so the canvas composites over the layer.
                //
                // When opacity < 1.0, attenuate the layer's (pad 0) alpha via
                // colorchannelmixer before the swapped overlay — mirroring
                // `add_blend_under_step` so both Under paths handle opacity the
                // same way. The overlay below must use `format=auto` (not the
                // `yuv420` default, which carries no alpha) for the attenuated
                // alpha to survive. Animated opacity on a non-Over layer is not
                // tracked here; the initial value is used, consistent with the
                // expression operators above.
                if opacity_initial < 1.0 {
                    let fmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
                    if fmt_filter.is_null() {
                        bail!(graph, "filter not found: format (composite under opacity)");
                    }
                    let Ok(ufmt_name) = CString::new(format!("composite_under_fmt{idx}")) else {
                        bail!(graph, "CString::new failed for composite under format name");
                    };
                    let mut ufmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                    let ret = ff_sys::avfilter_graph_create_filter(
                        &raw mut ufmt_ctx,
                        fmt_filter,
                        ufmt_name.as_ptr(),
                        c"yuva420p".as_ptr(),
                        std::ptr::null_mut(),
                        graph,
                    );
                    if ret < 0 {
                        bail!(
                            graph,
                            format!(
                                "failed to create composite under format filter layer={idx} code={ret}"
                            )
                        );
                    }
                    let ret = ff_sys::avfilter_link(chain_end, 0, ufmt_ctx, 0);
                    if ret < 0 {
                        bail!(
                            graph,
                            format!("link failed: →composite_under_fmt layer={idx}")
                        );
                    }
                    chain_end = ufmt_ctx;

                    let ccm_filter = ff_sys::avfilter_get_by_name(c"colorchannelmixer".as_ptr());
                    if ccm_filter.is_null() {
                        bail!(
                            graph,
                            "filter not found: colorchannelmixer (composite under)"
                        );
                    }
                    let Ok(uccm_name) = CString::new(format!("composite_under_ccm{idx}")) else {
                        bail!(graph, "CString::new failed for composite under ccm name");
                    };
                    let Ok(uccm_args) = CString::new(format!("aa={opacity_initial:.6}")) else {
                        bail!(graph, "CString::new failed for composite under ccm args");
                    };
                    let mut uccm_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                    let ret = ff_sys::avfilter_graph_create_filter(
                        &raw mut uccm_ctx,
                        ccm_filter,
                        uccm_name.as_ptr(),
                        uccm_args.as_ptr(),
                        std::ptr::null_mut(),
                        graph,
                    );
                    if ret < 0 {
                        bail!(
                            graph,
                            format!(
                                "failed to create composite under colorchannelmixer layer={idx} code={ret}"
                            )
                        );
                    }
                    let ret = ff_sys::avfilter_link(chain_end, 0, uccm_ctx, 0);
                    if ret < 0 {
                        bail!(
                            graph,
                            format!("link failed: →composite_under_ccm layer={idx}")
                        );
                    }
                    chain_end = uccm_ctx;
                }

                // As above: only an endless canvas needs a layer to stop it (#1803).
                let eof_action = if is_last && composition_duration.is_none() {
                    "endall"
                } else {
                    "pass"
                };
                let overlay_filter = ff_sys::avfilter_get_by_name(c"overlay".as_ptr());
                if overlay_filter.is_null() {
                    bail!(graph, "filter not found: overlay (composite under)");
                }
                let Ok(uov_name) = CString::new(format!("composite_under{idx}")) else {
                    bail!(graph, "CString::new failed for composite under name");
                };
                let Ok(uov_args) = CString::new(format!("0:0:eof_action={eof_action}:format=auto"))
                else {
                    bail!(graph, "CString::new failed for composite under args");
                };
                let mut uov_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                let ret = ff_sys::avfilter_graph_create_filter(
                    &raw mut uov_ctx,
                    overlay_filter,
                    uov_name.as_ptr(),
                    uov_args.as_ptr(),
                    std::ptr::null_mut(),
                    graph,
                );
                if ret < 0 {
                    bail!(
                        graph,
                        format!("failed to create composite under overlay layer={idx} code={ret}")
                    );
                }
                let ret = ff_sys::avfilter_link(chain_end, 0, uov_ctx, 0);
                if ret < 0 {
                    bail!(
                        graph,
                        format!("link failed: layer→under_overlay[0] layer={idx}")
                    );
                }
                let ret = ff_sys::avfilter_link(prev_ctx, 0, uov_ctx, 1);
                if ret < 0 {
                    bail!(
                        graph,
                        format!("link failed: base→under_overlay[1] layer={idx}")
                    );
                }
                prev_ctx = uov_ctx;
            }
        } else if use_blend_filter {
            // Photographic blend mode (Multiply, Screen, Overlay, etc.)
            //
            // FFmpeg's `blend` filter takes two same-sized inputs and applies a
            // pixel-level blend operation.  Opacity is forwarded via `all_opacity`.
            // The `blend` filter does not support positional (x/y) placement.
            //
            // Both inputs are converted to planar float RGB, so `blend` evaluates its
            // formula on R/G/B rather than on luma and chroma (#1806). The canvas side
            // is converted too: leaving it to libavfilter's negotiation would let the
            // two inputs meet in whatever format it picks, which is how this route
            // ended up blending in YUV in the first place.
            let mode_name = blend_mode_to_ffmpeg(layer.blend_mode);
            // `blend` takes two inputs of one size and ignores alpha, so the layer is
            // placed at its position onto a transparent canvas, blended over the
            // whole canvas, given the placed layer's alpha back, and laid over the
            // accumulator: inside the layer `mix(acc, B(acc, layer), alpha)`,
            // outside it the accumulator, as on the GPU route (#1790, measured in
            // #2052). Both copies are split off here, before the blend's own
            // conversions.
            if !placed {
                match add_placement(
                    graph,
                    chain_end,
                    (canvas_width, canvas_height),
                    &fps_str,
                    (&layer_xy.0, &layer_xy.1),
                    0.0,
                    idx,
                    "bl",
                    &mut animations,
                ) {
                    Ok(ctx) => chain_end = ctx,
                    Err(e) => bail!(graph, format!("failed to place layer={idx}: {e}")),
                }
            }
            let splits = create_filter(graph, c"split", &format!("blend_lsplit{idx}"), "2")
                .and_then(|l| {
                    link(chain_end, l, 0, "placed→split")?;
                    let a = create_filter(graph, c"split", &format!("blend_asplit{idx}"), "2")?;
                    link(prev_ctx, a, 0, "accumulator→split")?;
                    Ok((l, a))
                });
            let (layer_split, acc_split) = match splits {
                Ok(pair) => pair,
                Err(e) => bail!(graph, format!("failed to split for blend layer={idx}: {e}")),
            };
            chain_end = layer_split;
            prev_ctx = acc_split;
            let work_fmt = crate::filter_inner::blend_work_format(mode_name);
            let Ok(bfmt_ctx) =
                crate::filter_inner::add_format_step(graph, chain_end, work_fmt, idx, "blend_fmt")
            else {
                bail!(
                    graph,
                    format!("failed to create format filter (blend pre-norm) layer={idx}")
                );
            };
            chain_end = bfmt_ctx;
            let Ok(base_fmt_ctx) = crate::filter_inner::add_format_step(
                graph,
                prev_ctx,
                work_fmt,
                idx,
                "blend_base_fmt",
            ) else {
                bail!(
                    graph,
                    format!("failed to create format filter (blend base pre-norm) layer={idx}")
                );
            };
            prev_ctx = base_fmt_ctx;

            let blend_filter = ff_sys::avfilter_get_by_name(c"blend".as_ptr());
            if blend_filter.is_null() {
                bail!(graph, "filter not found: blend");
            }
            let Ok(bl_name) = CString::new(format!("blend{idx}")) else {
                bail!(graph, "CString::new failed for blend name");
            };
            // Terminate the composition like the `overlay` path: `endall` on the
            // last layer ends output when its (finite) input EOFs. Without this the
            // `blend` filter's framesync defaults to `repeat` and runs forever
            // against the infinite `color` canvas that earlier `pass` overlays
            // forward — hanging the render. A canvas built with a
            // `composition_duration` is finite, so `pass` is safe there and the
            // composition's own length ends it rather than this layer (#1803).
            let eof_action = if is_last && composition_duration.is_none() {
                "endall"
            } else {
                "pass"
            };
            let bl_args_str = if (opacity_initial - 1.0).abs() < f64::from(f32::EPSILON) {
                format!("all_mode={mode_name}:eof_action={eof_action}")
            } else {
                format!(
                    "all_mode={mode_name}:all_opacity={opacity_initial:.6}:eof_action={eof_action}"
                )
            };
            let Ok(bl_args) = CString::new(bl_args_str.as_str()) else {
                bail!(graph, "CString::new failed for blend args");
            };
            let mut blend_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut blend_ctx,
                blend_filter,
                bl_name.as_ptr(),
                bl_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!(
                        "failed to create blend filter layer={idx} args={bl_args_str} code={ret}"
                    )
                );
            }
            // blend pad 0 = bottom (base canvas), pad 1 = top (layer content)
            let ret = ff_sys::avfilter_link(prev_ctx, 0, blend_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: base→blend[0] layer={idx}"));
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, blend_ctx, 1);
            if ret < 0 {
                bail!(graph, format!("link failed: layer→blend[1] layer={idx}"));
            }
            // Back to the composition's working format immediately: everything after
            // this point (further layers, the sink's own `format`) is unchanged by
            // the blend running in float RGB.
            let eof_action = if is_last && composition_duration.is_none() {
                "endall"
            } else {
                "pass"
            };
            let masked =
                crate::filter_inner::add_format_step(graph, blend_ctx, "rgba", idx, "blend_rgba")
                    .and_then(|main| {
                        let ex = create_filter(
                            graph,
                            c"alphaextract",
                            &format!("blend_alpha{idx}"),
                            "",
                        )?;
                        if ff_sys::avfilter_link(layer_split, 1, ex, 0) < 0 {
                            return Err(FilterError::CompositionFailed {
                                reason: "link failed: placed→alphaextract".into(),
                            });
                        }
                        let merge =
                            create_filter(graph, c"alphamerge", &format!("blend_merge{idx}"), "")?;
                        link(main, merge, 0, "blend→alphamerge")?;
                        link(ex, merge, 1, "alpha→alphamerge")?;
                        let ov = create_filter(
                            graph,
                            c"overlay",
                            &format!("blend_over{idx}"),
                            &format!("x=0:y=0:format=auto:eof_action={eof_action}"),
                        )?;
                        if ff_sys::avfilter_link(acc_split, 1, ov, 0) < 0 {
                            return Err(FilterError::CompositionFailed {
                                reason: "link failed: accumulator→blend overlay".into(),
                            });
                        }
                        link(merge, ov, 1, "masked blend→overlay")?;
                        Ok(ov)
                    });
            let masked = match masked {
                Ok(ctx) => ctx,
                Err(e) => bail!(graph, format!("failed to mask the blend layer={idx}: {e}")),
            };
            let Ok(post_ctx) =
                crate::filter_inner::add_format_step(graph, masked, "yuv420p", idx, "blend_post")
            else {
                bail!(
                    graph,
                    format!("failed to create format filter (blend post) layer={idx}")
                );
            };
            log::debug!(
                "video composition layer={idx} blend mode={mode_name} opacity={opacity_initial:.3}"
            );
            prev_ctx = post_ctx;
        } else {
            // Normal blend mode: overlay
            //
            // `pass` lets the canvas continue while other layers are still
            // producing, so the composition's end is the canvas's end. That only
            // works when the canvas has one: without `composition_duration` the
            // `color` source runs forever, and the graph has to borrow its end
            // from the last layer instead. Borrowing it is what made the export
            // depend on the order of the layer list rather than on where each
            // layer sits in time (#1803), so it is now the fallback for a caller
            // that cannot say how long the composition is, not the rule.
            //
            // When the overlay input has an alpha channel (animated opacity path),
            // `format=auto` tells FFmpeg to blend using that alpha.
            let eof_action = if is_last && composition_duration.is_none() {
                "endall"
            } else {
                "pass"
            };
            let overlay_filter = ff_sys::avfilter_get_by_name(c"overlay".as_ptr());
            if overlay_filter.is_null() {
                bail!(graph, "filter not found: overlay");
            }
            let Ok(ov_name) = CString::new(format!("overlay{idx}")) else {
                bail!(graph, "CString::new failed for overlay name");
            };
            // A layer placed by a cross-fade already sits at its position on a
            // canvas-sized frame with transparency around it.
            let (lx, ly) = if placed {
                (0, 0)
            } else {
                (
                    layer.x.value_at(Duration::ZERO).round() as i64,
                    layer.y.value_at(Duration::ZERO).round() as i64,
                )
            };
            let needs_eval_frame = !placed
                && (matches!(layer.x, AnimatedValue::Track(_))
                    || matches!(layer.y, AnimatedValue::Track(_)));
            let eval_suffix = if needs_eval_frame { ":eval=frame" } else { "" };
            let format_suffix = if needs_alpha || layer_has_alpha_effects || placed {
                ":format=auto"
            } else {
                ""
            };
            let Ok(ov_args) = CString::new(format!(
                "{lx}:{ly}:eof_action={eof_action}{eval_suffix}{format_suffix}"
            )) else {
                bail!(graph, "CString::new failed for overlay args");
            };
            let mut overlay_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut overlay_ctx,
                overlay_filter,
                ov_name.as_ptr(),
                ov_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create overlay filter layer={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(prev_ctx, 0, overlay_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: base→overlay[0] layer={idx}"));
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, overlay_ctx, 1);
            if ret < 0 {
                bail!(graph, format!("link failed: layer→overlay[1] layer={idx}"));
            }

            if let (false, AnimatedValue::Track(track)) = (placed, &layer.x) {
                animations.push(AnimationEntry {
                    node_name: format!("overlay{idx}"),
                    param: "x",
                    track: track.clone(),
                    suffix: "",
                });
            }
            if let (false, AnimatedValue::Track(track)) = (placed, &layer.y) {
                animations.push(AnimationEntry {
                    node_name: format!("overlay{idx}"),
                    param: "y",
                    track: track.clone(),
                    suffix: "",
                });
            }

            prev_ctx = overlay_ctx;
        }
    }

    // format=yuv420p: constrain output pixel format before sink
    let vfmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
    if vfmt_filter.is_null() {
        bail!(graph, "filter not found: format");
    }
    let mut vfmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut vfmt_ctx,
        vfmt_filter,
        c"vformat".as_ptr(),
        c"pix_fmts=yuv420p".as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create format filter code={ret}"));
    }
    let ret = ff_sys::avfilter_link(prev_ctx, 0, vfmt_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: last→format");
    }
    log::debug!("video composition format filter inserted output=yuv420p");

    let sink_filter = ff_sys::avfilter_get_by_name(c"buffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: buffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"vsink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create buffersink code={ret}"));
    }
    let ret = ff_sys::avfilter_link(vfmt_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: format→buffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        log::warn!("video composition avfilter_graph_config failed code={ret}");
        bail!(graph, format!("avfilter_graph_config failed code={ret}"));
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_video_graph(graph_nn, sink_nn);
    log::info!(
        "video composition graph built layers={layer_count} canvas={canvas_width}x{canvas_height}"
    );
    if animations.is_empty() {
        Ok(FilterGraph::from_prebuilt(inner))
    } else {
        Ok(FilterGraph::from_prebuilt_animated(inner, animations))
    }
}

/// Whether a step can leave its output at a size other than its input's, so a base
/// carrying it has to be placed on the canvas accumulator to keep the output
/// canvas-sized. Conservative: an opaque step (`Raw`, `ParseDesc`) counts.
fn may_change_size(step: &FilterStep) -> bool {
    matches!(
        step,
        FilterStep::Scale { .. }
            | FilterStep::ScaleAnimated { .. }
            | FilterStep::ScaleMultiplier { .. }
            | FilterStep::ScaleBy { .. }
            | FilterStep::Crop { .. }
            | FilterStep::CropAnimated { .. }
            | FilterStep::Pad { .. }
            | FilterStep::FitToAspect { .. }
            | FilterStep::FillToAspect { .. }
            | FilterStep::Rotate { .. }
            | FilterStep::RotateAnimated { .. }
            | FilterStep::Raw { .. }
            | FilterStep::ParseDesc { .. }
    )
}

/// A built realtime graph and the hidden inputs its composer feeds each tick.
pub(super) struct RealtimeGraph {
    pub(super) graph: FilterGraph,
    /// The canvas accumulator's input slot, when the base layer is placed on it.
    pub(super) canvas_slot: Option<usize>,
    /// `(layer, slot)` for each layer laid onto a transparent canvas before its
    /// stage: the composer pushes a transparent canvas frame into `slot` with each
    /// of the layer's frames (#1790).
    pub(super) placements: Vec<(usize, usize)>,
}

/// Safe entry point for [`build_realtime_composition_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_realtime_composition(
    layers: &[super::realtime_composer::RealtimeLayer],
    canvas: Option<(u32, u32)>,
) -> Result<RealtimeGraph, FilterError> {
    // Refused before any FFmpeg allocation: the filter path cannot build these
    // operators correctly (#1753; the implementation is #1784).
    if let Some(layer) = layers
        .iter()
        .find(|l| !l.composite_op.is_filter_path_supported())
    {
        return Err(FilterError::UnsupportedCompositeOp {
            op: layer.composite_op,
        });
    }
    // SAFETY: see the safety argument above.
    unsafe { build_realtime_composition_unsafe(layers, canvas) }
}

/// Builds a `buffersrc`-fed composition graph for real-time preview.
///
/// Unlike [`build_video_composition`] (which decodes internally via `movie`
/// sources and is pulled to completion), this creates one `buffersrc` per layer
/// so a host feeds externally-decoded frames per layer per tick. Every layer is
/// placed in canvas pixels: layer 0 is overlaid onto a hidden black
/// canvas `buffersrc` (the returned slot) unless placing it would be a per-frame
/// copy, in which case it is the accumulator itself; layers 1.. are composited on
/// top via the **same** `add_blend_normal_step` / `add_blend_photographic_step`
/// primitives [`build_video_composition`] uses, so per-layer effects and blend modes
/// match its output. Output is `rgba`, canvas-sized, for direct read-back.
///
/// # Safety
///
/// Follows the same avfilter ownership rules as [`build_video_composition_unsafe`].
unsafe fn build_realtime_composition_unsafe(
    layers: &[super::realtime_composer::RealtimeLayer],
    canvas: Option<(u32, u32)>,
) -> Result<RealtimeGraph, FilterError> {
    use std::ffi::CString;

    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    if layers.is_empty() {
        return Err(FilterError::CompositionFailed {
            reason: "no layers".to_string(),
        });
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }
    // SAFETY: `graph` was just allocated and is not configured yet.
    unsafe { use_bt709_converters(graph) };

    let buffer_filter = ff_sys::avfilter_get_by_name(c"buffer".as_ptr());
    if buffer_filter.is_null() {
        bail!(graph, "filter not found: buffer");
    }
    let mut src_ctxs: Vec<Option<NonNull<ff_sys::AVFilterContext>>> =
        Vec::with_capacity(layers.len());
    for (idx, layer) in layers.iter().enumerate() {
        let pix = crate::filter_inner::pixel_format_to_av(layer.pixel_format);
        // No declared rate: this path has never declared one and none of its filters
        // require a constant one (the `fps` filter below is inserted only for a
        // `Speed` step). Declaring it here would change the input link for every
        // composition, which is beyond fixing `FilterGraph::xfade`.
        let args_str =
            crate::filter_inner::video_buffersrc_args(layer.width, layer.height, pix, None);
        let Ok(args) = CString::new(args_str.as_str()) else {
            bail!(graph, "CString::new failed for buffersrc args");
        };
        let Ok(name) = CString::new(format!("in{idx}")) else {
            bail!(graph, "CString::new failed for buffersrc name");
        };
        let mut ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
        let ret = ff_sys::avfilter_graph_create_filter(
            &raw mut ctx,
            buffer_filter,
            name.as_ptr(),
            args.as_ptr(),
            std::ptr::null_mut(),
            graph,
        );
        if ret < 0 {
            bail!(
                graph,
                format!("failed to create buffersrc layer={idx} code={ret}")
            );
        }
        src_ctxs.push(Some(NonNull::new_unchecked(ctx)));
    }

    // Animation entries registered by per-layer opacity/position tracks and by
    // `*Animated` per-layer effects. When non-empty the graph is returned animated so
    // the per-frame tick drives them. Declared before the base-effects loop so base
    // layer effect animations (e.g. Ken Burns `CropAnimated`) are collected too.
    let mut animations: Vec<AnimationEntry> = Vec::new();

    // The canvas every layer is placed on, in pixels. `None` is a
    // standalone caller with no project canvas: the base layer's own size.
    let (canvas_w, canvas_h) = canvas.unwrap_or((layers[0].width, layers[0].height));

    let Some(base_src) = src_ctxs[0] else {
        bail!(graph, "layer 0 buffersrc missing");
    };
    let base = &layers[0];
    let base_sx = base.scale_x.value_at(Duration::ZERO);
    let base_sy = base.scale_y.value_at(Duration::ZERO);
    let base_rotation_deg = base.rotation.value_at(Duration::ZERO);
    let base_placed = (base_sx - 1.0).abs() > f64::EPSILON
        || (base_sy - 1.0).abs() > f64::EPSILON
        || base_rotation_deg.abs() > f64::EPSILON
        || !matches!(base.x, AnimatedValue::Static(v) if v.abs() <= f64::EPSILON)
        || !matches!(base.y, AnimatedValue::Static(v) if v.abs() <= f64::EPSILON);
    // Layer 0 stays the accumulator when placing it would only be a per-frame copy
    // (measured at 4.5 ms per 1080p frame in release, too much to pay on the common
    // identity base). With a project canvas that means: identity transform, already
    // canvas-sized, no effect that could change its size. With no canvas the base's
    // chain *defines* the output size, as it always has for a standalone caller, so an
    // identity base keeps the direct chain whatever its effects do to its size.
    let direct = !base_placed
        && match canvas {
            None => true,
            Some(c) => (base.width, base.height) == c && !base.effects.iter().any(may_change_size),
        };
    let mut canvas_slot: Option<usize> = None;
    let mut placements: Vec<(usize, usize)> = Vec::new();
    let mut acc = if direct {
        let mut acc = base_src.as_ptr();
        for (j, step) in base.effects.iter().enumerate() {
            acc = match crate::filter_inner::add_and_link_step(
                graph,
                acc,
                step,
                j,
                "rt_base",
                &mut animations,
            ) {
                Ok(c) => c,
                Err(e) => bail!(graph, format!("base layer effect failed: {e:?}")),
            };
        }
        acc
    } else {
        // The accumulator is a hidden rgba buffersrc the composer feeds one black
        // canvas frame per tick (slot `layers.len()`, so the public slots keep their
        // numbers). Layer 0 is placed onto it exactly as an overlay is, so a base
        // transform renders in canvas space, the construction the export path has
        // always used: `scale = canvas * s` when s != 1, `rotate`, then `overlay` at
        // (x, y). Nothing fits the base; framing is a `FitMode` effect.
        let canvas_args_str = crate::filter_inner::video_buffersrc_args(
            canvas_w,
            canvas_h,
            crate::filter_inner::pixel_format_to_av(ff_format::PixelFormat::Rgba),
            None,
        );
        let Ok(canvas_args) = CString::new(canvas_args_str.as_str()) else {
            bail!(graph, "CString::new failed for canvas buffersrc args");
        };
        let mut canvas_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
        let ret = ff_sys::avfilter_graph_create_filter(
            &raw mut canvas_ctx,
            buffer_filter,
            c"canvas".as_ptr(),
            canvas_args.as_ptr(),
            std::ptr::null_mut(),
            graph,
        );
        if ret < 0 {
            bail!(
                graph,
                format!("failed to create canvas buffersrc code={ret}")
            );
        }
        canvas_slot = Some(src_ctxs.len());
        src_ctxs.push(Some(NonNull::new_unchecked(canvas_ctx)));

        let mut base_steps: Vec<FilterStep> = Vec::with_capacity(base.effects.len() + 2);
        if (base_sx - 1.0).abs() > f64::EPSILON || (base_sy - 1.0).abs() > f64::EPSILON {
            // Relative to the layer's own frame, as on the export path (#1790).
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let sw = ((f64::from(base.width) * base_sx).round() as u32).max(1);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let sh = ((f64::from(base.height) * base_sy).round() as u32).max(1);
            base_steps.push(FilterStep::Scale {
                width: sw,
                height: sh,
                algorithm: ScaleAlgorithm::Bicubic,
            });
        }
        if base_rotation_deg.abs() > f64::EPSILON {
            base_steps.push(FilterStep::RotateAnimated {
                angle: AnimatedValue::Static(base_rotation_deg),
                fill_color: "black".to_string(),
            });
        }
        base_steps.extend(base.effects.iter().cloned());
        let (x, x_track) = match &base.x {
            AnimatedValue::Static(v) => (*v, None),
            AnimatedValue::Track(t) => (0.0, Some(t)),
        };
        let (y, y_track) = match &base.y {
            AnimatedValue::Static(v) => (*v, None),
            AnimatedValue::Track(t) => (0.0, Some(t)),
        };
        // Base opacity is applied host-side (see `RealtimeLayer::opacity`), and the
        // base blends `Normal` / `Over` against the canvas whatever its own mode says.
        let params = crate::filter_inner::NormalBlendParams {
            opacity: 1.0,
            opacity_track: None,
            x,
            y,
            x_track,
            y_track,
            alpha: ff_format::AlphaMode::Straight,
        };
        match crate::filter_inner::add_blend_normal_step(
            graph,
            canvas_ctx,
            base_src.as_ptr(),
            &base_steps,
            &params,
            0,
            &mut animations,
        ) {
            Ok(c) => c,
            Err(e) => bail!(graph, format!("base placement failed: {e:?}")),
        }
    };

    for idx in 1..layers.len() {
        let layer = &layers[idx];
        let Some(top_src) = src_ctxs[idx] else {
            bail!(graph, format!("missing buffersrc for layer={idx}"));
        };
        // Apply the layer's static transform (scale multiplier + rotation,
        // evaluated at t=0 to match the export path), then its effects. The
        // layer keeps its own size at 1.0, as on the export path: force-scaling it to
        // the canvas first made an overlay fill the canvas in the preview only
        // (#1790).
        let mut top_steps: Vec<FilterStep> = Vec::with_capacity(layer.effects.len() + 2);
        let sx = layer.scale_x.value_at(Duration::ZERO);
        let sy = layer.scale_y.value_at(Duration::ZERO);
        if (sx - 1.0).abs() > f64::EPSILON || (sy - 1.0).abs() > f64::EPSILON {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let sw = ((f64::from(layer.width) * sx).round() as u32).max(1);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let sh = ((f64::from(layer.height) * sy).round() as u32).max(1);
            top_steps.push(FilterStep::Scale {
                width: sw,
                height: sh,
                algorithm: ScaleAlgorithm::Bicubic,
            });
        }
        let rotation_deg = layer.rotation.value_at(Duration::ZERO);
        if rotation_deg.abs() > f64::EPSILON {
            top_steps.push(FilterStep::RotateAnimated {
                angle: AnimatedValue::Static(rotation_deg),
                fill_color: "black".to_string(),
            });
        }
        top_steps.extend(layer.effects.iter().cloned());
        // A composite operator and a photographic blend need the layer at the
        // canvas's size: it is laid at its position onto a hidden transparent canvas
        // input that the composer pushes with the layer's frame, as the base canvas
        // is, rather than a `color` source whose own clock cannot follow a seek
        // (#1790, measured in #2052).
        let needs_placement =
            layer.composite_op != CompositeOp::Over || layer.blend_mode != BlendMode::Normal;
        let (top_src, top_steps) = if needs_placement {
            let placed = (|| -> Result<*mut ff_sys::AVFilterContext, FilterError> {
                let args = crate::filter_inner::video_buffersrc_args(
                    canvas_w,
                    canvas_h,
                    crate::filter_inner::pixel_format_to_av(ff_format::PixelFormat::Rgba),
                    None,
                );
                let place_src =
                    create_filter(graph, c"buffer", &format!("place_canvas{idx}"), &args)?;
                placements.push((idx, src_ctxs.len()));
                src_ctxs.push(NonNull::new(place_src));
                let mut top = top_src.as_ptr();
                // Audio-only steps are skipped, as the blend and composite helpers
                // skip them.
                for (j, step) in top_steps.iter().enumerate() {
                    if crate::filter_inner::is_audio_only(step) {
                        continue;
                    }
                    top = crate::filter_inner::add_and_link_step(
                        graph,
                        top,
                        step,
                        idx * 1000 + j,
                        "rt_place",
                        &mut animations,
                    )?;
                }
                let top =
                    crate::filter_inner::add_format_step(graph, top, "rgba", idx, "rt_place_lfmt")?;
                let ov = add_placement_overlay(
                    graph,
                    &format!("rt_place{idx}"),
                    (&layer.x, &layer.y),
                    "",
                    &mut animations,
                )?;
                link(place_src, ov, 0, "placement canvas→overlay")?;
                link(top, ov, 1, "layer→placement overlay")?;
                crate::filter_inner::add_format_step(graph, ov, "rgba", idx, "rt_place_out")
            })();
            let placed = match placed {
                Ok(ctx) => NonNull::new(ctx),
                Err(e) => bail!(graph, format!("placement failed layer={idx}: {e:?}")),
            };
            let Some(placed) = placed else {
                bail!(graph, format!("placement returned no filter layer={idx}"));
            };
            (placed, Vec::new())
        } else {
            (top_src, top_steps)
        };
        acc = if layer.composite_op != CompositeOp::Over {
            // Porter-Duff (Under/In/Out/Atop/Xor) via the same shared construction the
            // export path and `FilterStep::Composite` use. The colour `blend_mode` is
            // not additionally applied, and opacity is the static clamped value —
            // animated opacity/position on a non-Over layer is intentionally not
            // tracked, matching export.
            #[allow(clippy::cast_possible_truncation)]
            let opacity = layer.opacity.value_at(Duration::ZERO).clamp(0.0, 1.0) as f32;
            match crate::filter_inner::add_composite_step(
                graph,
                acc,
                top_src.as_ptr(),
                &top_steps,
                layer.composite_op,
                opacity,
                ff_format::AlphaMode::Straight,
                idx,
            ) {
                Ok(c) => c,
                Err(e) => bail!(graph, format!("composite failed layer={idx}: {e:?}")),
            }
        } else if layer.blend_mode == BlendMode::Normal {
            // Lower the layer's `AnimatedValue` opacity/position to the existing
            // blend parameters (static value, or a track wired for `send_command`).
            #[allow(clippy::cast_possible_truncation)]
            let (opacity, opacity_track) = match &layer.opacity {
                // Clamp the static value to [0,1] before it reaches the blend args,
                // matching the export path (`build_video_composition`).
                AnimatedValue::Static(v) => ((*v).clamp(0.0, 1.0) as f32, None),
                AnimatedValue::Track(t) => (1.0, Some(t)),
            };
            let (x, x_track) = match &layer.x {
                AnimatedValue::Static(v) => (*v, None),
                AnimatedValue::Track(t) => (0.0, Some(t)),
            };
            let (y, y_track) = match &layer.y {
                AnimatedValue::Static(v) => (*v, None),
                AnimatedValue::Track(t) => (0.0, Some(t)),
            };
            let params = crate::filter_inner::NormalBlendParams {
                opacity,
                opacity_track,
                x,
                y,
                x_track,
                y_track,
                alpha: ff_format::AlphaMode::Straight,
            };
            match crate::filter_inner::add_blend_normal_step(
                graph,
                acc,
                top_src.as_ptr(),
                &top_steps,
                &params,
                idx,
                &mut animations,
            ) {
                Ok(c) => c,
                Err(e) => bail!(graph, format!("normal blend failed layer={idx}: {e:?}")),
            }
        } else {
            let mode_name = blend_mode_to_ffmpeg(layer.blend_mode);
            // Clamp to [0,1] before `all_opacity`, matching the export path.
            #[allow(clippy::cast_possible_truncation)]
            let opacity = layer.opacity.value_at(Duration::ZERO).clamp(0.0, 1.0) as f32;
            // Blended over the whole canvas, then given the placed layer's alpha
            // and laid over the accumulator, as on the export path: `blend` ignores
            // alpha, so outside the layer the accumulator has to come back (#1790).
            let masked = (|| -> Result<*mut ff_sys::AVFilterContext, FilterError> {
                let lsplit = create_filter(graph, c"split", &format!("rt_blend_lsplit{idx}"), "2")?;
                link(top_src.as_ptr(), lsplit, 0, "placed→split")?;
                let asplit = create_filter(graph, c"split", &format!("rt_blend_asplit{idx}"), "2")?;
                link(acc, asplit, 0, "accumulator→split")?;
                let blended = crate::filter_inner::add_blend_photographic_step(
                    graph,
                    asplit,
                    lsplit,
                    &top_steps,
                    &crate::filter_inner::PhotographicBlendParams {
                        mode_name,
                        opacity,
                        // The realtime pipeline is rgba end to end.
                        out_fmt: Some("rgba"),
                    },
                    idx,
                )?;
                let ex =
                    create_filter(graph, c"alphaextract", &format!("rt_blend_alpha{idx}"), "")?;
                if ff_sys::avfilter_link(lsplit, 1, ex, 0) < 0 {
                    return Err(FilterError::CompositionFailed {
                        reason: "link failed: placed→alphaextract".into(),
                    });
                }
                let merge =
                    create_filter(graph, c"alphamerge", &format!("rt_blend_merge{idx}"), "")?;
                link(blended, merge, 0, "blend→alphamerge")?;
                link(ex, merge, 1, "alpha→alphamerge")?;
                let ov = create_filter(
                    graph,
                    c"overlay",
                    &format!("rt_blend_over{idx}"),
                    "x=0:y=0:format=auto",
                )?;
                if ff_sys::avfilter_link(asplit, 1, ov, 0) < 0 {
                    return Err(FilterError::CompositionFailed {
                        reason: "link failed: accumulator→blend overlay".into(),
                    });
                }
                link(merge, ov, 1, "masked blend→overlay")?;
                crate::filter_inner::add_format_step(graph, ov, "rgba", idx, "rt_blend_out")
            })();
            match masked {
                Ok(c) => c,
                Err(e) => bail!(graph, format!("blend failed layer={idx}: {e:?}")),
            }
        };
    }

    // format=rgba: constrain output for direct read-back
    let vfmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
    if vfmt_filter.is_null() {
        bail!(graph, "filter not found: format");
    }
    let mut vfmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut vfmt_ctx,
        vfmt_filter,
        c"rtformat".as_ptr(),
        c"pix_fmts=rgba".as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create format filter code={ret}"));
    }
    let ret = ff_sys::avfilter_link(acc, 0, vfmt_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: last→format");
    }

    let sink_filter = ff_sys::avfilter_get_by_name(c"buffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: buffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"vsink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create buffersink code={ret}"));
    }
    let ret = ff_sys::avfilter_link(vfmt_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: format→buffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        bail!(graph, format!("avfilter_graph_config failed code={ret}"));
    }

    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_video_inputs(graph_nn, src_ctxs, sink_nn);
    log::info!(
        "realtime composition graph built layers={} animations={}",
        layers.len(),
        animations.len()
    );
    let graph = if animations.is_empty() {
        FilterGraph::from_prebuilt(inner)
    } else {
        FilterGraph::from_prebuilt_animated(inner, animations)
    };
    Ok(RealtimeGraph {
        graph,
        canvas_slot,
        placements,
    })
}

/// Safe entry point for [`build_audio_mix_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_audio_mix(
    sample_rate: u32,
    channel_layout: ChannelLayout,
    tracks: &[AudioTrack],
) -> Result<FilterGraph, FilterError> {
    // SAFETY: see the safety argument above.
    unsafe { build_audio_mix_unsafe(sample_rate, channel_layout, tracks) }
}

/// # Safety
///
/// Follows the same avfilter ownership rules as
/// [`build_video_composition_unsafe`]: every pointer it creates it also owns
/// and frees, and none crosses the function boundary.
unsafe fn build_audio_mix_unsafe(
    sample_rate: u32,
    channel_layout: ChannelLayout,
    tracks: &[AudioTrack],
) -> Result<FilterGraph, FilterError> {
    use std::ffi::CString;

    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }

    let track_count = tracks.len();
    let mut end_ctxs: Vec<*mut ff_sys::AVFilterContext> = Vec::with_capacity(track_count);
    let mut animations: Vec<AnimationEntry> = Vec::new();

    for (idx, track) in tracks.iter().enumerate() {
        let path = track
            .source
            .to_string_lossy()
            .replace('\\', "/")
            .replace(':', "\\:");

        let amovie_filter = ff_sys::avfilter_get_by_name(c"amovie".as_ptr());
        if amovie_filter.is_null() {
            bail!(graph, "filter not found: amovie");
        }
        let Ok(amovie_name) = CString::new(format!("amovie{idx}")) else {
            bail!(graph, "CString::new failed for amovie name");
        };
        let Ok(amovie_args) = CString::new(format!("filename={path}")) else {
            bail!(graph, "CString::new failed for amovie args");
        };
        let mut amovie_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
        let ret = ff_sys::avfilter_graph_create_filter(
            &raw mut amovie_ctx,
            amovie_filter,
            amovie_name.as_ptr(),
            amovie_args.as_ptr(),
            std::ptr::null_mut(),
            graph,
        );
        if ret < 0 {
            bail!(
                graph,
                format!("failed to create amovie filter track={idx} code={ret}")
            );
        }
        log::debug!("audio mix track={idx} amovie source path={path}");
        let mut chain_end = amovie_ctx;

        // Source trim (in/out) and start offset arrive as leading entries in
        // `track.effects` (`ATrim` + `AResetPts` for the source window,
        // `AudioDelay` for the offset) and are built by the per-track effects
        // loop below.

        if track.sample_rate != sample_rate {
            let src_rate = track.sample_rate;
            let aresample_filter = ff_sys::avfilter_get_by_name(c"aresample".as_ptr());
            if aresample_filter.is_null() {
                bail!(graph, "filter not found: aresample");
            }
            let Ok(ar_name) = CString::new(format!("aresample{idx}")) else {
                bail!(graph, "CString::new failed for aresample name");
            };
            let Ok(ar_args) = CString::new(format!("{sample_rate}")) else {
                bail!(graph, "CString::new failed for aresample args");
            };
            let mut ar_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut ar_ctx,
                aresample_filter,
                ar_name.as_ptr(),
                ar_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create aresample filter track={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, ar_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: amovie→aresample track={idx}"));
            }
            chain_end = ar_ctx;
            log::info!(
                "audio track resampled track={idx} source_rate={src_rate} target_rate={sample_rate}"
            );
        }

        // Every input is converted to the mix's layout, whatever it declares: the
        // declaration is not read from the file, and `amix` takes its layout from its
        // first input, so a stereo clip ahead of a 5.1 one collapsed the mix to two
        // channels (#1823). A layout already in place makes the conversion a no-op.
        // A channel route is the exception: it picks from the source's own channels
        // and yields stereo itself, so converting first would hand it a downmix.
        let routed = track
            .effects
            .iter()
            .any(|e| matches!(e, crate::FilterStep::RouteChannels { .. }));
        if !matches!(channel_layout, ChannelLayout::Other(_)) && !routed {
            let af_args_str = format!("channel_layouts={}", channel_layout.name());
            let aformat_filter = ff_sys::avfilter_get_by_name(c"aformat".as_ptr());
            if aformat_filter.is_null() {
                bail!(graph, "filter not found: aformat");
            }
            let Ok(af_name) = CString::new(format!("aformat_layout{idx}")) else {
                bail!(graph, "CString::new failed for aformat layout name");
            };
            let Ok(af_args) = CString::new(af_args_str.as_str()) else {
                bail!(graph, "CString::new failed for aformat layout args");
            };
            let mut af_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut af_ctx,
                aformat_filter,
                af_name.as_ptr(),
                af_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create aformat layout filter track={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, af_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: →aformat_layout track={idx}"));
            }
            chain_end = af_ctx;
            log::debug!(
                "audio track reformatted track={idx} layout={}",
                channel_layout.name()
            );
        }

        // (The start offset is applied via an `AudioDelay` effect in the loop below.)

        // Volume (always inserted so the node can be targeted by send_command)
        // A route picks the input's channels before the volume and the balance pan
        // act on them: after the pan, which keeps only its source's first two
        // channels, a route to any other channel read silence (#2004).
        let route = track
            .effects
            .iter()
            .position(|e| matches!(e, crate::FilterStep::RouteChannels { .. }));
        if let Some(eff_idx) = route {
            match crate::filter_inner::add_and_link_step(
                graph,
                chain_end,
                &track.effects[eff_idx],
                idx * 1000 + eff_idx,
                "aeff",
                &mut animations,
            ) {
                Ok(ctx) => chain_end = ctx,
                Err(e) => bail!(
                    graph,
                    format!("failed to add channel route track={idx} error={e}")
                ),
            }
        }

        {
            // Warn if animated pan was requested — not yet implemented.
            if matches!(track.pan, AnimatedValue::Track(_)) {
                log::warn!("animated pan not supported; using initial value track_index={idx}");
            }

            let vol_db = track.volume.value_at(Duration::ZERO);
            let node_name = format!("audio_{idx}_volume");
            let vol_filter = ff_sys::avfilter_get_by_name(c"volume".as_ptr());
            if vol_filter.is_null() {
                bail!(graph, "filter not found: volume");
            }
            let Ok(vol_name) = CString::new(node_name.as_str()) else {
                bail!(graph, "CString::new failed for volume name");
            };
            let Ok(vol_args) = CString::new(format!("{vol_db}dB")) else {
                bail!(graph, "CString::new failed for volume args");
            };
            let mut vol_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut vol_ctx,
                vol_filter,
                vol_name.as_ptr(),
                vol_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create volume filter track={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, vol_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: →volume track={idx}"));
            }
            chain_end = vol_ctx;

            // Register animation entry if the volume is time-varying.
            // The `volume` filter option is a string expression: append "dB" so
            // that `apply_animations` sends e.g. "-60.000000dB" not "-60.000000".
            if let AnimatedValue::Track(ref vol_track) = track.volume {
                animations.push(AnimationEntry {
                    node_name: node_name.clone(),
                    param: "volume",
                    track: vol_track.clone(),
                    suffix: "dB",
                });
            }
        }

        // Static stereo pan (balance): center is a unity passthrough, so a `pan`
        // filter is inserted only when the pan is off-center. `l_gain`/`r_gain`
        // attenuate the opposite channel linearly; an animated pan is not applied
        // per sample (warned above) and uses its initial value. The value is
        // clamped to [-1.0, 1.0] to match the preview mixer's `set_pan` and avoid
        // a negative (phase-inverting) gain from an out-of-range track animation.
        {
            let pan_pos = track.pan.value_at(Duration::ZERO).clamp(-1.0, 1.0);
            if pan_pos.abs() > 1e-6 {
                let l_gain = (1.0 - pan_pos).min(1.0);
                let r_gain = (1.0 + pan_pos).min(1.0);
                let node_name = format!("audio_{idx}_pan");
                let pan_filter = ff_sys::avfilter_get_by_name(c"pan".as_ptr());
                if pan_filter.is_null() {
                    bail!(graph, "filter not found: pan");
                }
                let Ok(pan_name) = CString::new(node_name.as_str()) else {
                    bail!(graph, "CString::new failed for pan name");
                };
                let Ok(pan_args) = CString::new(format!("stereo|c0={l_gain}*c0|c1={r_gain}*c1"))
                else {
                    bail!(graph, "CString::new failed for pan args");
                };
                let mut pan_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
                let ret = ff_sys::avfilter_graph_create_filter(
                    &raw mut pan_ctx,
                    pan_filter,
                    pan_name.as_ptr(),
                    pan_args.as_ptr(),
                    std::ptr::null_mut(),
                    graph,
                );
                if ret < 0 {
                    bail!(
                        graph,
                        format!("failed to create pan filter track={idx} code={ret}")
                    );
                }
                let ret = ff_sys::avfilter_link(chain_end, 0, pan_ctx, 0);
                if ret < 0 {
                    bail!(graph, format!("link failed: →pan track={idx}"));
                }
                chain_end = pan_ctx;
            }
        }

        for (eff_idx, step) in track.effects.iter().enumerate() {
            // Already linked ahead of the volume and pan.
            if Some(eff_idx) == route {
                continue;
            }
            let combined_idx = idx * 1000 + eff_idx;
            // FilterStep::Speed uses `setpts` for video but needs audio-specific
            // handling here, and `atempo` (pitch-preserving WSOLA) is not used on this
            // path at any factor. Its ring buffer silently overflows above 2.0 (the
            // internal assert skips the check when tempo > 2.0), and it produces NaN
            // when both the current fragment and the ring buffer are silent (the
            // cross-correlation denominator goes 0/0), which a mix with silent inputs
            // reaches easily. `asetrate` + `aresample` is free of WSOLA
            // arithmetic, so it is used for every non-unity speed.
            //
            // **The two expansions do not mean the same thing.** This one shifts the
            // pitch with the speed (the "vinyl effect"); the single-source builder's
            // `add_atempo_chain` preserves it. So `speed` sounds different depending on
            // which builder an input went through, and that difference is not settled:
            // making them agree would change what `speed` means to every caller, which
            // wants a decision rather than a quiet choice here (#1863 records it and
            // does not decide).
            let result = if let crate::FilterStep::Speed { factor } = step {
                // For small ratios (e.g. 1.5x) the SWR FIR is only ~48 taps, so the
                // resampler stays well clear of the arithmetic that troubles WSOLA.
                //
                // amovie outputs at the file's native rate (e.g. 44100 Hz) while
                // `sample_rate` is the target mix rate (e.g. 48000 Hz).  The optional
                // aresample earlier in the chain fires only when track.sample_rate !=
                // sample_rate, but track.sample_rate is set to the target rate in the
                // pipeline, so the audio may still be at the file's native rate here.
                // Normalise to sample_rate before the speed chain so that
                //   new_sr = sample_rate * factor
                // is correct regardless of the source file's sample rate.
                let Ok(norm_ctx) = add_rate_normaliser(
                    graph,
                    chain_end,
                    sample_rate,
                    &format!("spd{combined_idx}"),
                ) else {
                    bail!(
                        graph,
                        format!("failed to normalise rate for speed track={idx}")
                    );
                };
                chain_end = norm_ctx;

                // Now chain_end is at sample_rate; new_sr = sample_rate * factor
                // gives the correct asetrate value for the desired speedup.
                let new_sr = (f64::from(sample_rate) * factor).round() as u32;
                crate::filter_inner::add_asetrate_resample_chain(
                    graph,
                    chain_end,
                    new_sr,
                    sample_rate,
                    channel_layout.channels(),
                    combined_idx,
                )
            } else if let crate::FilterStep::PitchShift { semitones, algo } = step {
                // PitchShift is compound: `asetrate` shifts the pitch and the
                // duration together, and an `atempo` chain restores the duration.
                // The generic step path below creates a bare `asetrate`, which
                // cannot configure, so the whole render failed here (#1817).
                // The expansion is shared with the single-source builder rather
                // than repeated, the same way `Speed` above reuses
                // `add_asetrate_resample_chain`.
                // `asetrate` sets an absolute rate, so the chain must actually be
                // at `sample_rate` before one is computed from `sample_rate`. The
                // audio may still be at the source file's rate here, for the reason
                // `add_rate_normaliser` documents: without this a 44.1 kHz source in
                // a 48 kHz mix shifted by 48000/44100 too much (#1817).
                let Ok(norm_ctx) = add_rate_normaliser(
                    graph,
                    chain_end,
                    sample_rate,
                    &format!("pitch{combined_idx}"),
                ) else {
                    bail!(
                        graph,
                        format!("failed to normalise rate for pitch track={idx}")
                    );
                };
                crate::filter_inner::add_pitch_shift_chain(
                    graph,
                    norm_ctx,
                    *semitones,
                    *algo,
                    sample_rate,
                    combined_idx,
                )
            } else if let crate::FilterStep::AudioDelay { ms } = step {
                // `sample_rate` is the rate `adelay` sees, so the sample count below is
                // in the right unit. That is not obvious, because a caller that sets a
                // track's `sample_rate` to the mix rate makes the conditional
                // `aresample` above never fire, leaving `amovie` emitting the file's own rate
                // into this chain. It holds because `adelay` reads `delays` in
                // `config_input`, after format negotiation, and negotiation resolves
                // this link to the rate the sink demands: every filter between here and
                // `aformat` is rate-agnostic, so the conversion lands upstream of
                // `adelay` rather than below it.
                //
                // Measured rather than assumed, because the alternative was an explicit
                // `add_rate_normaliser` here of the kind `Speed` needs above. With a
                // 44.1 kHz source and no normaliser the input still lands within one
                // sample of `offset * 48000`, so the node would have been dead weight.
                // `Speed` is not the same case: `asetrate` takes an absolute rate at
                // construction, before negotiation has decided anything.
                //
                // The assumption is pinned by an offset precision test with a 44.1 kHz
                // source, which fails if negotiation ever stops doing this (#1915).
                crate::filter_inner::add_audio_delay_step(
                    graph,
                    chain_end,
                    *ms,
                    sample_rate,
                    combined_idx,
                )
            } else {
                // An audio step's runtime parameters, `TempoRamp`'s tempo, tick with
                // the mix's output time.
                crate::filter_inner::add_and_link_step(
                    graph,
                    chain_end,
                    step,
                    combined_idx,
                    "eff",
                    &mut animations,
                )
            };
            if let Ok(ctx) = result {
                chain_end = ctx;
            } else {
                bail!(
                    graph,
                    format!(
                        "failed to apply effect track={idx} effect={eff_idx} filter={}",
                        step.filter_name()
                    )
                );
            }
        }

        end_ctxs.push(chain_end);
    }

    let amix_filter = ff_sys::avfilter_get_by_name(c"amix".as_ptr());
    if amix_filter.is_null() {
        bail!(graph, "filter not found: amix");
    }
    let Ok(amix_args) = CString::new(format!("inputs={track_count}:normalize=0")) else {
        bail!(graph, "CString::new failed for amix args");
    };
    let mut amix_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut amix_ctx,
        amix_filter,
        c"amix".as_ptr(),
        amix_args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create amix filter code={ret}"));
    }
    for (i, &end_ctx) in end_ctxs.iter().enumerate() {
        let ret = ff_sys::avfilter_link(end_ctx, 0, amix_ctx, i as u32);
        if ret < 0 {
            bail!(graph, format!("link failed: track{i}→amix[{i}]"));
        }
    }

    let aformat_args_str = match channel_layout {
        ChannelLayout::Other(_) => format!("sample_rates={sample_rate}"),
        _ => format!(
            "sample_rates={sample_rate}:channel_layouts={}",
            channel_layout.name()
        ),
    };
    let aformat_filter = ff_sys::avfilter_get_by_name(c"aformat".as_ptr());
    if aformat_filter.is_null() {
        bail!(graph, "filter not found: aformat");
    }
    let Ok(aformat_args) = CString::new(aformat_args_str.as_str()) else {
        bail!(graph, "CString::new failed for aformat args");
    };
    let mut aformat_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut aformat_ctx,
        aformat_filter,
        c"aformat".as_ptr(),
        aformat_args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create aformat filter code={ret}"));
    }
    let ret = ff_sys::avfilter_link(amix_ctx, 0, aformat_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: amix→aformat");
    }

    let sink_filter = ff_sys::avfilter_get_by_name(c"abuffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: abuffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"asink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create abuffersink code={ret}"));
    }
    let ret = ff_sys::avfilter_link(aformat_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: aformat→abuffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        log::warn!("audio mix avfilter_graph_config failed code={ret}");
        bail!(graph, format!("avfilter_graph_config failed code={ret}"));
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_audio_graph(graph_nn, sink_nn);
    log::info!("audio mix graph built tracks={track_count} sample_rate={sample_rate}");
    Ok(FilterGraph::from_prebuilt_animated(inner, animations))
}

/// Safe entry point for [`build_video_concat_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_video_concat(
    clips: &[PathBuf],
    output_width: Option<u32>,
    output_height: Option<u32>,
) -> Result<FilterGraph, FilterError> {
    // SAFETY: see the safety argument above.
    unsafe { build_video_concat_unsafe(clips, output_width, output_height) }
}

/// # Safety
///
/// Follows the same avfilter ownership rules as
/// [`build_video_composition_unsafe`]: every pointer it creates it also owns
/// and frees, and none crosses the function boundary.
unsafe fn build_video_concat_unsafe(
    clips: &[PathBuf],
    output_width: Option<u32>,
    output_height: Option<u32>,
) -> Result<FilterGraph, FilterError> {
    use std::ffi::CString;

    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }

    let clip_count = clips.len();
    let mut end_ctxs: Vec<*mut ff_sys::AVFilterContext> = Vec::with_capacity(clip_count);

    for (idx, clip) in clips.iter().enumerate() {
        let path = clip
            .to_string_lossy()
            .replace('\\', "/")
            .replace(':', "\\:");

        let movie_filter = ff_sys::avfilter_get_by_name(c"movie".as_ptr());
        if movie_filter.is_null() {
            bail!(graph, "filter not found: movie");
        }
        let Ok(movie_name) = CString::new(format!("concat_movie{idx}")) else {
            bail!(graph, "CString::new failed for movie name");
        };
        let Ok(movie_args) = CString::new(format!("filename={path}")) else {
            bail!(graph, "CString::new failed for movie args");
        };
        let mut movie_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
        let ret = ff_sys::avfilter_graph_create_filter(
            &raw mut movie_ctx,
            movie_filter,
            movie_name.as_ptr(),
            movie_args.as_ptr(),
            std::ptr::null_mut(),
            graph,
        );
        if ret < 0 {
            bail!(
                graph,
                format!("failed to create movie filter clip={idx} code={ret}")
            );
        }
        log::debug!("video concat clip={idx} movie source path={path}");
        let mut chain_end = movie_ctx;

        if let (Some(w), Some(h)) = (output_width, output_height) {
            let scale_filter = ff_sys::avfilter_get_by_name(c"scale".as_ptr());
            if scale_filter.is_null() {
                bail!(graph, "filter not found: scale");
            }
            let Ok(sc_name) = CString::new(format!("concat_scale{idx}")) else {
                bail!(graph, "CString::new failed for scale name");
            };
            let Ok(sc_args) = CString::new(format!("{w}:{h}")) else {
                bail!(graph, "CString::new failed for scale args");
            };
            let mut sc_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut sc_ctx,
                scale_filter,
                sc_name.as_ptr(),
                sc_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create scale filter clip={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, sc_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: movie→scale clip={idx}"));
            }
            chain_end = sc_ctx;
        }

        end_ctxs.push(chain_end);
    }

    let pre_sink_ctx = if clip_count == 1 {
        end_ctxs[0]
    } else {
        let concat_filter = ff_sys::avfilter_get_by_name(c"concat".as_ptr());
        if concat_filter.is_null() {
            bail!(graph, "filter not found: concat");
        }
        let Ok(concat_args) = CString::new(format!("n={clip_count}:v=1:a=0")) else {
            bail!(graph, "CString::new failed for concat args");
        };
        let mut concat_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
        let ret = ff_sys::avfilter_graph_create_filter(
            &raw mut concat_ctx,
            concat_filter,
            c"concat".as_ptr(),
            concat_args.as_ptr(),
            std::ptr::null_mut(),
            graph,
        );
        if ret < 0 {
            bail!(graph, format!("failed to create concat filter code={ret}"));
        }
        for (i, &end_ctx) in end_ctxs.iter().enumerate() {
            let ret = ff_sys::avfilter_link(end_ctx, 0, concat_ctx, i as u32);
            if ret < 0 {
                bail!(graph, format!("link failed: clip{i}→concat[{i}]"));
            }
        }
        concat_ctx
    };

    // format=yuv420p: constrain output pixel format before sink
    let vfmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
    if vfmt_filter.is_null() {
        bail!(graph, "filter not found: format");
    }
    let mut vfmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut vfmt_ctx,
        vfmt_filter,
        c"vformat".as_ptr(),
        c"pix_fmts=yuv420p".as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create format filter code={ret}"));
    }
    let ret = ff_sys::avfilter_link(pre_sink_ctx, 0, vfmt_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: last→format");
    }
    log::debug!("video concat format filter inserted output=yuv420p");

    let sink_filter = ff_sys::avfilter_get_by_name(c"buffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: buffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"vsink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create buffersink code={ret}"));
    }
    let ret = ff_sys::avfilter_link(vfmt_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: format→buffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        log::warn!("video concat avfilter_graph_config failed code={ret}");
        bail!(graph, format!("avfilter_graph_config failed code={ret}"));
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_video_graph(graph_nn, sink_nn);
    log::info!("video concat graph built clips={clip_count}");
    Ok(FilterGraph::from_prebuilt(inner))
}

/// Safe entry point for [`build_audio_concat_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_audio_concat(
    clips: &[PathBuf],
    output_sample_rate: Option<u32>,
    output_channel_layout: Option<ChannelLayout>,
) -> Result<FilterGraph, FilterError> {
    // SAFETY: see the safety argument above.
    unsafe { build_audio_concat_unsafe(clips, output_sample_rate, output_channel_layout) }
}

/// # Safety
///
/// Follows the same avfilter ownership rules as
/// [`build_video_composition_unsafe`]: every pointer it creates it also owns
/// and frees, and none crosses the function boundary.
unsafe fn build_audio_concat_unsafe(
    clips: &[PathBuf],
    output_sample_rate: Option<u32>,
    output_channel_layout: Option<ChannelLayout>,
) -> Result<FilterGraph, FilterError> {
    use std::ffi::CString;

    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }

    let clip_count = clips.len();
    let mut end_ctxs: Vec<*mut ff_sys::AVFilterContext> = Vec::with_capacity(clip_count);

    for (idx, clip) in clips.iter().enumerate() {
        let path = clip
            .to_string_lossy()
            .replace('\\', "/")
            .replace(':', "\\:");

        let amovie_filter = ff_sys::avfilter_get_by_name(c"amovie".as_ptr());
        if amovie_filter.is_null() {
            bail!(graph, "filter not found: amovie");
        }
        let Ok(amovie_name) = CString::new(format!("aconcat_amovie{idx}")) else {
            bail!(graph, "CString::new failed for amovie name");
        };
        let Ok(amovie_args) = CString::new(format!("filename={path}")) else {
            bail!(graph, "CString::new failed for amovie args");
        };
        let mut amovie_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
        let ret = ff_sys::avfilter_graph_create_filter(
            &raw mut amovie_ctx,
            amovie_filter,
            amovie_name.as_ptr(),
            amovie_args.as_ptr(),
            std::ptr::null_mut(),
            graph,
        );
        if ret < 0 {
            bail!(
                graph,
                format!("failed to create amovie filter clip={idx} code={ret}")
            );
        }
        log::debug!("audio concat clip={idx} amovie source path={path}");
        let mut chain_end = amovie_ctx;

        if let Some(sample_rate) = output_sample_rate {
            let aresample_filter = ff_sys::avfilter_get_by_name(c"aresample".as_ptr());
            if aresample_filter.is_null() {
                bail!(graph, "filter not found: aresample");
            }
            let Ok(ar_name) = CString::new(format!("aconcat_aresample{idx}")) else {
                bail!(graph, "CString::new failed for aresample name");
            };
            let Ok(ar_args) = CString::new(format!("{sample_rate}")) else {
                bail!(graph, "CString::new failed for aresample args");
            };
            let mut ar_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut ar_ctx,
                aresample_filter,
                ar_name.as_ptr(),
                ar_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create aresample filter clip={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, ar_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: amovie→aresample clip={idx}"));
            }
            chain_end = ar_ctx;
            log::debug!("audio concat clip={idx} aresample target_rate={sample_rate}");
        }

        if let Some(layout) = output_channel_layout {
            let af_args_str = match layout {
                ChannelLayout::Other(_) => {
                    let sr = output_sample_rate.unwrap_or(48_000);
                    format!("sample_rates={sr}")
                }
                _ => format!("channel_layouts={}", layout.name()),
            };
            let aformat_filter = ff_sys::avfilter_get_by_name(c"aformat".as_ptr());
            if aformat_filter.is_null() {
                bail!(graph, "filter not found: aformat");
            }
            let Ok(af_name) = CString::new(format!("aconcat_aformat{idx}")) else {
                bail!(graph, "CString::new failed for aformat name");
            };
            let Ok(af_args) = CString::new(af_args_str.as_str()) else {
                bail!(graph, "CString::new failed for aformat args");
            };
            let mut af_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
            let ret = ff_sys::avfilter_graph_create_filter(
                &raw mut af_ctx,
                aformat_filter,
                af_name.as_ptr(),
                af_args.as_ptr(),
                std::ptr::null_mut(),
                graph,
            );
            if ret < 0 {
                bail!(
                    graph,
                    format!("failed to create aformat filter clip={idx} code={ret}")
                );
            }
            let ret = ff_sys::avfilter_link(chain_end, 0, af_ctx, 0);
            if ret < 0 {
                bail!(graph, format!("link failed: →aformat clip={idx}"));
            }
            chain_end = af_ctx;
            log::debug!("audio concat clip={idx} aformat layout={}", layout.name());
        }

        end_ctxs.push(chain_end);
    }

    let pre_sink_ctx = if clip_count == 1 {
        end_ctxs[0]
    } else {
        let concat_filter = ff_sys::avfilter_get_by_name(c"concat".as_ptr());
        if concat_filter.is_null() {
            bail!(graph, "filter not found: concat");
        }
        let Ok(concat_args) = CString::new(format!("n={clip_count}:v=0:a=1")) else {
            bail!(graph, "CString::new failed for concat args");
        };
        let mut concat_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
        let ret = ff_sys::avfilter_graph_create_filter(
            &raw mut concat_ctx,
            concat_filter,
            c"aconcat".as_ptr(),
            concat_args.as_ptr(),
            std::ptr::null_mut(),
            graph,
        );
        if ret < 0 {
            bail!(graph, format!("failed to create concat filter code={ret}"));
        }
        for (i, &end_ctx) in end_ctxs.iter().enumerate() {
            let ret = ff_sys::avfilter_link(end_ctx, 0, concat_ctx, i as u32);
            if ret < 0 {
                bail!(graph, format!("link failed: clip{i}→aconcat[{i}]"));
            }
        }
        concat_ctx
    };

    let sink_filter = ff_sys::avfilter_get_by_name(c"abuffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: abuffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"aconcat_asink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create abuffersink code={ret}"));
    }
    let ret = ff_sys::avfilter_link(pre_sink_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: last→abuffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        log::warn!("audio concat avfilter_graph_config failed code={ret}");
        bail!(graph, format!("avfilter_graph_config failed code={ret}"));
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_audio_graph(graph_nn, sink_nn);
    log::info!("audio concat graph built clips={clip_count}");
    Ok(FilterGraph::from_prebuilt(inner))
}

/// Probe a clip's duration in seconds via an owned `ff_sys::InputFormatContext`
/// (open + find stream info).  Returns `CompositionFailed` if the file cannot be
/// opened or has an unknown duration.
pub(super) fn probe_clip_duration_sec(path: &PathBuf) -> Result<f64, FilterError> {
    // The owned demux context frees itself (closing the input) on every early
    // return below and at scope end, so no manual teardown is needed.
    let mut ctx = ff_sys::InputFormatContext::open(path.as_ref()).map_err(|e| {
        FilterError::CompositionFailed {
            reason: format!(
                "failed to probe clip duration code={} path={}",
                e.code(),
                path.display()
            ),
        }
    })?;

    if let Err(e) = ctx.find_stream_info() {
        return Err(FilterError::CompositionFailed {
            reason: format!("avformat_find_stream_info failed code={}", e.code()),
        });
    }

    let duration_val = ctx.duration();

    if duration_val <= 0 {
        return Err(FilterError::CompositionFailed {
            reason: format!("clip has unknown duration path={}", path.display()),
        });
    }
    // AV_TIME_BASE = 1_000_000 microseconds per second.
    Ok(duration_val as f64 / 1_000_000.0)
}

/// Safe entry point for [`build_dissolve_join_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_dissolve_join(
    clip_a: &PathBuf,
    clip_b: &PathBuf,
    dissolve_sec: f64,
) -> Result<FilterGraph, FilterError> {
    // SAFETY: see the safety argument above.
    unsafe { build_dissolve_join_unsafe(clip_a, clip_b, dissolve_sec) }
}

/// # Safety
///
/// Follows the same avfilter ownership rules as
/// [`build_video_composition_unsafe`]: every pointer it creates it also owns
/// and frees, and none crosses the function boundary.
unsafe fn build_dissolve_join_unsafe(
    clip_a: &PathBuf,
    clip_b: &PathBuf,
    dissolve_sec: f64,
) -> Result<FilterGraph, FilterError> {
    use std::ffi::CString;

    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    if dissolve_sec == 0.0 {
        return build_video_concat(&[clip_a.clone(), clip_b.clone()], None, None);
    }

    let clip_a_dur = probe_clip_duration_sec(clip_a)?;
    let clip_b_dur = probe_clip_duration_sec(clip_b)?;

    if dissolve_sec > clip_a_dur {
        return Err(FilterError::CompositionFailed {
            reason: format!(
                "dissolve_duration ({dissolve_sec:.3}s) exceeds clip_a duration ({clip_a_dur:.3}s)"
            ),
        });
    }
    if dissolve_sec > clip_b_dur {
        return Err(FilterError::CompositionFailed {
            reason: format!(
                "dissolve_duration ({dissolve_sec:.3}s) exceeds clip_b duration ({clip_b_dur:.3}s)"
            ),
        });
    }

    // xfade offset = when the crossfade starts (measured from the beginning of
    // the first stream).
    let xfade_offset = clip_a_dur - dissolve_sec;

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }

    let movie_filter = ff_sys::avfilter_get_by_name(c"movie".as_ptr());
    if movie_filter.is_null() {
        bail!(graph, "filter not found: movie");
    }
    let path_a = clip_a.to_string_lossy();
    let Ok(movie_a_name) = CString::new("jd_movie_a") else {
        bail!(graph, "CString::new failed for movie_a name");
    };
    let Ok(movie_a_args) = CString::new(format!("filename={path_a}")) else {
        bail!(graph, "CString::new failed for movie_a args");
    };
    let mut movie_a_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut movie_a_ctx,
        movie_filter,
        movie_a_name.as_ptr(),
        movie_a_args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create movie_a filter code={ret}"));
    }
    log::debug!("dissolve join clip_a movie source path={path_a}");

    let path_b = clip_b.to_string_lossy();
    let Ok(movie_b_name) = CString::new("jd_movie_b") else {
        bail!(graph, "CString::new failed for movie_b name");
    };
    let Ok(movie_b_args) = CString::new(format!("filename={path_b}")) else {
        bail!(graph, "CString::new failed for movie_b args");
    };
    let mut movie_b_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut movie_b_ctx,
        movie_filter,
        movie_b_name.as_ptr(),
        movie_b_args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create movie_b filter code={ret}"));
    }
    log::debug!("dissolve join clip_b movie source path={path_b}");

    let xfade_filter = ff_sys::avfilter_get_by_name(c"xfade".as_ptr());
    if xfade_filter.is_null() {
        bail!(graph, "filter not found: xfade");
    }
    let xfade_args_str =
        format!("transition=dissolve:duration={dissolve_sec}:offset={xfade_offset}");
    let Ok(xfade_args) = CString::new(xfade_args_str.as_str()) else {
        bail!(graph, "CString::new failed for xfade args");
    };
    let mut xfade_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut xfade_ctx,
        xfade_filter,
        c"jd_xfade".as_ptr(),
        xfade_args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(
            graph,
            format!("failed to create xfade filter args={xfade_args_str} code={ret}")
        );
    }
    log::debug!("dissolve join xfade args={xfade_args_str}");

    let ret = ff_sys::avfilter_link(movie_a_ctx, 0, xfade_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: movie_a→xfade[0]");
    }
    let ret = ff_sys::avfilter_link(movie_b_ctx, 0, xfade_ctx, 1);
    if ret < 0 {
        bail!(graph, "link failed: movie_b→xfade[1]");
    }

    // format=yuv420p: constrain output pixel format before sink
    let vfmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
    if vfmt_filter.is_null() {
        bail!(graph, "filter not found: format");
    }
    let mut vfmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut vfmt_ctx,
        vfmt_filter,
        c"jd_vformat".as_ptr(),
        c"pix_fmts=yuv420p".as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create format filter code={ret}"));
    }
    let ret = ff_sys::avfilter_link(xfade_ctx, 0, vfmt_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: xfade→format");
    }
    log::debug!("dissolve join format filter inserted output=yuv420p");

    let sink_filter = ff_sys::avfilter_get_by_name(c"buffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: buffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"jd_vsink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(graph, format!("failed to create buffersink code={ret}"));
    }
    let ret = ff_sys::avfilter_link(vfmt_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: format→buffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        log::warn!("dissolve join avfilter_graph_config failed code={ret}");
        bail!(graph, format!("avfilter_graph_config failed code={ret}"));
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_video_graph(graph_nn, sink_nn);
    log::info!("dissolve join graph built dissolve_sec={dissolve_sec} xfade_offset={xfade_offset}");
    Ok(FilterGraph::from_prebuilt(inner))
}

/// Builds the `movie` filter args for a `lavfi` source string, escaping `\` and `:`
/// for the option parser. Shared by the export composition (`build_video_composition`)
/// and the preview [`build_lavfi_source`] so the two stay in sync.
fn lavfi_movie_args(lavfi: &str) -> String {
    let escaped = lavfi.replace('\\', "\\\\").replace(':', "\\:");
    format!("filename={escaped}:format_name=lavfi")
}

/// Safe entry point for [`build_lavfi_source_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_lavfi_source(lavfi: &str) -> Result<FilterGraph, FilterError> {
    // SAFETY: see the safety argument above.
    unsafe { build_lavfi_source_unsafe(lavfi) }
}

/// Builds a source-only graph that generates frames from a `lavfi` filtergraph
/// string: `movie=filename=<lavfi>:format_name=lavfi → format=rgba → buffersink`.
///
/// Unlike the export composition (which composites the lavfi layer onto a canvas),
/// this keeps the lavfi's **own alpha** (output `rgba`, no canvas underneath) so the
/// preview runner can overlay it on the live composite. Pulled with
/// [`FilterGraph::pull_video`]; it has no `buffersrc` input and no animation entries.
///
/// # Safety
///
/// Follows the same avfilter ownership rules as [`build_video_composition_unsafe`]: the
/// returned graph owns every context it created.
unsafe fn build_lavfi_source_unsafe(lavfi: &str) -> Result<FilterGraph, FilterError> {
    use std::ffi::CString;

    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }

    let movie_filter = ff_sys::avfilter_get_by_name(c"movie".as_ptr());
    if movie_filter.is_null() {
        bail!(graph, "filter not found: movie");
    }
    let Ok(movie_args) = CString::new(lavfi_movie_args(lavfi)) else {
        bail!(graph, "CString::new failed for lavfi movie args");
    };
    let mut movie_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut movie_ctx,
        movie_filter,
        c"lavfi_movie".as_ptr(),
        movie_args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(
            graph,
            format!("failed to create lavfi movie source code={ret}")
        );
    }

    // format=rgba (preserve the overlay's own alpha)
    let fmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
    if fmt_filter.is_null() {
        bail!(graph, "filter not found: format");
    }
    let mut fmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut fmt_ctx,
        fmt_filter,
        c"lavfi_fmt".as_ptr(),
        c"pix_fmts=rgba".as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(
            graph,
            format!("failed to create lavfi format filter code={ret}")
        );
    }
    let ret = ff_sys::avfilter_link(movie_ctx, 0, fmt_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: lavfi movie→format");
    }

    let sink_filter = ff_sys::avfilter_get_by_name(c"buffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: buffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"lavfi_sink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(
            graph,
            format!("failed to create lavfi buffersink code={ret}")
        );
    }
    let ret = ff_sys::avfilter_link(fmt_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: lavfi format→buffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        bail!(
            graph,
            format!("lavfi avfilter_graph_config failed code={ret}")
        );
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_video_graph(graph_nn, sink_nn);
    log::info!("lavfi source graph built");
    Ok(FilterGraph::from_prebuilt(inner))
}

/// A path as the `movie` filter's option parser wants to read it.
///
/// Backslashes become forward slashes and colons are escaped, so a Windows path
/// survives being spliced into `filename=<path>`.
pub(super) fn movie_filename_arg(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace(':', "\\:")
}

/// The `tpad` arguments that hold the last frame of a source for as long as it is pulled.
///
/// `stop=-1` is the infinite setting (its option carries a minimum of -1 against a default
/// of 0) and `stop_mode=clone` repeats the final frame rather than padding with a colour,
/// both read off this build's `AVOption` table rather than the documentation. For
/// an image, whose one frame is also its last, this holds the picture.
///
/// The alternative, looping the source with `movie:loop=0`, was measured to hang the
/// export for an `image2` input while working for `png_pipe`, so it is not used.
pub(super) fn still_tpad_args() -> &'static str {
    "stop=-1:stop_mode=clone"
}

/// The `setpts` expression that timestamps a frame stream at `rate`.
///
/// `N` is the frame counter and `TB` the output timebase, so `N/rate/TB` spaces frames
/// exactly one output frame apart however the source timestamped them. The rate is
/// parenthesised because it is a decimal that may itself contain a division.
pub(super) fn rate_setpts_expr(rate: &str) -> String {
    format!("expr=N/({rate})/TB")
}

/// Creates a `tpad` node that repeats `prev`'s last frame without end and links it in.
///
/// **Whether to use one is the caller's decision**, and only safe when something else
/// ends the graph: a composition with a length. Held without that, neither this node nor
/// the canvas ever ends and the export does not return (#1802).
///
/// # Safety
///
/// `graph` must be a valid `AVFilterGraph` the caller owns, and `prev` a node in it.
unsafe fn add_tpad(
    graph: *mut ff_sys::AVFilterGraph,
    tag: &str,
    prev: *mut ff_sys::AVFilterContext,
) -> Option<*mut ff_sys::AVFilterContext> {
    use std::ffi::CString;

    let filter = ff_sys::avfilter_get_by_name(c"tpad".as_ptr());
    if filter.is_null() {
        return None;
    }
    let name = CString::new(format!("tpad_{tag}")).ok()?;
    let args = CString::new(still_tpad_args()).ok()?;
    let mut ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    if ff_sys::avfilter_graph_create_filter(
        &raw mut ctx,
        filter,
        name.as_ptr(),
        args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    ) < 0
    {
        return None;
    }
    if ff_sys::avfilter_link(prev, 0, ctx, 0) < 0 {
        return None;
    }
    Some(ctx)
}

/// Creates a `setpts` node that retimestamps at `rate` and links `prev` into it.
///
/// # Safety
///
/// `graph` must be a valid `AVFilterGraph` the caller owns, and `prev` a node in it.
unsafe fn add_setpts(
    graph: *mut ff_sys::AVFilterGraph,
    tag: &str,
    prev: *mut ff_sys::AVFilterContext,
    rate: &str,
) -> Option<*mut ff_sys::AVFilterContext> {
    use std::ffi::CString;

    let filter = ff_sys::avfilter_get_by_name(c"setpts".as_ptr());
    if filter.is_null() {
        return None;
    }
    let name = CString::new(format!("setpts_{tag}")).ok()?;
    let args = CString::new(rate_setpts_expr(rate)).ok()?;
    let mut ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    if ff_sys::avfilter_graph_create_filter(
        &raw mut ctx,
        filter,
        name.as_ptr(),
        args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    ) < 0
    {
        return None;
    }
    if ff_sys::avfilter_link(prev, 0, ctx, 0) < 0 {
        return None;
    }
    Some(ctx)
}

/// Creates a `movie` source node named `movie{idx}` with `movie_args` and
/// returns it. Returns `None` on any failure; the caller owns and frees the
/// graph.
///
/// # Safety
///
/// `graph` must be a valid `AVFilterGraph` the caller owns.
unsafe fn add_movie(
    graph: *mut ff_sys::AVFilterGraph,
    idx: usize,
    movie_args: &str,
) -> Option<*mut ff_sys::AVFilterContext> {
    use std::ffi::CString;

    let movie_filter = ff_sys::avfilter_get_by_name(c"movie".as_ptr());
    if movie_filter.is_null() {
        return None;
    }
    let movie_name = CString::new(format!("movie{idx}")).ok()?;
    let args = CString::new(movie_args).ok()?;
    let mut movie_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    if ff_sys::avfilter_graph_create_filter(
        &raw mut movie_ctx,
        movie_filter,
        movie_name.as_ptr(),
        args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    ) < 0
    {
        return None;
    }
    Some(movie_ctx)
}

/// Inserts an `aresample` that brings the chain to `rate`, links it after
/// `prev_ctx`, and returns the new chain end.
///
/// `amovie` outputs at the source file's native rate while `sample_rate` is the
/// target mix rate, and the optional `aresample` earlier in the track chain only
/// fires when `track.sample_rate != sample_rate` (which the pipeline sets to the
/// target rate). So audio reaching the per-track effects may still be at the
/// file's rate.
///
/// Any step that computes an **absolute** rate, `asetrate` in the `Speed` and
/// `PitchShift` paths, must call this first: `asetrate` does not scale the rate
/// it finds, it replaces it, so a mismatch scales the result by the difference
/// (#1817).
///
/// # Safety
///
/// `graph` and `prev_ctx` must be valid pointers into the same graph.
unsafe fn add_rate_normaliser(
    graph: *mut ff_sys::AVFilterGraph,
    prev_ctx: *mut ff_sys::AVFilterContext,
    rate: u32,
    tag: &str,
) -> Result<*mut ff_sys::AVFilterContext, FilterError> {
    use std::ffi::CString;

    let filter = ff_sys::avfilter_get_by_name(c"aresample".as_ptr());
    if filter.is_null() {
        log::warn!("filter not found name=aresample (rate normaliser) tag={tag}");
        return Err(FilterError::BuildFailed);
    }
    let name = CString::new(format!("norm_sr_{tag}")).map_err(|_| FilterError::BuildFailed)?;
    let args = CString::new(format!("{rate}")).map_err(|_| FilterError::BuildFailed)?;

    let mut ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut ctx,
        filter,
        name.as_ptr(),
        args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        log::warn!("filter creation failed name=aresample rate={rate} tag={tag} code={ret}");
        return Err(FilterError::BuildFailed);
    }
    let ret = ff_sys::avfilter_link(prev_ctx, 0, ctx, 0);
    if ret < 0 {
        log::warn!("link failed name=aresample tag={tag} code={ret}");
        return Err(FilterError::BuildFailed);
    }
    Ok(ctx)
}

/// Creates a `color` source (`<color_args>`) followed by `format=rgba`, links
/// them, and returns the `format` context. `tag` disambiguates the filter
/// instance names. Returns `None` on any failure; the caller owns and frees the
/// graph.
///
/// # Safety
///
/// `graph` must be a valid `AVFilterGraph` the caller owns.
unsafe fn add_color_rgba(
    graph: *mut ff_sys::AVFilterGraph,
    tag: &str,
    color_args: &str,
) -> Option<*mut ff_sys::AVFilterContext> {
    use std::ffi::CString;

    let color_filter = ff_sys::avfilter_get_by_name(c"color".as_ptr());
    if color_filter.is_null() {
        return None;
    }
    let color_name = CString::new(format!("color_{tag}")).ok()?;
    let args = CString::new(color_args).ok()?;
    let mut color_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    if ff_sys::avfilter_graph_create_filter(
        &raw mut color_ctx,
        color_filter,
        color_name.as_ptr(),
        args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    ) < 0
    {
        return None;
    }

    let fmt_filter = ff_sys::avfilter_get_by_name(c"format".as_ptr());
    if fmt_filter.is_null() {
        return None;
    }
    let fmt_name = CString::new(format!("fmt_{tag}")).ok()?;
    let mut fmt_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    if ff_sys::avfilter_graph_create_filter(
        &raw mut fmt_ctx,
        fmt_filter,
        fmt_name.as_ptr(),
        c"pix_fmts=rgba".as_ptr(),
        std::ptr::null_mut(),
        graph,
    ) < 0
    {
        return None;
    }
    if ff_sys::avfilter_link(color_ctx, 0, fmt_ctx, 0) < 0 {
        return None;
    }
    Some(fmt_ctx)
}

/// Creates a `drawtext` node fed by `prev` and returns it. `dt_args` is the full
/// drawtext argument string; `tag` disambiguates the name. Returns `None` on
/// failure; the caller owns and frees the graph.
///
/// # Safety
///
/// `graph` and `prev` must be valid pointers owned by the same `AVFilterGraph`.
unsafe fn add_drawtext(
    graph: *mut ff_sys::AVFilterGraph,
    tag: &str,
    prev: *mut ff_sys::AVFilterContext,
    dt_args: &str,
) -> Option<*mut ff_sys::AVFilterContext> {
    use std::ffi::CString;

    let filter = ff_sys::avfilter_get_by_name(c"drawtext".as_ptr());
    if filter.is_null() {
        return None;
    }
    let name = CString::new(format!("draw_{tag}")).ok()?;
    let args = CString::new(dt_args).ok()?;
    let mut ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    if ff_sys::avfilter_graph_create_filter(
        &raw mut ctx,
        filter,
        name.as_ptr(),
        args.as_ptr(),
        std::ptr::null_mut(),
        graph,
    ) < 0
    {
        return None;
    }
    if ff_sys::avfilter_link(prev, 0, ctx, 0) < 0 {
        return None;
    }
    Some(ctx)
}

/// Safe entry point for [`build_text_source_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_text_source(
    opts: &DrawTextOptions,
    width: u32,
    height: u32,
    fps: f64,
) -> Result<FilterGraph, FilterError> {
    // SAFETY: see the safety argument above.
    unsafe { build_text_source_unsafe(opts, width, height, fps) }
}

/// Builds a source-only graph that renders a text layer onto a transparent canvas:
/// `color(c=black@0.0:s=WxH:r=fps) → format=rgba → drawtext → buffersink`.
///
/// Unlike [`build_lavfi_source`], this uses the `color` **filter** source (not the
/// `movie=…:format_name=lavfi` demuxer), so it does not depend on the lavfi
/// demuxer. The transparent base + `rgba` output make the result composite as an
/// overlay. Pulled with [`FilterGraph::pull_video`]; no `buffersrc` input.
///
/// # Safety
///
/// Follows the same avfilter ownership rules as [`build_video_composition_unsafe`]: the
/// returned graph owns every context it created.
unsafe fn build_text_source_unsafe(
    opts: &DrawTextOptions,
    width: u32,
    height: u32,
    fps: f64,
) -> Result<FilterGraph, FilterError> {
    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }

    let color_args = format!("c=black@0.0:s={width}x{height}:r={fps}");
    let Some(fmt_ctx) = add_color_rgba(graph, "text", &color_args) else {
        bail!(graph, "failed to build color/format source");
    };
    let dt_args = FilterStep::DrawText { opts: opts.clone() }.args();
    let Some(dt_ctx) = add_drawtext(graph, "text", fmt_ctx, &dt_args) else {
        bail!(graph, "failed to build drawtext node");
    };

    let sink_filter = ff_sys::avfilter_get_by_name(c"buffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: buffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"text_sink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(
            graph,
            format!("failed to create text buffersink code={ret}")
        );
    }
    let ret = ff_sys::avfilter_link(dt_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: drawtext→buffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        bail!(
            graph,
            format!("text source avfilter_graph_config failed code={ret}")
        );
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_video_graph(graph_nn, sink_nn);
    log::info!("text source graph built canvas={width}x{height}");
    Ok(FilterGraph::from_prebuilt(inner))
}

/// Safe entry point for [`build_solid_source_unsafe`].
///
/// # Safety argument
///
/// Takes no raw pointer and imposes no precondition on the caller: the
/// callee's `# Safety` section documents only its own internal ownership
/// rules, and every pointer it creates it also owns and frees. No value of
/// these argument types can cause UB, so an `unsafe` marker here would
/// communicate nothing actionable to a caller.
pub(super) fn build_solid_source(color_args: &str) -> Result<FilterGraph, FilterError> {
    // SAFETY: see the safety argument above.
    unsafe { build_solid_source_unsafe(color_args) }
}

/// Builds a source-only graph that generates a solid color layer:
/// `color(<color_args>) → format=rgba → buffersink`. `color_args` is the full
/// `color` filter argument string (`c=…:s=…:r=…`), built by the caller.
///
/// A strict subset of [`build_text_source`] (no `drawtext`). Uses the `color`
/// filter source, not the lavfi demuxer. Pulled with [`FilterGraph::pull_video`];
/// no `buffersrc` input.
///
/// # Safety
///
/// Follows the same avfilter ownership rules as [`build_video_composition_unsafe`]: the
/// returned graph owns every context it created.
unsafe fn build_solid_source_unsafe(color_args: &str) -> Result<FilterGraph, FilterError> {
    macro_rules! bail {
        ($graph:ident, $reason:expr) => {{
            let mut g = $graph;
            ff_sys::avfilter_graph_free(std::ptr::addr_of_mut!(g));
            return Err(FilterError::CompositionFailed {
                reason: format!("{}", $reason),
            });
        }};
    }

    let graph = ff_sys::avfilter_graph_alloc();
    if graph.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: "avfilter_graph_alloc failed".to_string(),
        });
    }

    let Some(fmt_ctx) = add_color_rgba(graph, "solid", color_args) else {
        bail!(graph, "failed to build color/format source");
    };

    let sink_filter = ff_sys::avfilter_get_by_name(c"buffersink".as_ptr());
    if sink_filter.is_null() {
        bail!(graph, "filter not found: buffersink");
    }
    let mut sink_ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut sink_ctx,
        sink_filter,
        c"solid_sink".as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        bail!(
            graph,
            format!("failed to create solid buffersink code={ret}")
        );
    }
    let ret = ff_sys::avfilter_link(fmt_ctx, 0, sink_ctx, 0);
    if ret < 0 {
        bail!(graph, "link failed: format→buffersink");
    }

    let ret = ff_sys::avfilter_graph_config(graph, std::ptr::null_mut());
    if ret < 0 {
        bail!(
            graph,
            format!("solid source avfilter_graph_config failed code={ret}")
        );
    }

    // SAFETY: ret >= 0 guarantees both pointers are non-null.
    let graph_nn = NonNull::new_unchecked(graph);
    let sink_nn = NonNull::new_unchecked(sink_ctx);
    let inner = FilterGraphInner::with_prebuilt_video_graph(graph_nn, sink_nn);
    log::info!("solid source graph built args={color_args}");
    Ok(FilterGraph::from_prebuilt(inner))
}

/// Creates the filter `name` (instance `inst`) with `args`, unlinked.
///
/// # Safety
///
/// `graph` must be a live graph.
unsafe fn create_filter(
    graph: *mut ff_sys::AVFilterGraph,
    name: &std::ffi::CStr,
    inst: &str,
    args: &str,
) -> Result<*mut ff_sys::AVFilterContext, FilterError> {
    use std::ffi::CString;
    let filter = ff_sys::avfilter_get_by_name(name.as_ptr());
    if filter.is_null() {
        return Err(FilterError::CompositionFailed {
            reason: format!("filter not found: {}", name.to_string_lossy()),
        });
    }
    let (Ok(inst_c), Ok(args_c)) = (CString::new(inst), CString::new(args)) else {
        return Err(FilterError::BuildFailed);
    };
    let mut ctx: *mut ff_sys::AVFilterContext = std::ptr::null_mut();
    let ret = ff_sys::avfilter_graph_create_filter(
        &raw mut ctx,
        filter,
        inst_c.as_ptr(),
        args_c.as_ptr(),
        std::ptr::null_mut(),
        graph,
    );
    if ret < 0 {
        return Err(FilterError::CompositionFailed {
            reason: format!("failed to create {inst} code={ret}"),
        });
    }
    Ok(ctx)
}

/// Links `from`'s output 0 to `to`'s input `pad`.
///
/// # Safety
///
/// Both contexts must belong to the same live graph.
unsafe fn link(
    from: *mut ff_sys::AVFilterContext,
    to: *mut ff_sys::AVFilterContext,
    pad: u32,
    what: &str,
) -> Result<(), FilterError> {
    if ff_sys::avfilter_link(from, 0, to, pad) < 0 {
        return Err(FilterError::CompositionFailed {
            reason: format!("link failed: {what}"),
        });
    }
    Ok(())
}

/// Lays `layer` at (`x`, `y`) onto a transparent canvas-sized rgba frame, for a
/// stage that needs inputs of the canvas's size: a photographic blend, a
/// composite operator other than `Over`, or a cross-fade (#1790).
///
/// `overlay` reads each frame's own size and clips what falls outside the canvas,
/// so a layer whose size is known only at run time, or one larger than the canvas,
/// is placed without its size being known here. The canvas starts at `start`
/// seconds, the layer's own start: `xfade` consumes its second input from its first
/// frame, so a canvas starting at zero would lose a layer that starts later (#2052).
/// Rgba, because in a subsampled format `overlay` snaps the position to the chroma
/// grid. The placed stream ends with the layer.
///
/// # Safety
///
/// `graph` and `layer` must be live and in the same graph.
#[allow(clippy::too_many_arguments)]
unsafe fn add_placement(
    graph: *mut ff_sys::AVFilterGraph,
    layer: *mut ff_sys::AVFilterContext,
    canvas: (u32, u32),
    fps_str: &str,
    (x, y): (&AnimatedValue<f64>, &AnimatedValue<f64>),
    start: f64,
    idx: usize,
    tag: &str,
    animations: &mut Vec<AnimationEntry>,
) -> Result<*mut ff_sys::AVFilterContext, FilterError> {
    let (cw, ch) = canvas;
    let mut base = create_filter(
        graph,
        c"color",
        &format!("place_canvas_{tag}{idx}"),
        &format!("c=black@0:s={cw}x{ch}:r={fps_str}"),
    )?;
    if start > 0.0 {
        let shift = create_filter(
            graph,
            c"setpts",
            &format!("place_start_{tag}{idx}"),
            &format!("PTS+{start:.9}/TB"),
        )?;
        link(base, shift, 0, "placement canvas→setpts")?;
        base = shift;
    }
    let base = crate::filter_inner::add_format_step(
        graph,
        base,
        "rgba",
        idx,
        &format!("place_cfmt_{tag}"),
    )?;
    let top = crate::filter_inner::add_format_step(
        graph,
        layer,
        "rgba",
        idx,
        &format!("place_lfmt_{tag}"),
    )?;
    let ov = add_placement_overlay(
        graph,
        &format!("place_{tag}{idx}"),
        (x, y),
        "eof_action=endall",
        animations,
    )?;
    link(base, ov, 0, "placement canvas→overlay")?;
    link(top, ov, 1, "layer→placement overlay")?;
    crate::filter_inner::add_format_step(graph, ov, "rgba", idx, &format!("place_out_{tag}"))
}

/// The `overlay` that lays a layer at its position on a placement canvas, the
/// position static or animated: a track moves the layer each frame (`eval=frame`,
/// and `x` / `y` sent at each tick), as on the `Normal` overlay (#1790).
///
/// # Safety
///
/// `graph` must be a live graph.
unsafe fn add_placement_overlay(
    graph: *mut ff_sys::AVFilterGraph,
    name: &str,
    (x, y): (&AnimatedValue<f64>, &AnimatedValue<f64>),
    extra: &str,
    animations: &mut Vec<AnimationEntry>,
) -> Result<*mut ff_sys::AVFilterContext, FilterError> {
    #[allow(clippy::cast_possible_truncation)]
    let at = |v: &AnimatedValue<f64>| v.value_at(Duration::ZERO).round() as i64;
    let animated = matches!(x, AnimatedValue::Track(_)) || matches!(y, AnimatedValue::Track(_));
    let eval = if animated { ":eval=frame" } else { "" };
    let sep = if extra.is_empty() { "" } else { ":" };
    let ov = create_filter(
        graph,
        c"overlay",
        name,
        &format!("x={}:y={}:format=auto{sep}{extra}{eval}", at(x), at(y)),
    )?;
    for (param, value) in [("x", x), ("y", y)] {
        if let AnimatedValue::Track(track) = value {
            animations.push(AnimationEntry {
                node_name: name.to_string(),
                param,
                track: track.clone(),
                suffix: "",
            });
        }
    }
    Ok(ov)
}

/// Links the two placed sides into `xfade_ctx` for a dip transition and returns
/// the result with its alpha replaced by a plain cross-fade of the sides' alphas, so
/// the dip colour shows only where the layers cover (#1790).
///
/// # Safety
///
/// Every context must be live and in `graph`.
unsafe fn coverage_faded(
    graph: *mut ff_sys::AVFilterGraph,
    xfade_ctx: *mut ff_sys::AVFilterContext,
    (side_a, side_b): (*mut ff_sys::AVFilterContext, *mut ff_sys::AVFilterContext),
    duration: f64,
    offset: f64,
    idx: usize,
) -> Result<*mut ff_sys::AVFilterContext, FilterError> {
    let split = |side, tag: &str| -> Result<*mut ff_sys::AVFilterContext, FilterError> {
        let sp = create_filter(graph, c"split", &format!("xdip_split_{tag}{idx}"), "2")?;
        link(side, sp, 0, "placed side→split")?;
        Ok(sp)
    };
    let (sa, sb) = (split(side_a, "a")?, split(side_b, "b")?);
    let out_link = |from, from_pad: u32, to, to_pad: u32, what: &str| {
        if ff_sys::avfilter_link(from, from_pad, to, to_pad) < 0 {
            Err(FilterError::CompositionFailed {
                reason: format!("link failed: {what}"),
            })
        } else {
            Ok(())
        }
    };
    out_link(sa, 0, xfade_ctx, 0, "A→xfade[0]")?;
    out_link(sb, 0, xfade_ctx, 1, "B→xfade[1]")?;
    let ea = create_filter(graph, c"alphaextract", &format!("xdip_alpha_a{idx}"), "")?;
    let eb = create_filter(graph, c"alphaextract", &format!("xdip_alpha_b{idx}"), "")?;
    out_link(sa, 1, ea, 0, "A→alphaextract")?;
    out_link(sb, 1, eb, 0, "B→alphaextract")?;
    let afade = create_filter(
        graph,
        c"xfade",
        &format!("xdip_fade{idx}"),
        &format!("transition=fade:duration={duration}:offset={offset}"),
    )?;
    link(ea, afade, 0, "alpha A→fade")?;
    link(eb, afade, 1, "alpha B→fade")?;
    let merge = create_filter(graph, c"alphamerge", &format!("xdip_merge{idx}"), "")?;
    link(xfade_ctx, merge, 0, "dip→alphamerge")?;
    link(afade, merge, 1, "coverage→alphamerge")?;
    Ok(merge)
}
