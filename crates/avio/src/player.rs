//! Timeline-facing real-time preview entry point.
//!
//! [`TimelinePlayer`] is the engine-level bridge from the editing model to the
//! primitive preview runner: it derives a [`Scene`](ff_preview::Scene) from a
//! [`Timeline`] and hands it to [`ff_preview::ScenePlayer`], which owns the
//! decode pipelines and audio mixer. The runner itself
//! ([`SceneRunner`](ff_preview::SceneRunner)) stays in `ff-preview` as a
//! model-agnostic `Scene` consumer.

use ff_preview::{OutputChannels, PlayerHandle, PreviewError, ScenePlayer, SceneRunner};

use crate::timeline::Timeline;

/// Thin builder for a ([`SceneRunner`], [`PlayerHandle`]) pair backed by a
/// [`Timeline`].
///
/// # Example
///
/// ```ignore
/// use avio::{Timeline, Clip, TimelinePlayer};
/// use ff_preview::RgbaSink;
/// use std::time::Duration;
///
/// let timeline = Timeline::builder()
///     .canvas(1920, 1080)
///     .frame_rate(30.into())
///     .video_track(vec![
///         Clip::new("intro.mp4").trim(Duration::ZERO, Duration::from_secs(5)),
///     ])
///     .build()?;
///
/// let (mut runner, handle) = TimelinePlayer::open(&timeline)?;
/// runner.set_sink(Box::new(RgbaSink::new()));
/// std::thread::spawn(move || { let _ = runner.run(); });
/// handle.play();
/// ```
pub struct TimelinePlayer;

impl TimelinePlayer {
    /// Open `timeline` for real-time preview playback.
    ///
    /// Derives a [`Scene`](ff_preview::Scene) from the timeline via
    /// [`Timeline::to_scene`] and opens it with
    /// [`ScenePlayer::open`](ff_preview::ScenePlayer::open), which probes each
    /// clip's source, opens a decode buffer per V1 clip, and builds the audio
    /// mixer.
    ///
    /// With the `gpu` feature, the runner composites on the GPU by default when an
    /// adapter is available, falling back to the CPU compositor automatically when
    /// it is not (or per frame on unsupported content / a GPU error). Use
    /// [`open_forcing_cpu`](Self::open_forcing_cpu) to keep the CPU path even when a
    /// GPU is present.
    ///
    /// # Errors
    ///
    /// Returns [`PreviewError`] when the scene has no video tracks, a source file
    /// cannot be opened, or a clip cannot be probed. Returns
    /// [`PreviewError::NeedsGpuCompositor`] when no GPU compositor could be attached
    /// and a clip uses a composite operator the CPU compositor refuses
    /// (`In`/`Out`/`Atop`/`Xor`, #1753): without it the runner would show the base
    /// frame with that layer silently missing. Returns [`PreviewError::Unsupported`]
    /// when the timeline sets a [`background`](crate::TimelineBuilder::background),
    /// which the preview does not render yet and would otherwise show as black.
    pub fn open(timeline: &Timeline) -> Result<(SceneRunner, PlayerHandle), PreviewError> {
        Self::open_inner(timeline, false, (48_000, OutputChannels::Stereo))
    }

    /// As [`open`](Self::open), with the sound delivered at `sample_rate` in
    /// `channels`, which is what the host's audio device asks for (#1917). The
    /// handle's [`pop_audio_samples`](PlayerHandle::pop_audio_samples) then yields
    /// that format, and real-time playback follows the samples the host pulls.
    ///
    /// # Errors
    ///
    /// Same as [`open`](Self::open).
    pub fn open_with_audio(
        timeline: &Timeline,
        sample_rate: u32,
        channels: OutputChannels,
    ) -> Result<(SceneRunner, PlayerHandle), PreviewError> {
        Self::open_inner(timeline, false, (sample_rate, channels))
    }

    /// Open `timeline` forcing the CPU compositor even when a GPU adapter is
    /// available (deterministic playback / testing).
    ///
    /// # Errors
    ///
    /// Same as [`open`](Self::open).
    pub fn open_forcing_cpu(
        timeline: &Timeline,
    ) -> Result<(SceneRunner, PlayerHandle), PreviewError> {
        Self::open_inner(timeline, true, (48_000, OutputChannels::Stereo))
    }

    fn open_inner(
        timeline: &Timeline,
        force_cpu: bool,
        (sample_rate, channels): (u32, OutputChannels),
    ) -> Result<(SceneRunner, PlayerHandle), PreviewError> {
        // Neither preview compositor is given the colour yet, so both would show
        // black where the export shows the background.
        if let Some(c) = timeline.background() {
            return Err(PreviewError::Unsupported {
                reason: format!(
                    "a background colour (rgb({}, {}, {})); the export renders it",
                    c.r, c.g, c.b
                ),
            });
        }
        // The preview converts a source's gamut as the export does, from its tags or
        // its override (#2015). The conversion is a raw filter step, which the GPU
        // compositor does not map, so such a layer takes the CPU path.
        let timeline = &crate::timeline::with_resolved_gamut(timeline);
        let (mut runner, handle) =
            ScenePlayer::open_with_audio(&timeline.to_scene(), sample_rate, channels)?;
        let gpu_attached = Self::attach_gpu_compositor(&mut runner, force_cpu);
        if !gpu_attached && let Some(reason) = cpu_compositor_refusal(timeline) {
            return Err(PreviewError::NeedsGpuCompositor { reason });
        }
        Ok((runner, handle))
    }

    /// Attaches the GPU compositor when the `gpu` feature is built, an adapter is
    /// available, and CPU is not forced, returning whether it did. A no-op returning
    /// `false` otherwise (the runner uses its built-in CPU compositor).
    #[cfg(feature = "gpu")]
    fn attach_gpu_compositor(runner: &mut SceneRunner, force_cpu: bool) -> bool {
        if force_cpu {
            log::info!("preview compositor path=cpu reason=forced");
            return false;
        }
        match crate::gpu_preview::GpuPreviewCompositor::new() {
            Some(gpu) => {
                runner.set_gpu_compositor(Box::new(gpu));
                true
            }
            None => false,
        }
    }

    #[cfg(not(feature = "gpu"))]
    fn attach_gpu_compositor(_runner: &mut SceneRunner, _force_cpu: bool) -> bool {
        false
    }
}

/// Why the CPU compositor would refuse `timeline`, if it would.
///
/// The filter path refuses `In`/`Out`/`Atop`/`Xor` when its graph is built (#1753),
/// and the runner then shows the base frame with that layer missing. So a
/// timeline that needs one of them is refused here, before any decoding starts,
/// whenever no GPU compositor is attached. Checked on the model rather than the
/// derived scene so the message can name the track and clip, but with the same
/// track-activity rule the derivation applies: a disabled, muted or solo-shadowed
/// track contributes no layer, so an operator there is never built and must not
/// refuse the timeline. Every active layer counts, the base included: the CPU
/// compositor used to ignore the base layer's operator while the GPU applies it
/// against an empty backdrop, which is its own silent divergence.
fn cpu_compositor_refusal(timeline: &Timeline) -> Option<String> {
    let any_solo = timeline.video_tracks().iter().any(|t| t.solo);
    timeline
        .video_tracks()
        .iter()
        .enumerate()
        .filter(|(_, track)| track.is_active(any_solo))
        .find_map(|(t, track)| {
            track.clips.iter().enumerate().find_map(|(c, clip)| {
                // A disabled clip is composited with `Over` (#1878).
                (clip.enabled && !clip.composite_op.is_filter_path_supported()).then(|| {
                    format!(
                        "video track {t} clip {c} uses composite operator {:?}, which the \
                         CPU compositor does not implement (#1784)",
                        clip.composite_op
                    )
                })
            })
        })
}
