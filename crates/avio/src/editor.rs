//! Undo/redo history over the immutable [`Timeline`] document.
//!
//! An [`Editor`] holds a linear history of `Timeline` versions and a cursor into
//! it. [`Editor::apply`] runs a [`Command`] (via the pure
//! [`apply`](crate::apply)) and pushes the resulting version;
//! [`Editor::undo`] / [`Editor::redo`] move the cursor. This is the stateful
//! Do/Undo/Redo layer on top of the value-based edit API; the model itself stays
//! immutable.
//!
//! History is stored as full snapshots — one `Timeline` clone per edit. This is
//! simple and correct but grows with the number of edits; structural-sharing /
//! diff-based history is a later optimisation (#1352).
//!
//! The id counters live here, outside the snapshotted `Timeline`, as a session
//! high-water mark: an `undo` restores an older snapshot (and its older
//! counters), so seating the high-water before each edit keeps a later
//! `AddClip` / `AddTrack` / `AddMarker` / `GroupClips` / `AddEffect` from
//! re-minting an id a discarded branch already used.
//! This is what makes the "never reused" guarantee of ADR-0001
//! (`docs/adr/0001-clip-and-track-identity.md`) hold across undo.
//!
//! All five counters travel together as one [`IdHighWater`], because when they
//! were five fields mirrored by hand the marker and group ones were left out
//! (#1815) and the guarantee silently held for three id kinds out of five.
//!
//! A step can carry a label, so a host can name it in its undo menu ("Undo Delete
//! silences"). The label is set where the step is created
//! ([`Editor::apply_labeled`], [`Editor::commit_group_labeled`]) and read back with
//! [`Editor::undo_label`] / [`Editor::redo_label`]. It belongs to the history step,
//! not to the [`Command`], because only the history has steps
//! (`docs/adr/0027-a-history-label-belongs-to-the-editor-step.md`, #1885).

use crate::edit::{Command, EditError};
use crate::timeline::Timeline;

/// A stateful editing session: an undo/redo history of [`Timeline`] versions.
///
/// The version at the internal cursor is the current one. [`apply`](Self::apply)
/// discards any redo tail and pushes a new version; [`undo`](Self::undo) /
/// [`redo`](Self::redo) move the cursor without dropping versions.
///
/// For a real host: [`amend`](Self::amend) / [`replace_current`](Self::replace_current)
/// update the current version in place **without** adding an undo step, and
/// [`begin_group`](Self::begin_group) … [`commit_group`](Self::commit_group)
/// coalesce a gesture's many edits into a single undo step.
#[derive(Debug)]
pub struct Editor {
    /// Version history; `history[cursor]` is current. Always non-empty.
    history: Vec<Step>,
    /// Index of the current version within `history`.
    cursor: usize,
    /// Session high-water for the next id of each kind, never rewound by `undo`.
    /// See the module docs.
    ids: IdHighWater,
    /// An in-progress coalesced gesture, or `None`. See [`Editor::begin_group`].
    group: Option<Group>,
}

/// One version in the history, and the label of the edit that produced it.
#[derive(Debug)]
struct Step {
    timeline: Timeline,
    /// What the host called the edit that made this version, if it named it. The
    /// first step (the session's starting version) has none.
    label: Option<String>,
}

/// The next value each of the document's id counters will hand out.
///
/// One value carrying all of them rather than a field per kind, because that shape
/// is what caused #1815: the counters were mirrored by hand at three sites and two
/// of the five were missed, so `MarkerId` and `GroupId` were re-minted after an
/// undo while the other three were not. A new id kind is one field here and three
/// lines that already exist.
#[derive(Debug, Clone, Copy)]
struct IdHighWater {
    clip: u64,
    track: u64,
    marker: u64,
    group: u64,
    effect: u64,
}

impl IdHighWater {
    /// Reads `timeline`'s counters as the session's starting high-water.
    fn of(timeline: &Timeline) -> Self {
        Self {
            clip: timeline.next_clip_id,
            track: timeline.next_track_id,
            marker: timeline.next_marker_id,
            group: timeline.next_group_id,
            effect: timeline.next_effect_id,
        }
    }

    /// Writes the high-water into `timeline`, so the next mint continues from the
    /// session's counter rather than from the snapshot's older one.
    fn seat(self, timeline: &mut Timeline) {
        timeline.next_clip_id = self.clip;
        timeline.next_track_id = self.track;
        timeline.next_marker_id = self.marker;
        timeline.next_group_id = self.group;
        timeline.next_effect_id = self.effect;
    }

    /// Raises each counter to cover `timeline`'s, never rewinding.
    ///
    /// `max` rather than assignment so that monotonicity holds by construction: a
    /// caller seating an externally built timeline cannot lower the session's
    /// high-water, and harvesting the result of an edit cannot either.
    fn raise(&mut self, timeline: &Timeline) {
        self.clip = self.clip.max(timeline.next_clip_id);
        self.track = self.track.max(timeline.next_track_id);
        self.marker = self.marker.max(timeline.next_marker_id);
        self.group = self.group.max(timeline.next_group_id);
        self.effect = self.effect.max(timeline.next_effect_id);
    }
}

/// An in-progress coalesced gesture: edits fold into `working` until commit.
#[derive(Debug)]
struct Group {
    /// The evolving version, seeded from the current version at `begin_group`.
    working: Timeline,
    /// Whether any edit changed `working` (so `commit_group` knows to push a step).
    dirty: bool,
}

impl Editor {
    /// Starts an editing session at `initial`.
    ///
    /// This also seats an externally built or mutated [`Timeline`] as the current
    /// version: the session's id high-water starts from `initial`'s counters.
    #[must_use]
    pub fn new(initial: Timeline) -> Self {
        let ids = IdHighWater::of(&initial);
        Self {
            history: vec![Step {
                timeline: initial,
                label: None,
            }],
            cursor: 0,
            ids,
            group: None,
        }
    }

    /// The current [`Timeline`] version. While a group is active this is the
    /// gesture's in-progress version.
    #[must_use]
    pub fn current(&self) -> &Timeline {
        match &self.group {
            Some(g) => &g.working,
            None => &self.history[self.cursor].timeline,
        }
    }

    /// Discards any redo tail and pushes `timeline` as the new current step.
    fn push(&mut self, timeline: Timeline, label: Option<String>) {
        self.history.truncate(self.cursor + 1);
        self.history.push(Step { timeline, label });
        self.cursor += 1;
    }

    /// Applies `command` to the current version, seating the session id high-water
    /// first (so an edit after `undo` never re-mints a discarded id) and raising
    /// it from the result. Returns the new version. Does not touch history.
    fn edit_current(&mut self, command: &Command) -> Result<Timeline, EditError> {
        let mut seed = self.current().clone();
        self.ids.seat(&mut seed);
        let next = crate::edit::apply(&seed, command)?;
        self.ids.raise(&next);
        Ok(next)
    }

    /// Applies `command` and makes the result current.
    ///
    /// Outside a group this pushes a new undo step (discarding any redo tail);
    /// inside a group it folds into the gesture's in-progress version instead. On
    /// an invalid edit nothing changes.
    ///
    /// # Errors
    ///
    /// Returns the [`EditError`] from [`apply`](crate::apply) when the command
    /// cannot be applied; no state is modified in that case.
    pub fn apply(&mut self, command: &Command) -> Result<&Timeline, EditError> {
        self.apply_with(command, None)
    }

    /// [`apply`](Self::apply), with `label` naming the undo step it pushes, so a host
    /// can show it through [`undo_label`](Self::undo_label) /
    /// [`redo_label`](Self::redo_label).
    ///
    /// Inside a group the edit folds into the gesture like any other and the label
    /// is not kept: the group is the step, so name it with
    /// [`commit_group_labeled`](Self::commit_group_labeled) instead.
    ///
    /// # Errors
    ///
    /// Returns the [`EditError`] from [`apply`](crate::apply) when the command
    /// cannot be applied; no state is modified in that case.
    pub fn apply_labeled(
        &mut self,
        command: &Command,
        label: impl Into<String>,
    ) -> Result<&Timeline, EditError> {
        self.apply_with(command, Some(label.into()))
    }

    fn apply_with(
        &mut self,
        command: &Command,
        label: Option<String>,
    ) -> Result<&Timeline, EditError> {
        // Compute the new version first: if this fails, `?` returns before any
        // state mutation, so a rejected edit never disturbs the history or group.
        let next = self.edit_current(command)?;
        if let Some(g) = &mut self.group {
            g.working = next;
            g.dirty = true;
        } else {
            self.push(next, label);
        }
        Ok(self.current())
    }

    /// Applies `command` to the current version **in place**, without adding an
    /// undo step (for live drags / in-place refinement of the current version).
    ///
    /// # Errors
    ///
    /// Returns the [`EditError`] from [`apply`](crate::apply); nothing changes then.
    pub fn amend(&mut self, command: &Command) -> Result<&Timeline, EditError> {
        let next = self.edit_current(command)?;
        self.replace_current(next);
        Ok(self.current())
    }

    /// Seats `timeline` as the current version **in place**, without adding an undo
    /// step. Outside a group this replaces the current version and drops the redo
    /// tail; inside a group it replaces the gesture's in-progress version. The id
    /// high-water is raised to cover `timeline` (never rewound). The current step
    /// keeps its label, since it is still the same step.
    pub fn replace_current(&mut self, timeline: Timeline) {
        self.ids.raise(&timeline);
        if let Some(g) = &mut self.group {
            g.working = timeline;
            g.dirty = true;
        } else {
            self.history.truncate(self.cursor + 1);
            self.history[self.cursor].timeline = timeline;
        }
    }

    /// Begins coalescing subsequent edits into a single undo step.
    ///
    /// Until [`commit_group`](Self::commit_group) or [`cancel_group`](Self::cancel_group),
    /// [`apply`](Self::apply) folds into the gesture's in-progress version instead
    /// of pushing steps, and [`undo`](Self::undo) / [`redo`](Self::redo) are
    /// disabled. Groups do not nest: calling this while a group is active is a
    /// no-op.
    pub fn begin_group(&mut self) {
        if self.group.is_none() {
            self.group = Some(Group {
                // Equivalent to `history[cursor]` under this guard, but reads as
                // "seed from the current version" and cannot be confused with the
                // in-group case.
                working: self.current().clone(),
                dirty: false,
            });
        }
    }

    /// Ends the current group, pushing its accumulated edits as **one** undo step.
    /// A group with no edits produces no step. A no-op if no group is active.
    pub fn commit_group(&mut self) {
        self.commit_group_with(None);
    }

    /// [`commit_group`](Self::commit_group), with `label` naming the step it pushes.
    /// A group with no edits produces no step, so the label is dropped then.
    pub fn commit_group_labeled(&mut self, label: impl Into<String>) {
        self.commit_group_with(Some(label.into()));
    }

    fn commit_group_with(&mut self, label: Option<String>) {
        if let Some(g) = self.group.take()
            && g.dirty
        {
            self.push(g.working, label);
        }
    }

    /// Discards the current group and its in-progress edits, leaving the history
    /// unchanged. A no-op if no group is active.
    pub fn cancel_group(&mut self) {
        self.group = None;
    }

    /// Moves back one version and returns it, or `None` at the start of history or
    /// while a group is active (commit or cancel the group first).
    pub fn undo(&mut self) -> Option<&Timeline> {
        if self.group.is_some() || self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        Some(&self.history[self.cursor].timeline)
    }

    /// Moves forward one version and returns it, or `None` at the end of history or
    /// while a group is active.
    pub fn redo(&mut self) -> Option<&Timeline> {
        if self.group.is_some() || self.cursor + 1 >= self.history.len() {
            return None;
        }
        self.cursor += 1;
        Some(&self.history[self.cursor].timeline)
    }

    /// Whether [`undo`](Self::undo) would move to an earlier version (never while a
    /// group is active).
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.group.is_none() && self.cursor > 0
    }

    /// Whether [`redo`](Self::redo) would move to a later version (never while a
    /// group is active).
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.group.is_none() && self.cursor + 1 < self.history.len()
    }

    /// The label of the step [`undo`](Self::undo) would take back, or `None` when
    /// that step was not labelled or there is nothing to undo (including while a
    /// group is active).
    #[must_use]
    pub fn undo_label(&self) -> Option<&str> {
        if !self.can_undo() {
            return None;
        }
        self.history[self.cursor].label.as_deref()
    }

    /// The label of the step [`redo`](Self::redo) would re-apply, or `None` when that
    /// step was not labelled or there is nothing to redo (including while a group is
    /// active).
    #[must_use]
    pub fn redo_label(&self) -> Option<&str> {
        if !self.can_redo() {
            return None;
        }
        self.history[self.cursor + 1].label.as_deref()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::Clip;
    use ff_format::Rational;

    fn timeline(rate: Rational) -> Timeline {
        Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(rate)
            .video_track(vec![Clip::new("a.mp4")])
            .build()
            .unwrap()
    }

    fn set_fps(rate: Rational) -> Command {
        Command::SetFrameRate { rate }
    }

    #[test]
    fn editor_new_should_start_with_no_undo_or_redo() {
        let ed = Editor::new(timeline(30.into()));
        assert!(!ed.can_undo());
        assert!(!ed.can_redo());
        assert_eq!(ed.current().frame_rate(), 30.into());
    }

    #[test]
    fn editor_apply_should_advance_and_enable_undo() {
        let mut ed = Editor::new(timeline(30.into()));
        let cur = ed.apply(&set_fps(24.into())).unwrap();
        assert_eq!(cur.frame_rate(), 24.into());
        assert!(ed.can_undo());
        assert!(!ed.can_redo());
    }

    #[test]
    fn editor_undo_should_restore_previous_version() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        let prev = ed.undo().unwrap();
        assert_eq!(prev.frame_rate(), 30.into());
        assert!(!ed.can_undo());
        assert!(ed.can_redo());
    }

    #[test]
    fn editor_undo_redo_should_round_trip_an_added_marker() {
        use crate::Marker;
        use std::time::Duration;

        let mut ed = Editor::new(timeline(30.into()));
        let after = ed
            .apply(&Command::AddMarker {
                marker: Marker::new(Duration::from_secs(1)),
            })
            .unwrap();
        assert_eq!(after.markers().len(), 1);

        let undone = ed.undo().unwrap();
        assert!(undone.markers().is_empty(), "undo removes the added marker");

        let redone = ed.redo().unwrap();
        assert_eq!(redone.markers().len(), 1, "redo restores the marker");
    }

    #[test]
    fn editor_undo_should_restore_all_grouped_members_in_one_step() {
        use std::time::Duration;

        let base = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4"),
                Clip::new("b.mp4").offset(Duration::from_secs(10)),
            ])
            .build()
            .unwrap();
        let a = base.video_tracks()[0].clips[0].id;
        let b = base.video_tracks()[0].clips[1].id;
        let mut ed = Editor::new(base);
        ed.apply(&Command::GroupClips { clips: vec![a, b] })
            .unwrap();
        let moved = ed
            .apply(&Command::MoveClip {
                clip: a,
                offset: Duration::from_secs(5),
            })
            .unwrap();
        assert_eq!(
            moved.video_tracks()[0].clips[0].offset,
            Duration::from_secs(5)
        );
        assert_eq!(
            moved.video_tracks()[0].clips[1].offset,
            Duration::from_secs(15)
        );

        // A single undo reverts the whole grouped move (both members restored).
        let undone = ed.undo().unwrap();
        assert_eq!(undone.video_tracks()[0].clips[0].offset, Duration::ZERO);
        assert_eq!(
            undone.video_tracks()[0].clips[1].offset,
            Duration::from_secs(10)
        );

        let redone = ed.redo().unwrap();
        assert_eq!(
            redone.video_tracks()[0].clips[1].offset,
            Duration::from_secs(15)
        );
    }

    #[test]
    fn editor_redo_should_reapply_the_undone_version() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        ed.undo().unwrap();
        let next = ed.redo().unwrap();
        assert_eq!(next.frame_rate(), 24.into());
        assert!(!ed.can_redo());
    }

    #[test]
    fn editor_undo_at_start_should_return_none() {
        let mut ed = Editor::new(timeline(30.into()));
        assert!(ed.undo().is_none());
        assert_eq!(ed.current().frame_rate(), 30.into());
    }

    #[test]
    fn editor_redo_at_end_should_return_none() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        assert!(ed.redo().is_none());
    }

    #[test]
    fn editor_new_edit_after_undo_should_truncate_redo() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        ed.apply(&set_fps(48.into())).unwrap();
        ed.undo().unwrap(); // back to the 24.0 version; 48.0 is now the redo tail
        let cur = ed.apply(&set_fps(60.into())).unwrap(); // must discard the 48.0 redo
        assert_eq!(cur.frame_rate(), 60.into());
        assert!(!ed.can_redo());
        assert!(ed.redo().is_none());
    }

    #[test]
    fn editor_apply_error_should_leave_history_unchanged() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        let zero = Rational::new(0, 1);
        let err = ed.apply(&set_fps(zero)).unwrap_err(); // invalid: not positive
        assert_eq!(err, EditError::InvalidFrameRate(zero));
        // History untouched: still one edit deep, no redo, current is the 24.0 version.
        assert!(ed.can_undo());
        assert!(!ed.can_redo());
        assert_eq!(ed.current().frame_rate(), 24.into());
    }

    #[test]
    fn editor_should_preserve_clip_id_across_undo_redo() {
        let mut ed = Editor::new(timeline(30.into()));
        let track = ed.current().video_tracks()[0].id;
        ed.apply(&Command::AddClip {
            track,
            clip: Box::new(Clip::new("x.mp4")),
        })
        .unwrap();
        let id = ed.current().video_tracks()[0].clips[1].id;
        ed.undo().unwrap();
        let after = ed.redo().unwrap();
        assert_eq!(
            after.video_tracks()[0].clips[1].id,
            id,
            "undo/redo must not renumber the clip"
        );
    }

    #[test]
    fn editor_should_not_reuse_any_id_across_undo() {
        use crate::effect::{EffectKind, Param};
        use crate::{Marker, TrackKind};
        use std::time::Duration;

        let ed = || Editor::new(timeline(30.into()));

        // One block per id-bearing entity. Each adds, discards the edit, and adds
        // again: without the session high-water the counter rewinds with the
        // snapshot and the second add re-mints the first id for a different thing.
        // ADR-0001 states the never-reused property for ids as a whole, so a gap in
        // any one of the five makes the guarantee unusable for all of them.

        let mut e = ed();
        let track = e.current().video_tracks()[0].id;
        e.apply(&Command::AddClip {
            track,
            clip: Box::new(Clip::new("a.mp4")),
        })
        .unwrap();
        let first = e.current().video_tracks()[0].clips.last().unwrap().id;
        e.undo().unwrap();
        e.apply(&Command::AddClip {
            track,
            clip: Box::new(Clip::new("b.mp4")),
        })
        .unwrap();
        let second = e.current().video_tracks()[0].clips.last().unwrap().id;
        assert_ne!(first, second, "a clip id was reused after undo");

        let mut e = ed();
        e.apply(&Command::AddTrack {
            kind: TrackKind::Video,
        })
        .unwrap();
        let first = e.current().video_tracks().last().unwrap().id;
        e.undo().unwrap();
        e.apply(&Command::AddTrack {
            kind: TrackKind::Video,
        })
        .unwrap();
        let second = e.current().video_tracks().last().unwrap().id;
        assert_ne!(first, second, "a track id was reused after undo");

        let mut e = ed();
        e.apply(&Command::AddMarker {
            marker: Marker::new(Duration::from_secs(1)),
        })
        .unwrap();
        let first = e.current().markers()[0].id;
        e.undo().unwrap();
        e.apply(&Command::AddMarker {
            marker: Marker::new(Duration::from_secs(2)),
        })
        .unwrap();
        let second = e.current().markers()[0].id;
        assert_ne!(first, second, "a marker id was reused after undo");

        let mut e = ed();
        let clip = e.current().video_tracks()[0].clips[0].id;
        e.apply(&Command::GroupClips { clips: vec![clip] }).unwrap();
        let first = e.current().video_tracks()[0].clips[0].group;
        e.undo().unwrap();
        e.apply(&Command::GroupClips { clips: vec![clip] }).unwrap();
        let second = e.current().video_tracks()[0].clips[0].group;
        assert!(
            first.is_some() && second.is_some(),
            "grouping did not apply"
        );
        assert_ne!(first, second, "a group id was reused after undo");

        let mut e = ed();
        let clip = e.current().video_tracks()[0].clips[0].id;
        let kind = || EffectKind::ColorCorrect {
            brightness: Param::Const(0.5),
            contrast: Param::Const(1.0),
            saturation: Param::Const(1.0),
            temperature: Param::Const(0.0),
            tint: Param::Const(0.0),
        };
        e.apply(&Command::AddEffect { clip, kind: kind() }).unwrap();
        let first = e.current().video_tracks()[0].clips[0].effects[0].id;
        e.undo().unwrap();
        e.apply(&Command::AddEffect { clip, kind: kind() }).unwrap();
        let second = e.current().video_tracks()[0].clips[0].effects[0].id;
        assert_ne!(first, second, "an effect id was reused after undo");
    }

    #[test]
    fn editor_apply_batch_should_be_one_undo_step() {
        let mut ed = Editor::new(timeline(30.into()));
        let track = ed.current().video_tracks()[0].id;
        ed.apply(&Command::Batch(vec![
            Command::AddClip {
                track,
                clip: Box::new(Clip::new("a.mp4")),
            },
            Command::AddClip {
                track,
                clip: Box::new(Clip::new("b.mp4")),
            },
        ]))
        .unwrap();
        assert_eq!(ed.current().video_tracks()[0].clips.len(), 3);
        // One undo removes the whole batch.
        let prev = ed.undo().unwrap();
        assert_eq!(prev.video_tracks()[0].clips.len(), 1);
    }

    #[test]
    fn editor_labeled_step_should_move_from_undo_to_redo_label() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply_labeled(&set_fps(24.into()), "Set 24 fps").unwrap();
        ed.apply_labeled(&set_fps(48.into()), "Set 48 fps").unwrap();
        assert_eq!(ed.undo_label(), Some("Set 48 fps"));
        assert_eq!(ed.redo_label(), None);

        ed.undo().unwrap();
        assert_eq!(ed.undo_label(), Some("Set 24 fps"));
        assert_eq!(ed.redo_label(), Some("Set 48 fps"));

        ed.undo().unwrap();
        assert_eq!(
            ed.undo_label(),
            None,
            "the starting version has no step to undo"
        );
        assert_eq!(ed.redo_label(), Some("Set 24 fps"));

        ed.redo().unwrap();
        assert_eq!(ed.undo_label(), Some("Set 24 fps"));
        assert_eq!(ed.redo_label(), Some("Set 48 fps"));
    }

    #[test]
    fn editor_unlabeled_step_should_have_no_label() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply_labeled(&set_fps(24.into()), "Set 24 fps").unwrap();
        ed.apply(&set_fps(48.into())).unwrap();
        assert!(ed.can_undo());
        assert_eq!(ed.undo_label(), None);
        ed.undo().unwrap();
        assert_eq!(ed.undo_label(), Some("Set 24 fps"));
        assert_eq!(ed.redo_label(), None);
    }

    #[test]
    fn editor_discarded_redo_tail_should_take_its_labels() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply_labeled(&set_fps(24.into()), "first").unwrap();
        ed.apply_labeled(&set_fps(48.into()), "discarded").unwrap();
        ed.undo().unwrap();
        ed.apply_labeled(&set_fps(60.into()), "replacement")
            .unwrap();
        assert_eq!(ed.redo_label(), None);
        assert_eq!(ed.undo_label(), Some("replacement"));
        ed.undo().unwrap();
        assert_eq!(ed.redo_label(), Some("replacement"));
        assert_eq!(ed.undo_label(), Some("first"));
    }

    #[test]
    fn editor_commit_group_labeled_should_label_the_one_step() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.begin_group();
        ed.apply_labeled(&set_fps(24.into()), "inner").unwrap();
        assert_eq!(ed.undo_label(), None, "no label while a group is active");
        ed.apply(&set_fps(48.into())).unwrap();
        ed.commit_group_labeled("Change rate");
        assert_eq!(ed.undo_label(), Some("Change rate"));
        ed.undo().unwrap();
        assert!(!ed.can_undo(), "the group was one step");
        assert_eq!(ed.redo_label(), Some("Change rate"));
    }

    #[test]
    fn editor_empty_labeled_group_should_add_no_step() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.begin_group();
        ed.commit_group_labeled("nothing");
        assert!(!ed.can_undo());
        assert_eq!(ed.undo_label(), None);
    }

    #[test]
    fn editor_failed_apply_labeled_should_leave_history_and_labels_unchanged() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply_labeled(&set_fps(24.into()), "Set 24 fps").unwrap();
        let err = ed
            .apply_labeled(&set_fps(Rational::new(0, 1)), "rejected")
            .unwrap_err();
        assert_eq!(err, EditError::InvalidFrameRate(Rational::new(0, 1)));
        assert_eq!(ed.undo_label(), Some("Set 24 fps"));
        assert_eq!(ed.current().frame_rate(), 24.into());
    }

    #[test]
    fn editor_amend_should_keep_the_current_step_label() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply_labeled(&set_fps(24.into()), "Set rate").unwrap();
        ed.amend(&set_fps(25.into())).unwrap();
        assert_eq!(ed.undo_label(), Some("Set rate"));
        assert_eq!(ed.current().frame_rate(), 25.into());
    }

    #[test]
    fn editor_group_should_coalesce_to_one_undo_step() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.begin_group();
        ed.apply(&set_fps(24.into())).unwrap();
        ed.apply(&set_fps(48.into())).unwrap();
        assert_eq!(
            ed.current().frame_rate(),
            48.into(),
            "the working version reflects grouped edits live"
        );
        ed.commit_group();
        assert_eq!(ed.current().frame_rate(), 48.into());
        // One undo step: undo restores the pre-gesture version (30), not 24.
        let prev = ed.undo().unwrap();
        assert_eq!(prev.frame_rate(), 30.into());
        assert!(!ed.can_undo());
    }

    #[test]
    fn editor_empty_group_should_add_no_step() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        ed.begin_group();
        ed.commit_group(); // no edits in the group
        assert!(!ed.can_redo());
        // Only the single real edit remains: one undo returns to 30.
        let prev = ed.undo().unwrap();
        assert_eq!(prev.frame_rate(), 30.into());
        assert!(!ed.can_undo());
    }

    #[test]
    fn editor_cancel_group_should_discard_edits() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.begin_group();
        ed.apply(&set_fps(24.into())).unwrap();
        ed.cancel_group();
        assert_eq!(
            ed.current().frame_rate(),
            30.into(),
            "cancel reverts to the pre-group version"
        );
        assert!(!ed.can_undo(), "cancel added no step");
    }

    #[test]
    fn editor_undo_redo_should_be_disabled_during_a_group() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        ed.begin_group();
        ed.apply(&set_fps(48.into())).unwrap();
        assert!(!ed.can_undo());
        assert!(ed.undo().is_none());
        assert!(ed.redo().is_none());
        ed.commit_group();
        // After commit, undo works again and restores the pre-gesture version.
        assert!(ed.can_undo());
        let prev = ed.undo().unwrap();
        assert_eq!(prev.frame_rate(), 24.into());
    }

    #[test]
    fn editor_amend_should_update_current_without_growing_history() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap(); // step 1
        ed.amend(&set_fps(48.into())).unwrap(); // in place: no new step
        assert_eq!(ed.current().frame_rate(), 48.into());
        assert!(ed.can_undo());
        assert!(!ed.can_redo());
        // One undo goes past the amended value to the pre-step-1 version (30).
        let prev = ed.undo().unwrap();
        assert_eq!(prev.frame_rate(), 30.into());
        assert!(!ed.can_undo());
    }

    #[test]
    fn id_high_water_raise_should_never_lower_a_counter() {
        // `raise` is the only place the "never rewound" half of the high-water lives,
        // and at the other two call sites `max` and assignment are indistinguishable
        // (the result of an edit always has counters at least as high as the seed).
        // So the guarantee is only observable here and through `replace_current`.
        let mut ids = IdHighWater {
            clip: 9,
            track: 9,
            marker: 9,
            group: 9,
            effect: 9,
        };
        ids.raise(&timeline(30.into())); // a freshly built timeline's counters are all low
        assert_eq!(
            (ids.clip, ids.track, ids.marker, ids.group, ids.effect),
            (9, 9, 9, 9, 9),
            "raise must not lower any counter"
        );
    }

    #[test]
    fn editor_replace_current_should_not_lower_the_id_high_water() {
        let mut ed = Editor::new(timeline(30.into()));
        let track = ed.current().video_tracks()[0].id;
        ed.apply(&Command::AddClip {
            track,
            clip: Box::new(Clip::new("a.mp4")),
        })
        .unwrap();
        let first = ed.current().video_tracks()[0].clips.last().unwrap().id;
        // A freshly built timeline's counters start low. Seating it as the current
        // version must not rewind the session's high-water, or the next add re-mints
        // an id the discarded value already used.
        ed.replace_current(timeline(30.into()));
        let track = ed.current().video_tracks()[0].id;
        ed.apply(&Command::AddClip {
            track,
            clip: Box::new(Clip::new("b.mp4")),
        })
        .unwrap();
        let second = ed.current().video_tracks()[0].clips.last().unwrap().id;
        assert_ne!(
            first, second,
            "seating a value must not lower the id high-water"
        );
    }

    #[test]
    fn editor_replace_current_should_seat_value_and_drop_redo() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.apply(&set_fps(24.into())).unwrap();
        ed.apply(&set_fps(48.into())).unwrap();
        ed.undo().unwrap(); // back to 24, redo tail = [48]
        assert!(ed.can_redo());
        ed.replace_current(timeline(60.into()));
        assert_eq!(ed.current().frame_rate(), 60.into());
        assert!(!ed.can_redo(), "seating a value drops the redo tail");
    }

    #[test]
    fn editor_group_should_keep_ids_monotonic() {
        let mut ed = Editor::new(timeline(30.into()));
        let track = ed.current().video_tracks()[0].id;
        ed.begin_group();
        ed.apply(&Command::AddClip {
            track,
            clip: Box::new(Clip::new("a.mp4")),
        })
        .unwrap();
        ed.apply(&Command::AddClip {
            track,
            clip: Box::new(Clip::new("b.mp4")),
        })
        .unwrap();
        ed.commit_group();
        let clips = &ed.current().video_tracks()[0].clips;
        assert_eq!(clips.len(), 3);
        assert_ne!(clips[1].id, clips[2].id);
    }

    #[test]
    fn editor_amend_during_group_should_fold_into_the_gesture() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.begin_group();
        ed.apply(&set_fps(24.into())).unwrap();
        ed.amend(&set_fps(48.into())).unwrap(); // folds into the working version, not a step
        assert_eq!(ed.current().frame_rate(), 48.into());
        ed.commit_group();
        // Still one undo step: undo restores the pre-gesture version.
        let prev = ed.undo().unwrap();
        assert_eq!(prev.frame_rate(), 30.into());
        assert!(!ed.can_undo());
    }

    #[test]
    fn editor_nested_begin_group_should_not_restart_the_gesture() {
        let mut ed = Editor::new(timeline(30.into()));
        ed.begin_group();
        ed.apply(&set_fps(24.into())).unwrap(); // working now at 24
        ed.begin_group(); // no-op: must not reseed working from history (still 30)
        assert_eq!(
            ed.current().frame_rate(),
            24.into(),
            "a second begin_group must not discard in-progress edits"
        );
        ed.commit_group();
        let prev = ed.undo().unwrap();
        assert_eq!(prev.frame_rate(), 30.into());
    }

    #[test]
    fn editor_set_clip_should_be_undoable() {
        let mut ed = Editor::new(timeline(30.into()));
        let id = ed.current().video_tracks()[0].clips[0].id;
        let mut patch = Clip::new("patched.mp4");
        patch.scale = 1.5;
        ed.apply(&Command::SetClip {
            clip: id,
            value: Box::new(patch),
        })
        .unwrap();
        assert_eq!(
            ed.current().video_tracks()[0].clips[0]
                .source_path()
                .and_then(std::path::Path::to_str),
            Some("patched.mp4")
        );
        let prev = ed.undo().unwrap();
        assert_eq!(
            prev.video_tracks()[0].clips[0]
                .source_path()
                .and_then(std::path::Path::to_str),
            Some("a.mp4"),
            "undo restores the pre-patch clip"
        );
    }

    #[test]
    fn editor_split_clip_should_be_undoable() {
        use std::time::Duration;
        let mut ed = Editor::new(timeline(30.into()));
        let id = ed.current().video_tracks()[0].clips[0].id;
        ed.apply(&Command::SplitClip {
            clip: id,
            at: Duration::from_secs(1),
        })
        .unwrap();
        assert_eq!(ed.current().video_tracks()[0].clips.len(), 2);
        let prev = ed.undo().unwrap();
        assert_eq!(
            prev.video_tracks()[0].clips.len(),
            1,
            "undo restores the single clip"
        );
    }

    #[test]
    fn editor_move_clip_to_track_should_be_undoable() {
        use std::time::Duration;
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4")])
            .video_track(vec![])
            .build()
            .unwrap();
        let mut ed = Editor::new(t);
        let clip_id = ed.current().video_tracks()[0].clips[0].id;
        let to = ed.current().video_tracks()[1].id;
        ed.apply(&Command::MoveClipToTrack {
            clip: clip_id,
            to,
            offset: Duration::from_secs(2),
        })
        .unwrap();
        assert!(ed.current().video_tracks()[0].clips.is_empty());
        let prev = ed.undo().unwrap();
        assert_eq!(
            prev.video_tracks()[0].clips.len(),
            1,
            "undo restores the clip on the original track"
        );
    }

    #[test]
    fn editor_ripple_delete_should_be_one_undoable_step() {
        use std::time::Duration;
        let a = Clip::new("a.mp4")
            .trim(Duration::ZERO, Duration::from_secs(4))
            .offset(Duration::ZERO);
        let b = Clip::new("b.mp4").offset(Duration::from_secs(4));
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![a, b])
            .build()
            .unwrap();
        let mut ed = Editor::new(t);
        let a_id = ed.current().video_tracks()[0].clips[0].id;
        ed.apply(&Command::RippleDelete { clip: a_id }).unwrap();
        assert_eq!(ed.current().video_tracks()[0].clips.len(), 1);
        assert_eq!(
            ed.current().video_tracks()[0].clips[0].offset,
            Duration::ZERO,
            "b shifted left to close the gap"
        );
        // One undo restores both the clip and the pre-ripple offsets.
        let prev = ed.undo().unwrap();
        assert_eq!(prev.video_tracks()[0].clips.len(), 2);
        assert_eq!(
            prev.video_tracks()[0].clips[1].offset,
            Duration::from_secs(4)
        );
    }
    #[test]
    fn editor_linked_pair_recipe_should_be_one_undo_step_and_stay_linked() {
        use std::time::Duration;
        let s = Duration::from_secs;
        let base = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("a.mp4").trim(Duration::ZERO, s(4))])
            .audio_track(vec![Clip::new("a.wav").trim(Duration::ZERO, s(4))])
            .build()
            .unwrap();
        let (v, a) = (base.video_tracks()[0].id, base.audio_tracks()[0].id);
        let shape = |t: &Timeline| -> Vec<(Duration, Option<Duration>)> {
            t.video_tracks()[0]
                .clips
                .iter()
                .chain(&t.audio_tracks()[0].clips)
                .map(|c| (c.offset, c.out_point))
                .collect()
        };
        let mut ed = Editor::new(base.clone());

        ed.begin_group();
        ed.apply(&Command::InsertClip {
            track: v,
            clip: Box::new(Clip::new("b.mp4").trim(Duration::ZERO, s(2))),
            at: s(1),
        })
        .unwrap();
        let video = ed.current().video_tracks()[0]
            .clips
            .iter()
            .find(|c| c.offset == s(1))
            .unwrap()
            .id;
        ed.apply(&Command::OverwriteClip {
            track: a,
            clip: Box::new(Clip::new("b.wav").trim(Duration::ZERO, s(2))),
            at: s(1),
        })
        .unwrap();
        let audio = ed.current().audio_tracks()[0]
            .clips
            .iter()
            .find(|c| c.offset == s(1))
            .unwrap()
            .id;
        ed.apply(&Command::GroupClips {
            clips: vec![video, audio],
        })
        .unwrap();
        ed.commit_group_labeled("Insert b");

        let t = ed.current();
        let vb = t.video_tracks()[0]
            .clips
            .iter()
            .find(|c| c.id == video)
            .unwrap();
        let ab = t.audio_tracks()[0]
            .clips
            .iter()
            .find(|c| c.id == audio)
            .unwrap();
        assert_eq!((vb.offset, ab.offset), (s(1), s(1)), "aligned");
        assert!(vb.group.is_some() && vb.group == ab.group, "linked");
        // The overwrite filled exactly the gap the insert opened: three pieces a track.
        assert_eq!(t.audio_tracks()[0].clips.len(), 3);

        assert_eq!(ed.undo_label(), Some("Insert b"));
        let back = ed.undo().unwrap();
        assert_eq!(shape(back), shape(&base), "one undo restores the timeline");
        assert!(!ed.can_undo());
    }
}
