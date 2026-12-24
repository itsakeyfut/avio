//! Effect presets: a configured look captured from one clip and applied to others
//! (#1886).
//!
//! A preset is a copy, not a reference. Applying one appends its effects and its
//! automation to the clip, after which the clip is an ordinary clip: changing the
//! preset later changes nothing already applied, and the clip's own effects stay
//! editable. A preset is a value a host saves as its own file and shares between
//! projects; it is not stored in the project.
//!
//! Automation is on timeline time, so a preset stores its keyframes relative to the
//! start of the clip it was captured from and re-anchors them at the start of each
//! clip it is applied to. A one-second zoom stays one second on a clip of any length;
//! a keyframe past the target's end stays in its track and never plays. The tracks
//! inside a raw filter step are opaque and keep the times they were captured with.

use std::time::Duration;

use ff_filter::{AnimationTrack, Keyframe};

use crate::clip::Clip;
use crate::effect::{ClipEffect, EffectKind};
use crate::ids::EffectId;

/// A clip's effects and automation, captured to be applied elsewhere.
///
/// Built with [`EffectPreset::from_clip`] and applied with
/// [`Command::ApplyPreset`](crate::Command::ApplyPreset).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct EffectPreset {
    /// A name for the host to show.
    pub name: String,
    /// The effects, in order. Their ids are unset: a clip stamps fresh ones.
    pub effects: Vec<ClipEffect>,
    /// The clip's automation, each track's keyframes relative to the clip's start.
    pub automation: PresetAutomation,
}

/// The automation a preset carries, one optional track per animatable clip
/// property, keyframes relative to the clip's start.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct PresetAutomation {
    /// As [`Clip::volume_track`].
    pub volume: Option<AnimationTrack<f64>>,
    /// As [`Clip::pitch_track`].
    pub pitch: Option<AnimationTrack<f64>>,
    /// As [`Clip::opacity_track`].
    pub opacity: Option<AnimationTrack<f64>>,
    /// As [`Clip::x_track`].
    pub x: Option<AnimationTrack<f64>>,
    /// As [`Clip::y_track`].
    pub y: Option<AnimationTrack<f64>>,
    /// As [`Clip::scale_track`].
    pub scale: Option<AnimationTrack<f64>>,
    /// As [`Clip::rotation_track`].
    pub rotation: Option<AnimationTrack<f64>>,
}

/// One animatable property as a preset applies it: its name, the preset's track for
/// it anchored at the clip, and the clip's own track it would replace.
pub(crate) type AutomationSlot<'c> = (
    &'static str,
    Option<AnimationTrack<f64>>,
    &'c mut Option<AnimationTrack<f64>>,
);

impl EffectPreset {
    /// Captures `clip`'s effects and automation under `name`.
    #[must_use]
    pub fn from_clip(name: impl Into<String>, clip: &Clip) -> Self {
        let back =
            |t: &Option<AnimationTrack<f64>>| t.as_ref().map(|t| moved(t, clip.offset, false));
        Self {
            name: name.into(),
            effects: clip
                .effects
                .iter()
                .map(|e| {
                    let mut e = e.clone();
                    e.id = EffectId::UNSET;
                    shift_params(&mut e.kind, clip.offset, false);
                    e
                })
                .collect(),
            automation: PresetAutomation {
                volume: back(&clip.volume_track),
                pitch: back(&clip.pitch_track),
                opacity: back(&clip.opacity_track),
                x: back(&clip.x_track),
                y: back(&clip.y_track),
                scale: back(&clip.scale_track),
                rotation: back(&clip.rotation_track),
            },
        }
    }

    /// The files the preset's LUT effects read, which have to exist where it is
    /// applied. A raw filter step is opaque: what it reads is not listed, and
    /// [`load`](Self::load) refuses it. A host holding a preset it did not load
    /// checks these itself, since applying one reads no file.
    #[must_use]
    pub fn files(&self) -> Vec<&str> {
        self.effects
            .iter()
            .filter_map(|e| match &e.kind {
                EffectKind::Lut { path } if !path.is_empty() => Some(path.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The preset's effects with their parameter tracks anchored at `offset`.
    pub(crate) fn effects_at(&self, offset: Duration) -> Vec<EffectKind> {
        self.effects
            .iter()
            .map(|e| {
                let mut kind = e.kind.clone();
                shift_params(&mut kind, offset, true);
                kind
            })
            .collect()
    }

    /// Each automation track the preset carries, anchored at `offset`, beside the
    /// clip's own track for the same property and that property's name.
    pub(crate) fn automation_at<'c>(
        &self,
        clip: &'c mut Clip,
        offset: Duration,
    ) -> [AutomationSlot<'c>; 7] {
        let a = &self.automation;
        let at = |t: &Option<AnimationTrack<f64>>| t.as_ref().map(|t| moved(t, offset, true));
        [
            ("volume", at(&a.volume), &mut clip.volume_track),
            ("pitch", at(&a.pitch), &mut clip.pitch_track),
            ("opacity", at(&a.opacity), &mut clip.opacity_track),
            ("x", at(&a.x), &mut clip.x_track),
            ("y", at(&a.y), &mut clip.y_track),
            ("scale", at(&a.scale), &mut clip.scale_track),
            ("rotation", at(&a.rotation), &mut clip.rotation_track),
        ]
    }
}

#[cfg(feature = "serde")]
impl EffectPreset {
    /// Writes the preset to `path` as JSON.
    ///
    /// # Errors
    ///
    /// [`PresetError::Io`] when the file cannot be written.
    pub fn save(&self, path: impl AsRef<std::path::Path>) -> Result<(), PresetError> {
        let text = serde_json::to_string_pretty(self).map_err(|e| PresetError::Malformed {
            reason: e.to_string(),
        })?;
        std::fs::write(path, text).map_err(PresetError::Io)
    }

    /// Reads a preset from `path`, which may have come from another machine.
    ///
    /// Refused: a preset with a raw filter step ([`EffectKind::Raw`] or
    /// [`EffectKind::AudioRaw`]), whose description can make the render read any file
    /// or device; a file reference on a network share or a device path, which only
    /// checking would already reach out to; and a file that does not exist here,
    /// since applying the preset would apply only part of the look. A preset the host
    /// made or trusts may be read with [`load_trusted`](Self::load_trusted).
    ///
    /// # Errors
    ///
    /// [`PresetError::Io`] when the file cannot be read, [`PresetError::Malformed`]
    /// when it is not a preset, [`PresetError::RawStep`] for a raw filter step,
    /// [`PresetError::UnsafePath`] for a network or device path, and
    /// [`PresetError::MissingFile`] naming a file the preset needs.
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self, PresetError> {
        let preset = Self::load_trusted(path)?;
        if let Some(index) = preset
            .effects
            .iter()
            .position(|e| matches!(e.kind, EffectKind::Raw { .. } | EffectKind::AudioRaw { .. }))
        {
            return Err(PresetError::RawStep { index });
        }
        for file in preset.files() {
            if is_unsafe_path(file) {
                return Err(PresetError::UnsafePath {
                    path: file.to_string(),
                });
            }
            if !std::path::Path::new(file).exists() {
                return Err(PresetError::MissingFile {
                    path: file.to_string(),
                });
            }
        }
        Ok(preset)
    }

    /// Reads a preset from `path` without [`load`](Self::load)'s checks, for a file
    /// the host made or trusts.
    ///
    /// # Errors
    ///
    /// [`PresetError::Io`] when the file cannot be read and
    /// [`PresetError::Malformed`] when it is not a preset.
    pub fn load_trusted(path: impl AsRef<std::path::Path>) -> Result<Self, PresetError> {
        let text = std::fs::read_to_string(path).map_err(PresetError::Io)?;
        serde_json::from_str(&text).map_err(|e| PresetError::Malformed {
            reason: e.to_string(),
        })
    }
}

/// Why a preset could not be saved or loaded.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PresetError {
    /// The file could not be read or written.
    #[error("preset file i/o failed: {0}")]
    Io(#[source] std::io::Error),
    /// The file is not a preset.
    #[error("not a preset: {reason}")]
    Malformed {
        /// What did not parse.
        reason: String,
    },
    /// The effect at `index` is a raw filter step, which can read any file or device
    /// its description names, so a preset from elsewhere is not run.
    #[error(
        "effect {index} of the preset is a raw filter step; load it with load_trusted if it is trusted"
    )]
    RawStep {
        /// Position of the effect in the preset.
        index: usize,
    },
    /// An effect names a path a shared preset may not: on a network share or a
    /// device, which checking for it would already reach out to, or with a quote or
    /// a control character, which the filter reads differently.
    #[error("the preset names {path}, a path a shared preset may not use")]
    UnsafePath {
        /// The path as the preset gives it.
        path: String,
    },
    /// An effect reads a file that does not exist here.
    #[error("the preset needs {path}, which does not exist here")]
    MissingFile {
        /// The missing file.
        path: String,
    },
}

/// Whether `path` is one a shared preset must not name: one with a quote, a control
/// character or leading or trailing space, which the filter's option parser reads
/// differently from the path checked here, or one a Windows host would reach out
/// for (see [`is_windows_remote`]).
#[cfg(feature = "serde")]
fn is_unsafe_path(path: &str) -> bool {
    path.trim() != path
        || path.chars().any(|c| c == '\'' || c.is_control())
        || is_windows_remote(path)
}

/// On Windows, anything but a drive-qualified or relative path. That refuses
/// network shares and device namespaces however they are spelled (`\\host\share`,
/// `//host/share`, mixed separators, `\\?\UNC\`, `\\.\`, `\??\`), and a rooted
/// path with no drive, which Windows can read as one.
#[cfg(all(feature = "serde", windows))]
fn is_windows_remote(path: &str) -> bool {
    use std::path::{Component, Prefix};
    let normal = path.replace('/', "\\");
    if normal.starts_with("\\\\") || normal.starts_with("\\??\\") {
        return true;
    }
    match std::path::Path::new(&normal).components().next() {
        Some(Component::Prefix(p)) => !matches!(p.kind(), Prefix::Disk(_)),
        Some(Component::RootDir) => true,
        _ => false,
    }
}

/// No platform but Windows reads a path as a network share.
#[cfg(all(feature = "serde", not(windows)))]
fn is_windows_remote(_path: &str) -> bool {
    false
}

/// `track` with every keyframe moved by `by`, later when `later`, else earlier.
///
/// Moving earlier cuts the track at `by`: what came before it is replaced by one
/// keyframe at zero holding the value the curve has at `by`, with the easing of the
/// segment that crosses it, so the clip's start sees what it saw. That is exact for
/// a linear or held segment and close for an eased one. Keyframes before a clip's
/// start are ordinary: a split or a move leaves them there.
pub(crate) fn moved(track: &AnimationTrack<f64>, by: Duration, later: bool) -> AnimationTrack<f64> {
    let keyframes = track.keyframes();
    if later {
        return keyframes.iter().fold(AnimationTrack::new(), |t, kf| {
            t.push(Keyframe::new(
                kf.timestamp.saturating_add(by),
                kf.value,
                kf.easing.clone(),
            ))
        });
    }
    let mut out = AnimationTrack::new();
    if let Some(crossing) = keyframes.iter().rev().find(|kf| kf.timestamp < by) {
        out = out.push(Keyframe::new(
            Duration::ZERO,
            track.value_at(by),
            crossing.easing.clone(),
        ));
    }
    keyframes
        .iter()
        .filter(|kf| kf.timestamp >= by)
        .fold(out, |t, kf| {
            t.push(Keyframe::new(
                kf.timestamp.saturating_sub(by),
                kf.value,
                kf.easing.clone(),
            ))
        })
}

/// Moves every animated parameter of `kind` by `by`, as [`moved`] does.
fn shift_params(kind: &mut EffectKind, by: Duration, later: bool) {
    for param in kind.params_mut() {
        if let crate::effect::Param::Animated(track) = param {
            *track = moved(track, by, later);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::Param;
    use crate::{Command, EditError, Editor, Timeline, apply};
    use ff_filter::Easing;

    fn secs(v: f64) -> Duration {
        Duration::from_secs_f64(v)
    }

    fn fade() -> AnimationTrack<f64> {
        AnimationTrack::new()
            .push(Keyframe::new(secs(2.0), 0.0, Easing::Linear))
            .push(Keyframe::new(secs(3.0), 1.0, Easing::Linear))
    }

    fn times(track: &AnimationTrack<f64>) -> Vec<Duration> {
        track.keyframes().iter().map(|k| k.timestamp).collect()
    }

    /// A captured clip at 2 s with a one-second fade and an animated blur, and a
    /// timeline whose clip at 5 s is four seconds long to apply it to.
    fn fixture() -> (EffectPreset, Timeline, crate::ClipId) {
        let mut source = Clip::new("a.mp4")
            .trim(Duration::ZERO, secs(2.0))
            .offset(secs(2.0))
            .with_opacity_track(fade());
        source.effects.push(ClipEffect::new(EffectKind::Blur {
            radius: Param::Animated(fade()),
        }));
        let preset = EffectPreset::from_clip("fade in", &source);
        let t = Timeline::builder()
            .canvas(64, 64)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("b.mp4")
                    .trim(Duration::ZERO, secs(4.0))
                    .offset(secs(5.0)),
            ])
            .build()
            .unwrap();
        let clip = t.video_tracks()[0].clips[0].id;
        (preset, t, clip)
    }

    fn apply_to(clip: crate::ClipId, preset: &EffectPreset) -> Command {
        Command::ApplyPreset {
            clip,
            preset: Box::new(preset.clone()),
        }
    }

    #[test]
    fn keyframes_should_keep_their_distance_from_the_clips_start() {
        // Captured at 2 s and 3 s on a clip starting at 2 s; applied to a four-second
        // clip at 5 s, they land at 5 s and 6 s. Mutation: stretching them to the
        // clip's length puts the second at 9 s; not re-anchoring leaves them at 2 s.
        let (preset, t, clip) = fixture();
        assert_eq!(
            times(preset.automation.opacity.as_ref().unwrap()),
            [secs(0.0), secs(1.0)]
        );
        let out = apply(&t, &apply_to(clip, &preset)).unwrap();
        let c = &out.video_tracks()[0].clips[0];
        assert_eq!(
            times(c.opacity_track.as_ref().unwrap()),
            [secs(5.0), secs(6.0)]
        );
        let EffectKind::Blur {
            radius: Param::Animated(radius),
        } = &c.effects[0].kind
        else {
            panic!("the blur is applied: {:?}", c.effects);
        };
        assert_eq!(
            times(radius),
            [secs(5.0), secs(6.0)],
            "effect keyframes move too"
        );
    }

    #[test]
    fn a_preset_should_append_after_the_clips_own_effects_with_fresh_ids() {
        let (preset, t, clip) = fixture();
        let t = apply(
            &t,
            &Command::AddEffect {
                clip,
                kind: EffectKind::Blur {
                    radius: Param::Const(1.0),
                },
            },
        )
        .unwrap();
        let out = apply(&t, &apply_to(clip, &preset)).unwrap();
        let effects = &out.video_tracks()[0].clips[0].effects;
        assert_eq!(effects.len(), 2);
        assert!(matches!(
            effects[0].kind,
            EffectKind::Blur {
                radius: Param::Const(_)
            }
        ));
        assert_ne!(effects[0].id, effects[1].id);
        assert_ne!(effects[1].id, EffectId::UNSET);
    }

    #[test]
    fn a_preset_should_be_refused_where_the_clip_already_animates_the_property() {
        // Mutation: replacing the clip's own track loses its keyframes silently.
        let (preset, t, clip) = fixture();
        let mut own = t.video_tracks()[0].clips[0].clone();
        own.opacity_track = Some(fade());
        let t = apply(
            &t,
            &Command::SetClip {
                clip,
                value: Box::new(own),
            },
        )
        .unwrap();
        assert_eq!(
            apply(&t, &apply_to(clip, &preset)).err(),
            Some(EditError::PresetTrackConflict {
                clip,
                property: "opacity"
            })
        );
    }

    #[test]
    fn a_preset_over_a_selection_should_undo_in_one_step() {
        let (preset, _, _) = fixture();
        let t = Timeline::builder()
            .canvas(64, 64)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, secs(1.0)),
                Clip::new("b.mp4")
                    .trim(Duration::ZERO, secs(1.0))
                    .offset(secs(1.0)),
            ])
            .build()
            .unwrap();
        let ids: Vec<_> = t.video_tracks()[0].clips.iter().map(|c| c.id).collect();
        let mut editor = Editor::new(t);
        editor
            .apply(&Command::Batch(
                ids.iter().map(|&c| apply_to(c, &preset)).collect(),
            ))
            .unwrap();
        assert!(
            editor.current().video_tracks()[0]
                .clips
                .iter()
                .all(|c| c.effects.len() == 1)
        );
        editor.undo();
        assert!(
            editor.current().video_tracks()[0]
                .clips
                .iter()
                .all(|c| c.effects.is_empty() && c.opacity_track.is_none())
        );
    }

    #[test]
    fn changing_a_preset_should_not_change_a_clip_it_was_applied_to() {
        // The copy semantics, pinned rather than assumed.
        let (mut preset, t, clip) = fixture();
        let out = apply(&t, &apply_to(clip, &preset)).unwrap();
        preset.effects.clear();
        preset.automation.opacity = None;
        let c = &out.video_tracks()[0].clips[0];
        assert_eq!(c.effects.len(), 1);
        assert!(c.opacity_track.is_some());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_preset_should_round_trip_through_a_file_and_refuse_a_missing_lut() {
        let dir = std::env::temp_dir();
        let path = dir.join("avio_preset_round_trip.json");
        let (preset, _, _) = fixture();
        preset.save(&path).unwrap();
        let loaded = EffectPreset::load(&path).unwrap();
        assert_eq!(loaded.name, "fade in");
        assert_eq!(
            times(loaded.automation.opacity.as_ref().unwrap()),
            [secs(0.0), secs(1.0)]
        );
        let mut with_lut = preset.clone();
        with_lut.effects.push(ClipEffect::new(EffectKind::Lut {
            path: dir.join("avio_preset_absent.cube").display().to_string(),
        }));
        with_lut.save(&path).unwrap();
        // Mutation: no check loads a preset that can apply only part of itself.
        assert!(matches!(
            EffectPreset::load(&path),
            Err(PresetError::MissingFile { .. })
        ));
        // A network or device path is refused before anything touches it, however
        // it is spelled, and so is a quote the filter would read differently.
        let mut refused = vec!["look'.cube", " //host/share/look.cube", "look.cube "];
        if cfg!(windows) {
            refused.extend([
                r"\\host\share\look.cube",
                "//host/share/look.cube",
                r"/\host\share\look.cube",
                r"\/host/share/look.cube",
                r"\\?\UNC\host\share\look.cube",
                r"\??\UNC\host\share\look.cube",
                r"\\.\device",
                r"\rooted\look.cube",
            ]);
        }
        for bad in refused {
            let mut remote = preset.clone();
            remote.effects.push(ClipEffect::new(EffectKind::Lut {
                path: bad.to_string(),
            }));
            remote.save(&path).unwrap();
            assert!(
                matches!(
                    EffectPreset::load(&path),
                    Err(PresetError::UnsafePath { .. })
                ),
                "{bad}"
            );
        }
        // A raw filter step is refused unless the host trusts the file.
        let mut raw = preset.clone();
        raw.effects.push(ClipEffect::new(EffectKind::Raw {
            step: ff_filter::FilterStep::Raw {
                filter: "movie".to_string(),
                args: "filename=elsewhere.mp4".to_string(),
            },
        }));
        raw.save(&path).unwrap();
        assert!(matches!(
            EffectPreset::load(&path),
            Err(PresetError::RawStep { index: 1 })
        ));
        assert!(EffectPreset::load_trusted(&path).is_ok());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn capturing_a_split_clip_should_keep_the_value_at_each_instant() {
        // A split leaves the whole ramp on the right half, whose start is mid-ramp.
        // Mutation: folding the keyframes before the start onto zero keeps only the
        // last of them and changes every value after it.
        let ramp = AnimationTrack::new()
            .push(Keyframe::new(secs(0.0), 0.0, Easing::Linear))
            .push(Keyframe::new(secs(2.0), 0.2, Easing::Linear))
            .push(Keyframe::new(secs(10.0), 1.0, Easing::Linear));
        let clip = Clip::new("a.mp4")
            .trim(Duration::ZERO, secs(4.0))
            .offset(secs(5.0))
            .with_opacity_track(ramp.clone());
        let preset = EffectPreset::from_clip("ramp", &clip);
        let captured = preset.automation.opacity.as_ref().unwrap();
        for d in [0.0, 1.0, 2.0, 4.0] {
            let (want, got) = (ramp.value_at(secs(5.0 + d)), captured.value_at(secs(d)));
            assert!(
                (want - got).abs() < 1e-9,
                "+{d} s: clip {want}, preset {got}"
            );
        }
    }

    #[test]
    fn a_batch_should_give_every_effect_its_own_id_and_carry_each_track() {
        // Mutation: not advancing the id counter gives two clips' effects one id;
        // dropping a property from the slots, or the enabled flag, loses it.
        let mut source = Clip::new("a.mp4").trim(Duration::ZERO, secs(2.0));
        for track in [
            &mut source.volume_track,
            &mut source.pitch_track,
            &mut source.opacity_track,
            &mut source.x_track,
            &mut source.y_track,
            &mut source.scale_track,
            &mut source.rotation_track,
        ] {
            *track = Some(fade());
        }
        let mut off = ClipEffect::new(EffectKind::Blur {
            radius: Param::Const(2.0),
        });
        off.enabled = false;
        source.effects = vec![
            ClipEffect::new(EffectKind::Blur {
                radius: Param::Const(1.0),
            }),
            off,
        ];
        let preset = EffectPreset::from_clip("all", &source);
        let t = Timeline::builder()
            .canvas(64, 64)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("b.mp4").trim(Duration::ZERO, secs(1.0)),
                Clip::new("c.mp4")
                    .trim(Duration::ZERO, secs(1.0))
                    .offset(secs(1.0)),
            ])
            .build()
            .unwrap();
        let ids: Vec<_> = t.video_tracks()[0].clips.iter().map(|c| c.id).collect();
        let out = apply(
            &t,
            &Command::Batch(ids.iter().map(|&c| apply_to(c, &preset)).collect()),
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        let mut seen: Vec<_> = clips
            .iter()
            .flat_map(|c| c.effects.iter().map(|e| e.id))
            .collect();
        seen.sort_by_key(|id| format!("{id:?}"));
        seen.dedup();
        assert_eq!(seen.len(), 4, "four effects, four ids");
        for c in clips {
            assert_eq!(
                c.effects.iter().map(|e| e.enabled).collect::<Vec<_>>(),
                [true, false]
            );
            for track in [
                &c.volume_track,
                &c.pitch_track,
                &c.opacity_track,
                &c.x_track,
                &c.y_track,
                &c.scale_track,
                &c.rotation_track,
            ] {
                assert!(track.is_some(), "every property travels");
            }
        }
    }
}
