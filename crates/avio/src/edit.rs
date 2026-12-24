//! Value-based editing of the [`Timeline`] document.
//!
//! A [`Command`] describes one edit; the pure [`apply`] function turns a
//! `(&Timeline, &Command)` into a **new** [`Timeline`] without mutating the
//! input. Because edits are values and each application yields a new version,
//! this is the foundation for Do/Undo/Redo (the `Editor` history is added in a
//! follow-up). This edit layer is part of the engine; the `ff-*` primitives
//! never see it.
//!
//! Clips and tracks are addressed by their stable [`ClipId`] / [`TrackId`], not
//! by position, so an edit stays valid when the timeline changes around it.
//! Resolution is a linear scan over the document's tracks; a command naming an
//! id that is present in no track returns an [`EditError`] and changes nothing.

use std::time::Duration;

use ff_filter::BlendMode;
#[cfg(test)]
use ff_format::Tempo;
use ff_format::{Beats, Rational};
use thiserror::Error;

use crate::clip::{Clip, ClipSource};
use crate::effect::{ClipEffect, EffectKind};
use crate::ids::{ClipId, EffectId, GroupId, MarkerId, TrackId, TrackKind};
use crate::interpretation::Interpretation;
use crate::marker::Marker;
use crate::timeline::Timeline;
use crate::track::Track;

/// A per-clip property that [`Command::SetClipProperty`] can set.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ClipProperty {
    /// Overlay opacity in `[0.0, 1.0]`.
    Opacity(f32),
    /// Playback speed multiplier (`1.0` = normal).
    ///
    /// Clamped to [`MIN_SPEED`](crate::MIN_SPEED): zero or a negative value has
    /// no interpretation, since a clip's footprint is `duration / speed`.
    Speed(f64),
    /// Compositing blend mode.
    BlendMode(BlendMode),
    /// Per-clip volume in decibels (`0.0` = unity gain).
    VolumeDb(f64),
    /// Overlay position (pixels) of the clip's top-left on the canvas.
    Position {
        /// Horizontal offset.
        x: f64,
        /// Vertical offset.
        y: f64,
    },
    /// Whether the clip plays ([`Clip::enabled`](crate::Clip::enabled)). Unlike the
    /// other properties it applies to every member of the clip's group, so a linked
    /// sound goes with its picture.
    Enabled(bool),
}

/// A single, value-based edit to a [`Timeline`]. Apply it with [`apply`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Command {
    /// Append `clip` to the end of the track with id `track`.
    ///
    /// The clip is assigned a fresh [`ClipId`] by the document; any id already on
    /// the incoming clip is ignored. The clip is boxed so `Command` stays small
    /// (it is stored in the edit history); every other variant is a few machine
    /// words.
    AddClip {
        /// Target track id.
        track: TrackId,
        /// Clip to append (its id is replaced with a fresh one).
        clip: Box<Clip>,
    },
    /// Place `clip` on `track` at timeline position `at`, opening a gap for it on
    /// **every** track (an insert edit, #1825).
    ///
    /// The clip's own in- and out-points say which source it plays, and its timeline
    /// length is that span divided by its speed. Everything at or after `at`, on
    /// every video and audio track, moves later by that length, and so do the markers
    /// at or after `at`. A clip that straddles `at` on any track is cut there: the left
    /// piece keeps its id, and the right piece gets a fresh id and fresh effect ids and
    /// moves with the rest. The right pieces of one group are linked in a new group,
    /// as [`Command::SplitClip`] links them. Opening the gap everywhere is
    /// what keeps picture, dialogue and music in sync. The placed clip gets
    /// a fresh id and no group, as with [`Command::AddClip`].
    ///
    /// To place a linked video and audio pair, insert the video, then
    /// [`OverwriteClip`](Self::OverwriteClip) the audio into the gap the insert opened
    /// on its track, then [`GroupClips`](Self::GroupClips) the two, all inside one
    /// [`Editor::begin_group`](crate::Editor::begin_group) …
    /// [`commit_group`](crate::Editor::commit_group) so it is one undo step and the
    /// minted ids can be read between steps.
    ///
    /// Fails with [`EditError::PlacementLengthUnknown`] when the clip has no known,
    /// non-zero length, [`EditError::TrackLocked`] when the target track or any track
    /// with a clip ending after `at` is locked, and [`EditError::ClipCannotServeTrack`]
    /// when the track cannot play the clip's source.
    InsertClip {
        /// Track the clip is placed on.
        track: TrackId,
        /// Clip to place (its id is replaced with a fresh one).
        clip: Box<Clip>,
        /// Timeline position the clip starts at.
        at: Duration,
    },
    /// Place `clip` on `track` at timeline position `at`, replacing whatever occupies
    /// `[at, at + length)` on that track (an overwrite edit, #1825).
    ///
    /// Only `track` changes, and no clip moves. A clip entirely inside the span is
    /// removed. A clip covered at its tail keeps the part before `at`; a clip covered
    /// at its head keeps the part after the span, with its id. A clip covering the
    /// whole span keeps both parts: the left with its id, the right with a fresh id.
    /// The pieces keep their group, and a linked partner on another track is **not**
    /// cut: overwriting the picture over someone talking keeps their voice. That is
    /// the one place a grouped clip is cut without its partner.
    ///
    /// Fails like [`InsertClip`](Self::InsertClip), except that only the target track
    /// being locked refuses it.
    OverwriteClip {
        /// Track the clip is placed on.
        track: TrackId,
        /// Clip to place (its id is replaced with a fresh one).
        clip: Box<Clip>,
        /// Timeline position the clip starts at.
        at: Duration,
    },
    /// Remove the clip with id `clip`.
    ///
    /// A single-clip removal: a grouped member is removed on its own (the group
    /// keeps its remaining members). Use [`RippleDelete`](Self::RippleDelete) to
    /// remove a whole linked group and close the gaps.
    RemoveClip {
        /// Clip to remove.
        clip: ClipId,
    },
    /// Set the timeline offset of the clip with id `clip`.
    MoveClip {
        /// Clip to move.
        clip: ClipId,
        /// New timeline offset.
        offset: Duration,
    },
    /// Move a clip so it starts on a given beat.
    ///
    /// The beat is counted against the timeline's tempo, and the position it names is the
    /// one [`Timeline::position_of_beat`](crate::Timeline::position_of_beat) reads back:
    /// both go through the same conversion, so a host snapping to a grid gets the beat it
    /// asked for (#1914).
    ///
    /// Refused with [`EditError::NoTempo`] when the timeline has no tempo, rather than
    /// guessing one.
    ///
    /// Otherwise exactly [`MoveClip`](Self::MoveClip), including carrying a grouped clip's
    /// linked members by the same delta.
    MoveClipToBeat {
        /// Clip to move.
        clip: ClipId,
        /// Beat the clip should start on, counted from the start of the timeline.
        beat: Beats,
    },
    /// Move a clip so it starts on a given output frame.
    ///
    /// The frame is counted at the timeline's rate, and the position it names is the one
    /// [`Timeline::frame_at`](crate::Timeline::frame_at) reads back and the one the export
    /// places the clip at: all three go through the same conversion, so a host that snaps
    /// to a frame gets the frame it asked for (#1827).
    ///
    /// Otherwise exactly [`MoveClip`](Self::MoveClip), including carrying a grouped
    /// clip's linked members by the same delta.
    MoveClipToFrame {
        /// Clip to move.
        clip: ClipId,
        /// Output frame the clip should start on, counted from zero.
        frame: u64,
    },
    /// Set the source in/out points of the clip with id `clip`.
    ///
    /// A grouped clip carries its linked members: each one's window moves by the
    /// same change expressed in timeline time, clamped to what that member can hold.
    /// The addressed clip takes the given values unchanged.
    TrimClip {
        /// Clip to trim.
        clip: ClipId,
        /// New source in-point (`None` = start of file).
        in_point: Option<Duration>,
        /// New source out-point (`None` = end of file).
        out_point: Option<Duration>,
    },
    /// Set a property of the clip with id `clip`. Only that clip changes, except for
    /// [`ClipProperty::Enabled`], which carries to the clip's group.
    SetClipProperty {
        /// Clip to modify.
        clip: ClipId,
        /// The property to set.
        property: ClipProperty,
    },
    /// Replace the clip with id `clip` wholesale (an opaque per-clip patch).
    ///
    /// The result keeps the id `clip`, so identity never changes. `value.id` must
    /// be either unset or equal to `clip`, otherwise the edit is rejected with
    /// [`EditError::ClipIdMismatch`]. This is the general escape hatch for editing
    /// any per-clip field (colour, fades, transition, effect chain, keyframe/
    /// animation tracks, metadata, proxy, pitch) through the undoable path. Values
    /// are stored as-is (not clamped like [`Command::SetClipProperty`]); the
    /// derivation clamps at render time. The value is boxed to keep `Command` small.
    SetClip {
        /// Clip to replace.
        clip: ClipId,
        /// New clip value; its id is forced to `clip`.
        value: Box<Clip>,
    },
    /// Set how the clip with id `clip` reads its source (#1978).
    ///
    /// A command of its own rather than a [`Command::SetClip`], so history does not
    /// keep a whole clip for a change of a few fields. A pixel aspect ratio that is not
    /// positive is refused with [`EditError::InvalidPixelAspectRatio`]. To correct
    /// every clip of one file, build the edit with
    /// [`Timeline::interpret_source`](crate::Timeline::interpret_source).
    SetInterpretation {
        /// Clip to change.
        clip: ClipId,
        /// The new interpretation, replacing the previous one whole.
        interpretation: Interpretation,
    },
    /// Replace the source of the clip with id `clip`, keeping everything else about
    /// it (#1894).
    ///
    /// The trim, effects and their ids, automation, transition, group and
    /// interpretation stay as they are; the proxy is cleared, since it was made from
    /// the old file. A grouped member that played the **same file** (a video clip
    /// and its own sound) is replaced with it, and a member with another file is
    /// left alone. The edit reads no file, so a replacement shorter than the trim is
    /// refused by [`Timeline::render`](crate::Timeline::render) with
    /// [`TimelineError::OutPointPastSourceEnd`](crate::TimelineError::OutPointPastSourceEnd),
    /// not shortened here. To replace a file everywhere it is used, build the edit
    /// with [`Timeline::replace_source`](crate::Timeline::replace_source).
    ReplaceSource {
        /// Clip whose source is replaced.
        clip: ClipId,
        /// The new source.
        source: ClipSource,
    },
    /// Apply `preset` to the clip with id `clip` (#1886): its effects are appended
    /// after the clip's own with fresh ids, and its automation tracks are set with
    /// their keyframes anchored at the clip's start.
    ///
    /// A preset carrying a track for a property the clip already animates is
    /// refused with [`EditError::PresetTrackConflict`] and nothing changes. To apply
    /// one preset to several clips as one undo step, put one command per clip in a
    /// [`Command::Batch`]. The command reads no file; a preset loaded from one is
    /// checked for the files it needs by
    /// [`EffectPreset::load`](crate::EffectPreset::load), and a host holding one it
    /// did not load checks [`EffectPreset::files`](crate::EffectPreset::files)
    /// itself.
    ApplyPreset {
        /// Clip to apply it to.
        clip: ClipId,
        /// The preset, copied onto the clip. Boxed to keep `Command` small.
        preset: Box<crate::preset::EffectPreset>,
    },
    /// Split the clip with id `clip` at timeline position `at` into two contiguous
    /// clips (a razor cut).
    ///
    /// The left clip keeps the original id, its offset, in-point, leading transition
    /// and fade-in, and ends at the cut. The right clip gets a fresh id, starts at
    /// `at`, keeps the original properties and the trailing fade-out, and clears the
    /// leading transition and fade-in (a hard cut carries no fade). `at` must be
    /// strictly inside the clip's timeline span, else [`EditError::SplitOutOfRange`].
    ///
    /// A grouped clip is razored together with every linked member whose span
    /// contains `at`; a member the cut does not cross is left whole. The left halves
    /// keep the original [`GroupId`] and the right halves take one fresh group, so
    /// audio and video stay linked across the cut while the two sides of it stop
    /// dragging each other.
    SplitClip {
        /// Clip to split.
        clip: ClipId,
        /// Timeline position of the cut.
        at: Duration,
    },
    /// Move the clip with id `clip` to the track with id `to`, at timeline `offset`.
    ///
    /// The clip keeps its id and all other properties, and is appended to the end of
    /// the destination track's clip list. Moving within the same track is allowed
    /// (the clip is re-offset and re-appended). Fails with
    /// [`EditError::TrackNotFound`] if `to` does not exist (the timeline is left
    /// unchanged), or [`EditError::ClipNotFound`] if the clip does not exist.
    MoveClipToTrack {
        /// Clip to move.
        clip: ClipId,
        /// Destination track.
        to: TrackId,
        /// New timeline offset on the destination track.
        offset: Duration,
    },
    /// Remove the clip with id `clip` and close the gap it leaves (a ripple delete).
    ///
    /// Clips on the same track that start after the removed clip (a greater `offset`)
    /// move left by the removed clip's timeline footprint; other tracks are not
    /// touched. When the removed clip runs to end-of-file (its footprint is unknown)
    /// nothing is shifted — it is a plain remove.
    RippleDelete {
        /// Clip to remove.
        clip: ClipId,
    },
    /// Remove the timeline range `[start, end)` from the clip with id `clip`, and from
    /// every member of its group the range crosses, and close the gap (#1880).
    ///
    /// On each track that loses a piece, the clips that start at or after `end` move
    /// left by `end - start`. What remains either side of the range keeps its content:
    /// the left piece keeps the clip's id, and the right piece starts at `start`
    /// with a fresh id (and fresh effect ids), as [`Command::SplitClip`] makes it. The
    /// right pieces of a grouped clip are linked to each other in a new group, by the
    /// rule `SplitClip` follows. Where no left piece remains, the right
    /// piece keeps the clip's id and group; where the range covers the whole clip, the
    /// clip is removed. A member the range does not cross is left alone.
    ///
    /// It is a command rather than a split followed by a ripple delete because a
    /// [`Command::Batch`] is built before it runs, and could not name the piece the
    /// split creates.
    ///
    /// Fails with [`EditError::RangeOutOfClip`] unless `start < end` and the range lies
    /// within the addressed clip's span (its end is not checked when the clip runs to
    /// end-of-file).
    RippleDeleteRange {
        /// Clip the range is taken out of.
        clip: ClipId,
        /// Timeline start of the range, inclusive.
        start: Duration,
        /// Timeline end of the range, exclusive.
        end: Duration,
    },
    /// Set the source in/out points of the clip with id `clip` and close/open the
    /// gap this creates (a ripple trim).
    ///
    /// Like [`TrimClip`](Self::TrimClip), but clips on the same track that start
    /// after the trimmed clip (a greater `offset`) also shift by the change in the
    /// clip's timeline footprint: shrinking pulls them left (closes the gap),
    /// growing pushes them right (opens the gap). The trimmed clip's own `offset`
    /// is unchanged, and other tracks are not touched. When the footprint is
    /// unknown before or after the trim (in- or out-point unset), the trim still
    /// applies but nothing is shifted.
    ///
    /// A grouped clip carries its linked members, as [`TrimClip`](Self::TrimClip)
    /// does, and each member ripples the track it sits on, so a linked pair stays
    /// aligned after both gaps close.
    RippleTrim {
        /// Clip to trim.
        clip: ClipId,
        /// New source in-point (`None` = start of file).
        in_point: Option<Duration>,
        /// New source out-point (`None` = end of file).
        out_point: Option<Duration>,
    },
    /// Link `clips` into one group (assigned a fresh [`GroupId`]).
    ///
    /// Grouped clips are edited together: a [`MoveClip`](Self::MoveClip) /
    /// [`MoveClipToTrack`](Self::MoveClipToTrack) / [`RippleDelete`](Self::RippleDelete)
    /// / [`TrimClip`](Self::TrimClip) / [`RippleTrim`](Self::RippleTrim) /
    /// [`SplitClip`](Self::SplitClip) on any member propagates to the whole group as
    /// one undo step (see [`apply`]). A placement carries the offset delta, a trim
    /// carries the timeline-time change of each edge, and a razor cuts at the same
    /// timeline position. A member that cannot follow its full delta is clamped.
    /// Every named clip must exist, otherwise the edit is rejected with
    /// [`EditError::ClipNotFound`] and the timeline is unchanged. A clip already in a
    /// group is reassigned to the new one; an empty `clips` list is a no-op.
    GroupClips {
        /// Clips to link (must all exist).
        clips: Vec<ClipId>,
    },
    /// Unlink the group that the clip with id `clip` belongs to (clears `group` on
    /// every member).
    ///
    /// Fails with [`EditError::ClipNotFound`] if `clip` does not exist; a no-op when
    /// the clip is not grouped.
    UngroupClips {
        /// A member of the group to dissolve.
        clip: ClipId,
    },
    /// Append a new, empty track of `kind` (assigned a fresh [`TrackId`]).
    AddTrack {
        /// Kind of track to append.
        kind: TrackKind,
    },
    /// Remove the track with id `track` and all of its clips.
    RemoveTrack {
        /// Track to remove.
        track: TrackId,
    },
    /// Add an editorial [`Marker`] to the timeline.
    ///
    /// The marker is assigned a fresh [`MarkerId`] by the document; any id already
    /// on the incoming marker is ignored. Markers are metadata only and do not
    /// affect render or preview.
    AddMarker {
        /// Marker to add (its id is replaced with a fresh one).
        marker: Marker,
    },
    /// Remove the marker with id `marker`.
    RemoveMarker {
        /// Marker to remove.
        marker: MarkerId,
    },
    /// Set the timeline position (`pts`) of the marker with id `marker`.
    MoveMarker {
        /// Marker to move.
        marker: MarkerId,
        /// New timeline position.
        pts: Duration,
    },
    /// Set the output canvas dimensions (marks the canvas explicit).
    SetCanvas {
        /// Canvas width in pixels (must be non-zero).
        width: u32,
        /// Canvas height in pixels (must be non-zero).
        height: u32,
    },
    /// Set the output frame rate (must be positive).
    SetFrameRate {
        /// The rate, as a ratio. `Rational::new(30000, 1001)` is NTSC and `30.into()`
        /// is thirty; there is no decimal form, because the two are different rates
        /// and only the caller knows which was meant (#1947).
        rate: Rational,
    },
    /// Append a typed effect to a clip's ordered effect list (assigned a fresh
    /// [`EffectId`]). The effect starts enabled.
    AddEffect {
        /// Clip to add the effect to.
        clip: ClipId,
        /// The typed effect to append.
        kind: EffectKind,
    },
    /// Remove the effect with id `effect` from clip `clip`.
    RemoveEffect {
        /// Clip owning the effect.
        clip: ClipId,
        /// Effect to remove.
        effect: EffectId,
    },
    /// Replace the [`EffectKind`] of the effect with id `effect` on clip `clip`.
    ///
    /// This is how a parameter is set: the host sends the updated typed kind. The
    /// effect's id, position, and enabled state are preserved.
    SetEffectKind {
        /// Clip owning the effect.
        clip: ClipId,
        /// Effect to update.
        effect: EffectId,
        /// The replacement kind (carrying the new parameters).
        kind: EffectKind,
    },
    /// Enable or disable the effect with id `effect` on clip `clip`. A disabled
    /// effect is kept in the list (position and parameters preserved) but skipped
    /// during derivation.
    SetEffectEnabled {
        /// Clip owning the effect.
        clip: ClipId,
        /// Effect to toggle.
        effect: EffectId,
        /// New enabled state.
        enabled: bool,
    },
    /// Reorder a clip's effects. `order` must be a permutation of the clip's
    /// current effect ids (same set, no additions or omissions); otherwise the
    /// command fails with [`EditError::EffectNotFound`] and changes nothing.
    ReorderEffects {
        /// Clip whose effects are reordered.
        clip: ClipId,
        /// The effect ids in their new order.
        order: Vec<EffectId>,
    },
    /// Set the `lock` flag of the track with id `track`.
    ///
    /// A locked track refuses every other command that would change it (see
    /// [`apply`]); this one is the exception, because it is how the lock is
    /// released. Locking is an authoring constraint only: the derivation ignores
    /// the flag, so a locked track still renders and still previews.
    SetTrackLock {
        /// Track to lock or unlock.
        track: TrackId,
        /// The new flag value.
        lock: bool,
    },
    /// Set the [`mute`](crate::Track::mute) flag of the track with id `track`.
    ///
    /// A locked track accepts it: the lock protects a track's contents, and muting a
    /// locked track is the ordinary way to audition a mix.
    SetTrackMute {
        /// Track to mute or unmute.
        track: TrackId,
        /// The new flag value.
        mute: bool,
    },
    /// Set the [`solo`](crate::Track::solo) flag of the track with id `track`. A locked
    /// track accepts it, as it does [`SetTrackMute`](Self::SetTrackMute).
    SetTrackSolo {
        /// Track to solo or unsolo.
        track: TrackId,
        /// The new flag value.
        solo: bool,
    },
    /// Set the [`enabled`](crate::Track::enabled) flag of the track with id `track`. A
    /// locked track accepts it, as it does [`SetTrackMute`](Self::SetTrackMute).
    SetTrackEnabled {
        /// Track to enable or disable.
        track: TrackId,
        /// The new flag value.
        enabled: bool,
    },
    /// Rename the track with id `track`. A locked track accepts it, as it does
    /// [`SetTrackMute`](Self::SetTrackMute).
    RenameTrack {
        /// Track to rename.
        track: TrackId,
        /// The new name.
        name: String,
    },
    /// Move the track with id `track` to position `index` in its own list (video or
    /// audio), shifting the tracks between. An index past the end moves it to the
    /// last position. Moving a video track to or from position 0 changes which track
    /// is the base. The track's id is unchanged, so commands that name it still
    /// reach it. A locked track accepts it, as it does
    /// [`SetTrackMute`](Self::SetTrackMute).
    MoveTrack {
        /// Track to move.
        track: TrackId,
        /// Its new position in its list, from 0.
        index: usize,
    },
    /// Apply several commands as one atomic edit (and, through [`Editor`](crate::Editor),
    /// one undo step).
    ///
    /// The sub-commands are applied in order to the same timeline. If any one
    /// fails, the whole batch is rejected and the timeline is left unchanged, and the
    /// error is [`EditError::InBatch`] naming the failing command's position. An
    /// empty batch is a no-op, and batches may nest.
    Batch(Vec<Command>),
}

/// An edit that could not be applied to a [`Timeline`].
#[derive(Debug, Error, PartialEq)]
#[non_exhaustive]
pub enum EditError {
    /// No track with the given id exists in the document.
    #[error("no track with id {id:?}")]
    TrackNotFound {
        /// The id that resolved to no track.
        id: TrackId,
    },
    /// No clip with the given id exists in the document.
    #[error("no clip with id {id:?}")]
    ClipNotFound {
        /// The id that resolved to no clip.
        id: ClipId,
    },
    /// A [`Command::RemoveMarker`] / [`Command::MoveMarker`] named a marker id that
    /// is present in no marker.
    #[error("no marker with id {id:?}")]
    MarkerNotFound {
        /// The id that resolved to no marker.
        id: MarkerId,
    },
    /// An effect command named an effect id that clip `clip` does not carry (also
    /// used when a [`Command::ReorderEffects`] `order` is not a permutation of the
    /// clip's current effect ids).
    #[error("no effect with id {id:?} on clip {clip:?}")]
    EffectNotFound {
        /// The clip that was searched.
        clip: ClipId,
        /// The effect id that resolved to no effect.
        id: EffectId,
    },
    /// A [`Command::SetClip`] value carries an id that names a different clip.
    #[error("clip id mismatch: expected {expected:?}, value has {found:?}")]
    ClipIdMismatch {
        /// The target clip id the patch was addressed to.
        expected: ClipId,
        /// The (set) id found on the patch value.
        found: ClipId,
    },
    /// The edit would change a track whose [`lock`](crate::Track::lock) flag is set,
    /// or a clip on one.
    ///
    /// Release the lock with [`Command::SetTrackLock`]. A locked track also accepts
    /// the commands that leave its contents alone: its mute, solo and enabled flags,
    /// its name and its position.
    #[error("track {id:?} is locked; release it with Command::SetTrackLock")]
    TrackLocked {
        /// The locked track the edit would have changed.
        id: TrackId,
    },
    /// The edit would place a clip on a track of a kind its source cannot serve.
    ///
    /// A generated (`Text`/`Solid`) source synthesizes video and carries no audio, so
    /// it cannot serve an audio track; the render would skip it and the clip would
    /// silently disappear.
    ///
    /// A [`ClipSource::File`](crate::ClipSource::File) clip is **not** refused here
    /// even when the file cannot serve the track, because deciding that means reading
    /// the file and [`apply`] is pure. That half is checked where I/O is
    /// allowed (#1850).
    #[error("clip {clip:?} has a source that cannot serve {kind:?} track {track:?}")]
    ClipCannotServeTrack {
        /// The clip whose source cannot serve the track.
        ///
        /// For [`Command::AddClip`] this is the id carried by the clip the caller
        /// passed, which is usually [`ClipId::UNSET`] because `AddClip` mints a fresh
        /// one: the clip is the one in the command, not one in the timeline.
        clip: ClipId,
        /// The track it would have been placed on.
        track: TrackId,
        /// That track's kind.
        kind: TrackKind,
    },
    /// A [`Command::SplitClip`] point is not strictly inside the clip's span.
    #[error("split point {at:?} is not inside clip {clip:?}")]
    SplitOutOfRange {
        /// The clip that could not be split.
        clip: ClipId,
        /// The requested split position.
        at: Duration,
    },
    /// A [`Command::RippleDeleteRange`] range is empty or not within the clip's span.
    #[error("range {start:?}..{end:?} is not within clip {clip:?}")]
    RangeOutOfClip {
        /// The clip the range was to be taken out of.
        clip: ClipId,
        /// The requested start.
        start: Duration,
        /// The requested end.
        end: Duration,
    },
    /// An [`Command::InsertClip`] / [`Command::OverwriteClip`] clip has no known,
    /// non-zero length (no out-point, or an empty span), so there is no gap or span
    /// to make for it.
    #[error("the clip to place has no known length")]
    PlacementLengthUnknown,
    /// Canvas dimensions must be non-zero.
    #[error("invalid canvas: {width}x{height}")]
    InvalidCanvas {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// The timeline has no tempo, so a beat cannot be resolved to a position.
    ///
    /// Raised by [`Command::MoveClipToBeat`]. Refused rather than defaulted: a tempo the
    /// caller did not set would place the clip somewhere it did not ask for, and silently
    /// (#1914). Set one with
    /// [`TimelineBuilder::tempo`](crate::TimelineBuilder::tempo).
    #[error("the timeline has no tempo, so a beat names no position")]
    NoTempo,

    /// Frame rate must be positive.
    ///
    /// A frame rate divides the timeline into frames, and a degenerate ratio has no
    /// interpretation there (#1932). Since the rate became a ratio the degenerate set is
    /// spelled differently but is no smaller: `0/1`, a negative, and a zero denominator,
    /// which `Rational::is_positive` rejects together (#1947).
    ///
    /// The ratio is carried rather than a decimal, because `as_f64` reports `30/0` as
    /// infinity and `0/0` as `NaN` and so could not name back the value that was passed.
    #[error("invalid frame rate: {0}")]
    InvalidFrameRate(Rational),
    /// A pixel aspect ratio override was not positive, so it describes no picture.
    #[error("invalid pixel aspect ratio: {0}")]
    InvalidPixelAspectRatio(Rational),
    /// A preset carries an automation track for a property the clip already
    /// animates (#1886). Nothing was applied: replacing the clip's own keyframes would
    /// lose them, and merging two tracks has no single right answer.
    #[error("clip {clip:?} already animates {property}, which the preset also animates")]
    PresetTrackConflict {
        /// The clip.
        clip: ClipId,
        /// The property both animate: `volume`, `pitch`, `opacity`, `x`, `y`,
        /// `scale` or `rotation`.
        property: &'static str,
    },
    /// The command at `index` of a [`Command::Batch`] failed, so the whole batch was
    /// rejected and nothing changed.
    ///
    /// A failure inside a nested batch nests this variant, so the error reads as a
    /// path from the outermost batch inward. [`EditError::root`] returns the failing
    /// sub-command's own error (#1885).
    ///
    /// The inner error is shown in the message rather than exposed as a `source`, so
    /// it is not printed twice when a host walks the error chain.
    #[error("command {index} of a batch failed: {error}")]
    InBatch {
        /// Position of the failing command within its batch, counted from 0.
        index: usize,
        /// Why that command failed.
        error: Box<EditError>,
    },
}

impl EditError {
    /// The error of the command that actually failed: `self`, or for
    /// [`EditError::InBatch`] the innermost error along its path.
    #[must_use]
    pub fn root(&self) -> &EditError {
        let mut error = self;
        while let EditError::InBatch { error: inner, .. } = error {
            error = inner;
        }
        error
    }
}

/// Applies `command` to `timeline`, returning a **new** [`Timeline`].
///
/// This is a pure function: `timeline` is not modified (it is borrowed
/// immutably), no I/O is performed, and no source is re-probed — an edit carries
/// the already-resolved canvas/fps. Invalid edits (an unknown track/clip id, zero
/// canvas, non-positive fps) return an [`EditError`] and change nothing. A
/// [`Command::Batch`] applies its sub-commands atomically: if any one fails, none
/// take effect.
///
/// # Errors
///
/// Returns [`EditError`] when the target track or clip id is not present, a
/// [`Command::SetCanvas`] / [`Command::SetFrameRate`] value is invalid, a
/// [`Command::SetClip`] value's id names a different clip, or a
/// [`Command::SplitClip`] point is outside the clip's span.
///
/// Returns [`EditError::TrackLocked`] when the edit would change a track whose
/// [`lock`](crate::Track::lock) flag is set, or a clip on one, or a clip grouped with
/// one. [`Command::SetTrackLock`] is accepted, because it releases the lock, and so
/// are the commands that leave a track's contents alone ([`Command::SetTrackMute`],
/// [`Command::SetTrackSolo`], [`Command::SetTrackEnabled`], [`Command::RenameTrack`]
/// and [`Command::MoveTrack`]).
pub fn apply(timeline: &Timeline, command: &Command) -> Result<Timeline, EditError> {
    // A locked track refuses the edit before anything is cloned or changed.
    // `Command::Batch` re-enters here per sub-command, so a batch is covered by this
    // one guard and stays atomic (#1805).
    if let Some(id) = locked_target(timeline, command) {
        return Err(EditError::TrackLocked { id });
    }
    // After the lock: a locked track refuses every edit before any other rule is
    // consulted, so an edit that is both locked out and cross-kind reports
    // the lock.
    if let Some((clip, track, kind)) = unservable_target(timeline, command) {
        return Err(EditError::ClipCannotServeTrack { clip, track, kind });
    }
    let mut next = timeline.clone();
    match command {
        Command::AddClip { track, clip } => {
            // Read the id before borrowing the track so the counter bump below
            // does not conflict with the mutable track borrow.
            let id = ClipId::from_raw(next.next_clip_id);
            let mut new_clip = (**clip).clone();
            new_clip.id = id;
            // A freshly added clip starts ungrouped; link it explicitly via
            // `GroupClips` (an incoming group id would be a stale, document-scoped
            // value, like the clip's own id which is re-stamped above).
            new_clip.group = None;
            // A caller-built clip may carry effects with UNSET (or stale) ids;
            // re-stamp them so effect ids stay document-unique and addressable.
            stamp_effect_ids(&mut new_clip, &mut next.next_effect_id);
            let tr =
                find_track_mut(&mut next, *track).ok_or(EditError::TrackNotFound { id: *track })?;
            tr.clips.push(new_clip);
            next.next_clip_id += 1;
        }
        Command::InsertClip { track, clip, at } => {
            insert_clip(&mut next, *track, clip, *at)?;
        }
        Command::OverwriteClip { track, clip, at } => {
            overwrite_clip(&mut next, *track, clip, *at)?;
        }
        Command::RemoveClip { clip } => {
            if !remove_clip(&mut next, *clip) {
                return Err(EditError::ClipNotFound { id: *clip });
            }
        }
        Command::MoveClip { clip, offset } => {
            move_clip(&mut next, *clip, *offset)?;
        }
        Command::MoveClipToBeat { clip, beat } => {
            // The beat's position from the timeline's own conversion, so this command and
            // `Timeline::position_of_beat` agree by construction rather than by
            // coincidence.
            let offset = next.position_of_beat(*beat).ok_or(EditError::NoTempo)?;
            move_clip(&mut next, *clip, offset)?;
        }
        Command::MoveClipToFrame { clip, frame } => {
            // The frame's position from the timeline's own conversion, so this command and
            // `Timeline::frame_at` agree by construction rather than by coincidence.
            let offset = next.position_of_frame(*frame);
            move_clip(&mut next, *clip, offset)?;
        }
        Command::TrimClip {
            clip,
            in_point,
            out_point,
        } => {
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            // Read the edges before writing them: the deltas the group follows are
            // this clip's change, expressed in timeline time.
            let (d_in, d_out) = trim_deltas(c, *in_point, *out_point);
            let group = c.group;
            // The addressed clip takes what the caller asked for, unclamped; only
            // the members it carries are clamped to what they can hold.
            set_in_point(c, *in_point);
            c.out_point = *out_point;
            if let Some(g) = group {
                for member in collect_group_ids(&next, g) {
                    if member == *clip {
                        continue;
                    }
                    if let Some(m) = find_clip_mut(&mut next, member) {
                        let (new_in, new_out) = trimmed_edges(m, d_in, d_out);
                        set_in_point(m, new_in);
                        m.out_point = new_out;
                    }
                }
            }
        }
        Command::SetClipProperty {
            clip,
            property: ClipProperty::Enabled(enabled),
        } => {
            let group = find_clip_mut(&mut next, *clip)
                .ok_or(EditError::ClipNotFound { id: *clip })?
                .group;
            let members = group.map_or_else(|| vec![*clip], |g| collect_group_ids(&next, g));
            for id in members {
                if let Some(c) = find_clip_mut(&mut next, id) {
                    c.enabled = *enabled;
                }
            }
        }
        Command::SetClipProperty { clip, property } => {
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            match property {
                // Match `Clip::with_opacity`, which clamps to the documented range.
                ClipProperty::Opacity(v) => c.opacity = v.clamp(0.0, 1.0),
                // Clamped like `Opacity` above: a non-positive speed has no
                // interpretation, and the edit path is where the model can refuse one
                // without changing an API that returns `Self` (#1816).
                ClipProperty::Speed(v) => c.speed = v.max(crate::MIN_SPEED),
                ClipProperty::BlendMode(v) => c.blend_mode = *v,
                ClipProperty::VolumeDb(v) => c.volume_db = *v,
                ClipProperty::Position { x, y } => {
                    c.x = *x;
                    c.y = *y;
                }
                // Handled with the rest of its group above.
                ClipProperty::Enabled(_) => {}
            }
        }
        Command::ReplaceSource { clip, source } => {
            for id in replace_targets(&next, *clip)? {
                if let Some(c) = find_clip_mut(&mut next, id) {
                    c.source = source.clone();
                    c.proxy = None;
                }
            }
        }
        Command::SetInterpretation {
            clip,
            interpretation,
        } => {
            if let Some(ratio) = interpretation.pixel_aspect_ratio
                && !ratio.is_positive()
            {
                return Err(EditError::InvalidPixelAspectRatio(ratio));
            }
            // A struct literal bypasses `FrameRateOverride::new`, and a rate of zero
            // would divide a clip's length by zero.
            if let Some(o) = interpretation.frame_rate {
                for rate in [o.file, o.read_as] {
                    if !rate.is_positive() {
                        return Err(EditError::InvalidFrameRate(rate));
                    }
                }
            }
            find_clip_mut(&mut next, *clip)
                .ok_or(EditError::ClipNotFound { id: *clip })?
                .interpretation = *interpretation;
        }
        Command::SetClip { clip, value } => {
            // Reject a patch built for a different clip; an unset value id is the
            // common case (the host built via `Clip::new`) and is accepted. This is
            // a caller error independent of whether the target exists, so it is
            // checked first.
            if value.id.is_set() && value.id != *clip {
                return Err(EditError::ClipIdMismatch {
                    expected: *clip,
                    found: value.id,
                });
            }
            // An effect id this clip already carries survives the patch, so a host
            // editing one field does not have every effect renumbered underneath it
            // (#1814). An UNSET id, or one from another clip or document, is minted
            // fresh: the first was never assigned, and the second would either
            // duplicate an id or collide with a later mint.
            let known: Vec<EffectId> = find_clip_mut(&mut next, *clip)
                .ok_or(EditError::ClipNotFound { id: *clip })?
                .effects
                .iter()
                .map(|e| e.id)
                .collect();
            let mut counter = next.next_effect_id;
            let mut new_value = (**value).clone();
            new_value.id = *clip; // preserve identity
            stamp_unknown_effect_ids(&mut new_value, &known, &mut counter);
            let target =
                find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            *target = new_value;
            next.next_effect_id = counter;
        }
        Command::SplitClip { clip, at } => {
            let group = find_clip_mut(&mut next, *clip)
                .ok_or(EditError::ClipNotFound { id: *clip })?
                .group;
            // The right halves are linked to each other rather than to the left
            // ones, so razoring a group does not leave one group spanning both
            // sides of the cut, where moving either half would drag the other
            // An ungrouped clip's halves stay ungrouped.
            let right_group = group.map(|_| GroupId::from_raw(next.next_group_id));
            // The addressed clip is razored first, so a cut outside its span still
            // fails with `SplitOutOfRange` and leaves the timeline untouched.
            if !split_one(&mut next, *clip, *at, right_group) {
                return Err(EditError::SplitOutOfRange {
                    clip: *clip,
                    at: *at,
                });
            }
            if let Some(g) = group {
                // A member the cut does not cross keeps its single clip: a group
                // whose members are not aligned is still editable.
                for member in collect_group_ids(&next, g) {
                    if member != *clip {
                        split_one(&mut next, member, *at, right_group);
                    }
                }
                next.next_group_id += 1;
            }
        }
        Command::MoveClipToTrack { clip, to, offset } => {
            // Verify the destination exists before removing the clip, so a bad
            // target leaves the timeline unchanged.
            if find_track_mut(&mut next, *to).is_none() {
                return Err(EditError::TrackNotFound { id: *to });
            }
            let mut moved =
                take_clip(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            let old_offset = moved.offset;
            let group = moved.group;
            moved.offset = *offset;
            // Re-resolve the destination after the take (borrows/indices changed).
            find_track_mut(&mut next, *to)
                .ok_or(EditError::TrackNotFound { id: *to })?
                .clips
                .push(moved);
            // Linked members keep A/V sync: they shift by the same offset delta but
            // stay on their own tracks (only the addressed clip changes track).
            if let Some(g) = group {
                shift_group_offsets(&mut next, g, *clip, old_offset, *offset);
            }
        }
        Command::RippleDelete { clip } => {
            // A grouped ripple-delete removes every linked member (each closing the
            // gap on its own track); an ungrouped one removes just this clip.
            let group = find_clip_mut(&mut next, *clip)
                .ok_or(EditError::ClipNotFound { id: *clip })?
                .group;
            let targets: Vec<ClipId> = match group {
                Some(g) => collect_group_ids(&next, g),
                None => vec![*clip],
            };
            for target in targets {
                ripple_delete_one(&mut next, target);
            }
        }
        Command::RippleDeleteRange { clip, start, end } => {
            let addressed =
                find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            if !range_within(addressed, *start, *end) {
                return Err(EditError::RangeOutOfClip {
                    clip: *clip,
                    start: *start,
                    end: *end,
                });
            }
            let group = addressed.group;
            let right_group = group.map(|_| GroupId::from_raw(next.next_group_id));
            let targets = match group {
                Some(g) => collect_group_ids(&next, g),
                None => vec![*clip],
            };
            // Which members the range crosses is decided on the timeline as it was:
            // closing the gap on a track moves the members after it, and a member
            // moved into the range would otherwise be cut as well. The crossed ones
            // are then cut latest first, and each track closes its gap once.
            let mut crossed: Vec<(ClipId, Duration, Option<TrackId>)> = targets
                .into_iter()
                .filter_map(|id| {
                    let c = clip_of(&next, id)?;
                    range_crosses(c, *start, *end)
                        .then(|| (id, c.offset, holder_of(&next, id).map(|tr| tr.id)))
                })
                .collect();
            crossed.sort_by_key(|c| std::cmp::Reverse(c.1));
            let mut shifted: Vec<TrackId> = Vec::new();
            for (target, _, track) in crossed {
                let shift_track = track.is_none_or(|t| !shifted.contains(&t));
                if let Some(t) = track {
                    shifted.push(t);
                }
                ripple_delete_range_one(&mut next, target, *start, *end, right_group, shift_track);
            }
            if group.is_some() {
                next.next_group_id += 1;
            }
        }
        Command::RippleTrim {
            clip,
            in_point,
            out_point,
        } => {
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            let (d_in, d_out) = trim_deltas(c, *in_point, *out_point);
            let group = c.group;
            ripple_trim_one(&mut next, *clip, *in_point, *out_point);
            // Each member ripples its own track, so a linked pair stays aligned
            // after both tracks close their gaps.
            if let Some(g) = group {
                for member in collect_group_ids(&next, g) {
                    if member == *clip {
                        continue;
                    }
                    let Some(m) = find_clip_mut(&mut next, member) else {
                        continue;
                    };
                    let (new_in, new_out) = trimmed_edges(m, d_in, d_out);
                    ripple_trim_one(&mut next, member, new_in, new_out);
                }
            }
        }
        Command::GroupClips { clips } => {
            if !clips.is_empty() {
                let g = GroupId::from_raw(next.next_group_id);
                // Assign in one pass; a missing clip returns Err, dropping the
                // cloned `next` so the input timeline is unchanged (atomic).
                for id in clips {
                    find_clip_mut(&mut next, *id)
                        .ok_or(EditError::ClipNotFound { id: *id })?
                        .group = Some(g);
                }
                next.next_group_id += 1;
            }
        }
        Command::UngroupClips { clip } => {
            let group = find_clip_mut(&mut next, *clip)
                .ok_or(EditError::ClipNotFound { id: *clip })?
                .group;
            if let Some(g) = group {
                for c in all_clips_mut(&mut next) {
                    if c.group == Some(g) {
                        c.group = None;
                    }
                }
            }
        }
        Command::AddTrack { kind } => {
            let id = TrackId::from_raw(next.next_track_id);
            let mut tr = Track::new(Vec::new());
            tr.id = id;
            tracks_mut(&mut next, *kind).push(tr);
            next.next_track_id += 1;
        }
        Command::RemoveTrack { track } => {
            if !remove_track(&mut next, *track) {
                return Err(EditError::TrackNotFound { id: *track });
            }
        }
        Command::AddMarker { marker } => {
            let mut marker = marker.clone();
            marker.id = MarkerId::from_raw(next.next_marker_id);
            next.markers.push(marker);
            next.next_marker_id += 1;
        }
        Command::RemoveMarker { marker } => {
            let before = next.markers.len();
            next.markers.retain(|m| m.id != *marker);
            if next.markers.len() == before {
                return Err(EditError::MarkerNotFound { id: *marker });
            }
        }
        Command::MoveMarker { marker, pts } => {
            let m = next
                .markers
                .iter_mut()
                .find(|m| m.id == *marker)
                .ok_or(EditError::MarkerNotFound { id: *marker })?;
            m.pts = *pts;
        }
        Command::SetCanvas { width, height } => {
            if *width == 0 || *height == 0 {
                return Err(EditError::InvalidCanvas {
                    width: *width,
                    height: *height,
                });
            }
            next.canvas_width = *width;
            next.canvas_height = *height;
            next.canvas_explicit = true;
        }
        Command::SetFrameRate { rate } => {
            // `Rational::is_positive` is `num > 0 && den > 0`, so one call covers every
            // degenerate ratio, including the zero denominator that `as_f64` would
            // report as infinity (#1947). The predicate this replaced was
            // `is_positive_finite`, which stays for `speed` (still a decimal).
            if !rate.is_positive() {
                return Err(EditError::InvalidFrameRate(*rate));
            }
            next.frame_rate = *rate;
        }
        Command::AddEffect { clip, kind } => {
            // Reserve a fresh id before the mutable clip borrow (as `AddClip` does).
            let id = EffectId::from_raw(next.next_effect_id);
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            c.effects.push(ClipEffect {
                id,
                enabled: true,
                kind: kind.clone(),
            });
            next.next_effect_id += 1;
        }
        Command::ApplyPreset { clip, preset } => {
            let first_id = next.next_effect_id;
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            let offset = c.offset;
            // Refused before anything changes, so a conflict leaves the clip whole.
            for (property, track, existing) in preset.automation_at(c, offset) {
                if track.is_some() && existing.is_some() {
                    return Err(EditError::PresetTrackConflict {
                        clip: *clip,
                        property,
                    });
                }
            }
            for (_, track, existing) in preset.automation_at(c, offset) {
                if track.is_some() {
                    *existing = track;
                }
            }
            let kinds = preset.effects_at(offset);
            let added = kinds.len() as u64;
            for (n, (kind, enabled)) in kinds
                .into_iter()
                .zip(preset.effects.iter().map(|e| e.enabled))
                .enumerate()
            {
                c.effects.push(ClipEffect {
                    id: EffectId::from_raw(first_id + n as u64),
                    enabled,
                    kind,
                });
            }
            next.next_effect_id += added;
        }
        Command::RemoveEffect { clip, effect } => {
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            let idx = c.effects.iter().position(|e| e.id == *effect).ok_or(
                EditError::EffectNotFound {
                    clip: *clip,
                    id: *effect,
                },
            )?;
            c.effects.remove(idx);
        }
        Command::SetEffectKind { clip, effect, kind } => {
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            let e = c.effects.iter_mut().find(|e| e.id == *effect).ok_or(
                EditError::EffectNotFound {
                    clip: *clip,
                    id: *effect,
                },
            )?;
            e.kind = kind.clone();
        }
        Command::SetEffectEnabled {
            clip,
            effect,
            enabled,
        } => {
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            let e = c.effects.iter_mut().find(|e| e.id == *effect).ok_or(
                EditError::EffectNotFound {
                    clip: *clip,
                    id: *effect,
                },
            )?;
            e.enabled = *enabled;
        }
        Command::ReorderEffects { clip, order } => {
            let c = find_clip_mut(&mut next, *clip).ok_or(EditError::ClipNotFound { id: *clip })?;
            // `order` must be a permutation of the current effect ids. Draining the
            // taken list as we consume `order` rejects unknown ids and duplicates
            // (a second reference finds nothing left); a non-empty remainder means
            // `order` omitted some effect. Any failure returns before assigning, so
            // the discarded `next` leaves the input timeline unchanged.
            let mut remaining = std::mem::take(&mut c.effects);
            let mut reordered = Vec::with_capacity(order.len());
            for id in order {
                let pos = remaining.iter().position(|e| e.id == *id).ok_or(
                    EditError::EffectNotFound {
                        clip: *clip,
                        id: *id,
                    },
                )?;
                reordered.push(remaining.remove(pos));
            }
            if let Some(leftover) = remaining.first() {
                return Err(EditError::EffectNotFound {
                    clip: *clip,
                    id: leftover.id,
                });
            }
            c.effects = reordered;
        }
        Command::SetTrackLock { track, lock } => {
            find_track_mut(&mut next, *track)
                .ok_or(EditError::TrackNotFound { id: *track })?
                .lock = *lock;
        }
        Command::SetTrackMute { track, mute } => {
            find_track_mut(&mut next, *track)
                .ok_or(EditError::TrackNotFound { id: *track })?
                .mute = *mute;
        }
        Command::SetTrackSolo { track, solo } => {
            find_track_mut(&mut next, *track)
                .ok_or(EditError::TrackNotFound { id: *track })?
                .solo = *solo;
        }
        Command::SetTrackEnabled { track, enabled } => {
            find_track_mut(&mut next, *track)
                .ok_or(EditError::TrackNotFound { id: *track })?
                .enabled = *enabled;
        }
        Command::RenameTrack { track, name } => {
            find_track_mut(&mut next, *track)
                .ok_or(EditError::TrackNotFound { id: *track })?
                .name
                .clone_from(name);
        }
        Command::MoveTrack { track, index } => {
            let list = if next.video_tracks.iter().any(|t| t.id == *track) {
                &mut next.video_tracks
            } else {
                &mut next.audio_tracks
            };
            let from = list
                .iter()
                .position(|t| t.id == *track)
                .ok_or(EditError::TrackNotFound { id: *track })?;
            let moved = list.remove(from);
            let to = (*index).min(list.len());
            list.insert(to, moved);
        }
        Command::Batch(commands) => {
            // Apply each sub-command to the accumulating timeline. On failure `?`
            // returns and `next` is dropped, so the input timeline is unchanged
            // (the batch is atomic). The id counters carry forward through `next`.
            // The failure is wrapped with its position, so a caller can tell which
            // command was refused; a nested batch wraps again, giving a path.
            for (index, command) in commands.iter().enumerate() {
                next = apply(&next, command).map_err(|error| EditError::InBatch {
                    index,
                    error: Box::new(error),
                })?;
            }
        }
    }
    Ok(next)
}

/// Stamps fresh, never-reused document ids onto a clip's effects, advancing
/// `next_id`. Used when a clip enters the document (`AddClip`) or a fresh clip is
/// created from an existing one (`SplitClip`'s right half), so effect ids stay
/// document-unique even for caller-built or cloned effects.
fn stamp_effect_ids(clip: &mut Clip, next_id: &mut u64) {
    for effect in &mut clip.effects {
        effect.id = EffectId::from_raw(*next_id);
        *next_id += 1;
    }
}

/// Mints ids for the effects of `clip` that this document does not already know,
/// leaving the ones it does alone.
///
/// `known` is what the clip being replaced was carrying. An id in it survives, so a
/// host that sends a clip back through [`Command::SetClip`] keeps the ids its effect
/// panel and undo entries are bound to (#1814).
///
/// Anything else is minted fresh: `EffectId::UNSET` because it was never assigned,
/// and an id from another clip or another document because keeping it would put two
/// effects under one id, and because a value above `next_id` would collide with a
/// later mint.
fn stamp_unknown_effect_ids(clip: &mut Clip, known: &[EffectId], next_id: &mut u64) {
    // An id survives once. A patch can carry the same known id twice — a host that
    // duplicates an effect row clones the struct, id included — and keeping both
    // would put two effects under one id, which ids exist to prevent.
    let mut kept: Vec<EffectId> = Vec::new();
    for effect in &mut clip.effects {
        if known.contains(&effect.id) && !kept.contains(&effect.id) {
            kept.push(effect.id);
            continue;
        }
        effect.id = EffectId::from_raw(*next_id);
        *next_id += 1;
    }
}

fn tracks_mut(timeline: &mut Timeline, kind: TrackKind) -> &mut Vec<Track> {
    match kind {
        TrackKind::Video => &mut timeline.video_tracks,
        TrackKind::Audio => &mut timeline.audio_tracks,
    }
}

/// The locked track this command would change, if any.
///
/// `None` when the command changes no track, changes only unlocked ones, or is one a
/// locked track still accepts: [`Command::SetTrackLock`], which is how the lock is
/// released, and the track-level flags, name and order, which leave its contents
/// alone.
///
/// A clip-addressed command resolves the clip's own track. The commands that carry a
/// grouped edit to the rest of the group resolve the members' tracks too:
/// a linked pair half-edited because one side was locked would break the very sync
/// the group exists to protect.
fn locked_target(timeline: &Timeline, command: &Command) -> Option<TrackId> {
    let locked_track = |id: TrackId| locked_id(timeline, id);
    let locked_clip = |clip: ClipId| locked_holder(timeline, clip);
    let locked_group = |clip: ClipId| {
        let group = clip_of(timeline, clip)?.group;
        let members = group.map_or_else(|| vec![clip], |g| collect_group_ids(timeline, g));
        members.into_iter().find_map(locked_clip)
    };
    match command {
        // Clip edits that carry to the rest of the group.
        Command::MoveClip { clip, .. }
        | Command::MoveClipToBeat { clip, .. }
        | Command::MoveClipToFrame { clip, .. }
        | Command::TrimClip { clip, .. }
        | Command::RippleTrim { clip, .. }
        | Command::SplitClip { clip, .. }
        | Command::RippleDelete { clip }
        | Command::RippleDeleteRange { clip, .. }
        // Not a propagating edit, but it clears `group` on every member, so the
        // members' tracks are what it actually writes to.
        | Command::UngroupClips { clip } => locked_group(*clip),
        Command::MoveClipToTrack { clip, to, .. } => {
            locked_group(*clip).or_else(|| locked_track(*to))
        }
        // Turning a clip on or off carries to its group.
        Command::SetClipProperty {
            clip,
            property: ClipProperty::Enabled(_),
        } => locked_group(*clip),
        // So does a replacement, to the members that play the same file.
        Command::ReplaceSource { clip, .. } => replace_targets(timeline, *clip)
            .ok()?
            .into_iter()
            .find_map(locked_clip),
        // Clip edits that stop at the clip they name.
        Command::RemoveClip { clip }
        | Command::SetClipProperty { clip, .. }
        | Command::SetClip { clip, .. }
        | Command::SetInterpretation { clip, .. }
        | Command::AddEffect { clip, .. }
        | Command::ApplyPreset { clip, .. }
        | Command::RemoveEffect { clip, .. }
        | Command::SetEffectKind { clip, .. }
        | Command::SetEffectEnabled { clip, .. }
        | Command::ReorderEffects { clip, .. } => locked_clip(*clip),
        Command::GroupClips { clips } => clips.iter().copied().find_map(locked_clip),
        // Track edits.
        Command::AddClip { track, .. }
        | Command::OverwriteClip { track, .. }
        | Command::RemoveTrack { track } => locked_track(*track),
        // An insert moves or cuts whatever ends after `at`, on every track.
        Command::InsertClip { track, at, .. } => {
            locked_track(*track).or_else(|| locked_after(timeline, *at))
        }
        // A locked track still accepts this one, and the rest name no track: adding a
        // track, the markers, the canvas and the frame rate. `Batch` is covered by the
        // guard re-entering `apply` for each sub-command.
        Command::SetTrackLock { .. }
        // Track-level flags, the name and the order leave the track's contents as
        // they are, which is what the lock protects.
        | Command::SetTrackMute { .. }
        | Command::SetTrackSolo { .. }
        | Command::SetTrackEnabled { .. }
        | Command::RenameTrack { .. }
        | Command::MoveTrack { .. }
        | Command::AddTrack { .. }
        | Command::AddMarker { .. }
        | Command::RemoveMarker { .. }
        | Command::MoveMarker { .. }
        | Command::SetCanvas { .. }
        | Command::SetFrameRate { .. }
        | Command::Batch(_) => None,
    }
}

/// `Some(id)` when the track with `id` is locked.
fn locked_id(timeline: &Timeline, id: TrackId) -> Option<TrackId> {
    timeline
        .video_tracks
        .iter()
        .chain(timeline.audio_tracks.iter())
        .find(|tr| tr.id == id)
        .filter(|tr| tr.lock)
        .map(|tr| tr.id)
}

/// `Some(id)` of a locked track holding a clip that ends after `at`, or whose end
/// is unknown: the clips an insert at `at` would move or cut.
fn locked_after(timeline: &Timeline, at: Duration) -> Option<TrackId> {
    timeline
        .video_tracks
        .iter()
        .chain(timeline.audio_tracks.iter())
        .filter(|tr| tr.lock)
        .find(|tr| {
            tr.clips
                .iter()
                .any(|c| clip_footprint(c).is_none_or(|f| c.offset + f > at))
        })
        .map(|tr| tr.id)
}

/// `Some(id)` when the track holding `clip` is locked.
fn locked_holder(timeline: &Timeline, clip: ClipId) -> Option<TrackId> {
    timeline
        .video_tracks
        .iter()
        .chain(timeline.audio_tracks.iter())
        .find(|tr| tr.clips.iter().any(|c| c.id == clip))
        .filter(|tr| tr.lock)
        .map(|tr| tr.id)
}

/// The clip and destination of an edit that would put a source on a track it cannot
/// serve, or `None` when the edit does not place a clip anywhere new.
///
/// Three commands can create the pair: [`Command::AddClip`] places a caller-built
/// clip on a named track, [`Command::MoveClipToTrack`] carries an existing clip to
/// another one, and [`Command::SetClip`] replaces a clip's value in place, source
/// included. Every other command either cannot change which source sits on which
/// track, or is [`Command::Batch`], which the guard covers by [`apply`] re-entering
/// for each sub-command. Only the I/O-free half of the rule is decided here.
fn unservable_target(
    timeline: &Timeline,
    command: &Command,
) -> Option<(ClipId, TrackId, TrackKind)> {
    let refuse = |clip: ClipId, track: TrackId, source: &ClipSource| {
        let kind = timeline.track_kind(track)?;
        (!source.serves_track_kind(kind)).then_some((clip, track, kind))
    };
    match command {
        // The clip is the command's own, so it is reported as the caller holds it.
        // Predicting the id `apply` would have minted would name a clip that does not
        // exist and never will, and that a later successful add would give to someone
        // else.
        Command::AddClip { track, clip }
        | Command::InsertClip { track, clip, .. }
        | Command::OverwriteClip { track, clip, .. } => refuse(clip.id, *track, &clip.source),
        Command::MoveClipToTrack { clip, to, .. } => {
            refuse(*clip, *to, &clip_of(timeline, *clip)?.source)
        }
        // The patch may change the source under a clip that is not moving, so the
        // track is wherever the target already lives.
        Command::SetClip { clip, value } => {
            refuse(*clip, holder_of(timeline, *clip)?.id, &value.source)
        }
        Command::ReplaceSource { clip, source } => replace_targets(timeline, *clip)
            .ok()?
            .into_iter()
            .find_map(|id| refuse(id, holder_of(timeline, id)?.id, source)),
        _ => None,
    }
}

/// The clips a [`Command::ReplaceSource`] on `clip` replaces: the clip, and each
/// member of its group that plays the same file (#1894).
fn replace_targets(timeline: &Timeline, clip: ClipId) -> Result<Vec<ClipId>, EditError> {
    let target = clip_of(timeline, clip).ok_or(EditError::ClipNotFound { id: clip })?;
    let (Some(group), Some(path)) = (target.group, target.source_path()) else {
        return Ok(vec![clip]);
    };
    Ok(collect_group_ids(timeline, group)
        .into_iter()
        .filter(|&id| id == clip || clip_of(timeline, id).and_then(Clip::source_path) == Some(path))
        .collect())
}

/// The track that holds the clip with `id`, read-only.
fn holder_of(timeline: &Timeline, id: ClipId) -> Option<&Track> {
    timeline
        .video_tracks
        .iter()
        .chain(timeline.audio_tracks.iter())
        .find(|tr| tr.clips.iter().any(|c| c.id == id))
}

/// The clip with `id`, read-only.
pub(crate) fn clip_of(timeline: &Timeline, id: ClipId) -> Option<&Clip> {
    timeline
        .video_tracks
        .iter()
        .chain(timeline.audio_tracks.iter())
        .flat_map(|tr| tr.clips.iter())
        .find(|c| c.id == id)
}

/// Finds the track with `id` in either list (video then audio).
fn find_track_mut(timeline: &mut Timeline, id: TrackId) -> Option<&mut Track> {
    if let Some(tr) = timeline.video_tracks.iter_mut().find(|tr| tr.id == id) {
        return Some(tr);
    }
    timeline.audio_tracks.iter_mut().find(|tr| tr.id == id)
}

/// Finds the clip with `id` anywhere in the document (video then audio tracks).
fn find_clip_mut(timeline: &mut Timeline, id: ClipId) -> Option<&mut Clip> {
    for tr in &mut timeline.video_tracks {
        if let Some(c) = tr.clips.iter_mut().find(|c| c.id == id) {
            return Some(c);
        }
    }
    for tr in &mut timeline.audio_tracks {
        if let Some(c) = tr.clips.iter_mut().find(|c| c.id == id) {
            return Some(c);
        }
    }
    None
}

/// Removes the clip with `id` from whichever track holds it. Returns whether a
/// clip was removed.
fn remove_clip(timeline: &mut Timeline, id: ClipId) -> bool {
    for tr in timeline
        .video_tracks
        .iter_mut()
        .chain(timeline.audio_tracks.iter_mut())
    {
        if let Some(pos) = tr.clips.iter().position(|c| c.id == id) {
            tr.clips.remove(pos);
            return true;
        }
    }
    false
}

/// Removes the track with `id` from whichever list holds it. Returns whether a
/// track was removed.
fn remove_track(timeline: &mut Timeline, id: TrackId) -> bool {
    if let Some(pos) = timeline.video_tracks.iter().position(|tr| tr.id == id) {
        timeline.video_tracks.remove(pos);
        return true;
    }
    if let Some(pos) = timeline.audio_tracks.iter().position(|tr| tr.id == id) {
        timeline.audio_tracks.remove(pos);
        return true;
    }
    false
}

/// Finds the track list holding the clip with `id` and the clip's index in it.
fn find_clip_track_mut(timeline: &mut Timeline, id: ClipId) -> Option<(&mut Vec<Clip>, usize)> {
    for track in &mut timeline.video_tracks {
        if let Some(idx) = track.clips.iter().position(|c| c.id == id) {
            return Some((&mut track.clips, idx));
        }
    }
    for track in &mut timeline.audio_tracks {
        if let Some(idx) = track.clips.iter().position(|c| c.id == id) {
            return Some((&mut track.clips, idx));
        }
    }
    None
}

/// Iterates every clip in the document (video tracks then audio tracks), mutably.
fn all_clips_mut(timeline: &mut Timeline) -> impl Iterator<Item = &mut Clip> {
    timeline
        .video_tracks
        .iter_mut()
        .chain(timeline.audio_tracks.iter_mut())
        .flat_map(|tr| tr.clips.iter_mut())
}

/// Collects the ids of every clip linked into `group`.
fn collect_group_ids(timeline: &Timeline, group: GroupId) -> Vec<ClipId> {
    timeline
        .video_tracks
        .iter()
        .chain(timeline.audio_tracks.iter())
        .flat_map(|tr| tr.clips.iter())
        .filter(|c| c.group == Some(group))
        .map(|c| c.id)
        .collect()
}

/// The timeline-time change of one trim edge, in seconds, or `None` when it cannot
/// be expressed.
///
/// An unset in-point is exactly the start of the file, so an in-point edge always
/// yields a value. An unset out-point means "to end of file", a position `apply`
/// cannot know because it performs no I/O, so an out-point that is unset before or
/// after the trim yields `None` and does not propagate.
///
/// The source advances `speed` times as fast as the timeline, so dividing by it
/// turns a source-time change into the timeline-time change a viewer sees. `speed`
/// is floored the way [`clip_footprint`] floors it, so a degenerate value cannot
/// produce an unbounded delta.
fn edge_delta_secs(old: Option<Duration>, new: Option<Duration>, speed: f64) -> Option<f64> {
    Some((new?.as_secs_f64() - old?.as_secs_f64()) / speed.max(0.01))
}

/// The timeline-time change a trim makes to a clip's two edges.
///
/// This is what a group follows: the addressed clip's change, not its new values,
/// mirroring `shift_group_offsets` carrying an offset delta.
fn trim_deltas(
    clip: &Clip,
    in_point: Option<Duration>,
    out_point: Option<Duration>,
) -> (Option<f64>, Option<f64>) {
    let speed = clip.playback_rate();
    let old_in = clip.in_point.unwrap_or(Duration::ZERO);
    let new_in = in_point.unwrap_or(Duration::ZERO);
    if clip.speed_track.is_some() {
        // A ramp's edges move by the time its curve takes to consume the change,
        // measured from the clip's start, where the curve is anchored (#1874).
        let d_in = signed_timeline(clip, new_in.as_secs_f64() - old_in.as_secs_f64());
        let span = |out: Option<Duration>| {
            Some(clip.timeline_elapsed(out?.as_secs_f64() - old_in.as_secs_f64()))
        };
        let d_out = span(out_point)
            .zip(span(clip.out_point))
            .map(|(n, o)| n - o);
        return (Some(d_in), d_out);
    }
    (
        edge_delta_secs(Some(old_in), Some(new_in), speed),
        edge_delta_secs(clip.out_point, out_point, speed),
    )
}

/// One linked member's edges after a group trim's timeline-time deltas.
///
/// The deltas are converted back through this member's own `speed`, so members that
/// run at different rates keep their timeline edges together. The member
/// is clamped rather than refused: `apply` cannot see source lengths, so the only
/// clamps available are `in >= 0` and `out >= in`, and a member that runs out of
/// material is the one place a grouped trim loses sync.
fn trimmed_edges(
    clip: &Clip,
    d_in: Option<f64>,
    d_out: Option<f64>,
) -> (Option<Duration>, Option<Duration>) {
    if clip.speed_track.is_some() {
        return ramped_edges(clip, d_in, d_out);
    }
    let speed = clip.playback_rate().max(0.01);
    // An edge the trim did not move is left exactly as it was, unset included: a
    // member must not gain an explicit window from an edit that changed nothing,
    // because `Clip::duration` reads an unset edge as "unknown" and a footprint
    // appearing out of nowhere would move later clips on a ripple.
    let shifted = |edge: Duration, delta: Option<f64>| -> Option<Duration> {
        let delta = delta.filter(|d| *d != 0.0)?;
        Duration::try_from_secs_f64((edge.as_secs_f64() + delta * speed).max(0.0)).ok()
    };
    // The in-point is read as zero when unset, matching `split_clip`, so trimming the
    // head of a group reaches a member that carries no explicit in-point.
    let new_in = shifted(clip.in_point.unwrap_or(Duration::ZERO), d_in).or(clip.in_point);
    let new_out = clip
        .out_point
        .and_then(|out| shifted(out, d_out))
        .or(clip.out_point);
    // Keep the window the right way round by pulling the in-point back, never by
    // pushing the out-point out: `apply` cannot see the source, so moving an
    // out-point beyond where the trim put it would claim material that may not
    // exist, while an in-point at the out-point is merely an empty window.
    let new_in = match (new_in, new_out) {
        (Some(i), Some(o)) if i > o => Some(o),
        (i, _) => i,
    };
    (new_in, new_out)
}

/// Moves `clip`'s in-point to `in_point`, and a speed curve with it (#1874).
///
/// The curve is anchored at the clip's start, so cutting the head away would replay
/// the curve on later material. It is cut where the removed source ended, the way a
/// split cuts it, so the material kept plays at the speeds it had. Extending the head
/// moves the curve later by the time the new material takes at the curve's first rate.
fn set_in_point(clip: &mut Clip, in_point: Option<Duration>) {
    let old = clip.in_point.unwrap_or(Duration::ZERO).as_secs_f64();
    let new = in_point.unwrap_or(Duration::ZERO).as_secs_f64();
    if clip.speed_track.is_some() && (new - old).abs() > 0.0 {
        let by = signed_timeline(clip, new - old);
        let track = clip.speed_track.take().unwrap_or_default();
        clip.speed_track = Duration::try_from_secs_f64(by.abs()).ok().map(|d| {
            if by > 0.0 {
                crate::time_remap::curve_from(&track, d)
            } else {
                crate::preset::moved(&track, d, true)
            }
        });
    }
    clip.in_point = in_point;
}

/// The timeline time a ramped clip takes to consume `source` seconds from its start,
/// negative for a negative change. Material before the start plays at the curve's
/// first rate, as a curve holds its first value before its first keyframe.
fn signed_timeline(clip: &Clip, source: f64) -> f64 {
    if source >= 0.0 {
        return clip.timeline_elapsed(source);
    }
    let first = clip.source_elapsed(1e-6) / 1e-6;
    -(source.abs() / first.max(crate::MIN_SPEED))
}

/// [`trimmed_edges`] for a member with a speed curve: each timeline delta is turned
/// back into source time through the member's own curve (#1874).
fn ramped_edges(
    clip: &Clip,
    d_in: Option<f64>,
    d_out: Option<f64>,
) -> (Option<Duration>, Option<Duration>) {
    let old_in = clip.in_point.unwrap_or(Duration::ZERO).as_secs_f64();
    let secs = |s: f64| Duration::try_from_secs_f64(s.max(0.0)).ok();
    let new_in = d_in
        .filter(|d| *d != 0.0)
        .and_then(|d| secs(old_in + clip.source_elapsed(d.abs()).copysign(d)))
        .or(clip.in_point);
    let new_out = clip
        .out_point
        .and_then(|out| {
            let d = d_out.filter(|d| *d != 0.0)?;
            let span = clip.timeline_elapsed(out.as_secs_f64() - old_in) + d;
            secs(old_in + clip.source_elapsed(span.max(0.0)))
        })
        .or(clip.out_point);
    let new_in = match (new_in, new_out) {
        (Some(i), Some(o)) if i > o => Some(o),
        (i, _) => i,
    };
    (new_in, new_out)
}

/// Trims the clip with `id` and closes or opens the gap on its own track.
///
/// Extracted from [`Command::RippleTrim`] so a grouped ripple trim can run it once
/// per member: each member ripples the track it sits on, which is what keeps a
/// linked pair aligned after the gap closes on both.
fn ripple_trim_one(
    timeline: &mut Timeline,
    id: ClipId,
    in_point: Option<Duration>,
    out_point: Option<Duration>,
) {
    let Some((clips, idx)) = find_clip_track_mut(timeline, id) else {
        return;
    };
    let clip_offset = clips[idx].offset;
    let old_footprint = clip_footprint(&clips[idx]);
    set_in_point(&mut clips[idx], in_point);
    clips[idx].out_point = out_point;
    let new_footprint = clip_footprint(&clips[idx]);
    // Shift later same-track clips by the change in footprint: shrink pulls them
    // left (closes the gap), grow pushes them right. Only when both footprints are
    // known (as `RippleDelete` requires a known footprint).
    if let (Some(old), Some(new)) = (old_footprint, new_footprint) {
        for c in clips.iter_mut() {
            if c.offset > clip_offset {
                c.offset = if new >= old {
                    c.offset.saturating_add(new.saturating_sub(old))
                } else {
                    c.offset.saturating_sub(old.saturating_sub(new))
                };
            }
        }
    }
}

/// Shifts every member of `group` except `except` by the offset delta `new - old`
/// (saturating), so the group keeps its relative timing when one member moves.
/// Places `clip` at `offset`, carrying its group.
///
/// Shared by [`Command::MoveClip`] and [`Command::MoveClipToFrame`] so the group
/// propagation has one implementation: a frame-addressed move that forgot to carry linked
/// members would be a silently different command rather than the same one in another unit
/// (#1827).
fn move_clip(next: &mut Timeline, clip: ClipId, offset: Duration) -> Result<(), EditError> {
    let c = find_clip_mut(next, clip).ok_or(EditError::ClipNotFound { id: clip })?;
    let old_offset = c.offset;
    let group = c.group;
    c.offset = offset;
    // A grouped move carries the linked members by the same offset delta, in this one
    // `apply` (so it is a single undo step).
    if let Some(g) = group {
        shift_group_offsets(next, g, clip, old_offset, offset);
    }
    Ok(())
}

fn shift_group_offsets(
    timeline: &mut Timeline,
    group: GroupId,
    except: ClipId,
    old: Duration,
    new: Duration,
) {
    for c in all_clips_mut(timeline) {
        if c.id != except && c.group == Some(group) {
            c.offset = if new >= old {
                c.offset.saturating_add(new.saturating_sub(old))
            } else {
                c.offset.saturating_sub(old.saturating_sub(new))
            };
        }
    }
}

/// Removes the clip with `id` and closes the gap on its track: later same-track
/// clips shift left by the removed clip's timeline footprint. No-op when the clip
/// is absent or its footprint is unknown (a plain remove, no shift).
fn ripple_delete_one(timeline: &mut Timeline, clip: ClipId) {
    let Some((clips, idx)) = find_clip_track_mut(timeline, clip) else {
        return;
    };
    let removed_offset = clips[idx].offset;
    let footprint = clip_footprint(&clips[idx]);
    clips.remove(idx);
    if let Some(shift) = footprint {
        for c in clips.iter_mut() {
            if c.offset > removed_offset {
                c.offset = c.offset.saturating_sub(shift);
            }
        }
    }
}

/// The timeline length of a clip to be placed, or `None` when it is unknown or zero.
fn placement_length(clip: &Clip) -> Option<Duration> {
    clip_footprint(clip).filter(|f| !f.is_zero())
}

/// A caller-built clip made ready to enter the document: a fresh id, fresh effect
/// ids, no group, placed at `at`. As [`Command::AddClip`] does it.
fn placed_clip(timeline: &mut Timeline, clip: &Clip, at: Duration) -> Clip {
    let mut placed = clip.clone();
    placed.id = ClipId::from_raw(timeline.next_clip_id);
    timeline.next_clip_id += 1;
    placed.group = None;
    placed.offset = at;
    stamp_effect_ids(&mut placed, &mut timeline.next_effect_id);
    placed
}

/// [`Command::InsertClip`]: opens a gap of the clip's length at `at` on every track
/// and places the clip in it on `track`.
///
/// Each clip is classified from its own position before anything moves:
/// at or after `at` it moves; straddling `at` it is cut and its right piece moves;
/// otherwise it stays.
fn insert_clip(
    timeline: &mut Timeline,
    track: TrackId,
    clip: &Clip,
    at: Duration,
) -> Result<(), EditError> {
    let length = placement_length(clip).ok_or(EditError::PlacementLengthUnknown)?;
    if find_track_mut(timeline, track).is_none() {
        return Err(EditError::TrackNotFound { id: track });
    }
    let mut next_clip = timeline.next_clip_id;
    let mut next_effect = timeline.next_effect_id;
    let mut next_group = timeline.next_group_id;
    // One new group per group that has a member cut, so its right pieces stay linked
    // to each other and not to the left ones.
    let mut regrouped: Vec<(GroupId, GroupId)> = Vec::new();
    for tr in timeline
        .video_tracks
        .iter_mut()
        .chain(timeline.audio_tracks.iter_mut())
    {
        let mut out = Vec::with_capacity(tr.clips.len() + 1);
        for mut c in tr.clips.drain(..) {
            if c.offset >= at {
                c.offset += length;
                out.push(c);
                continue;
            }
            let straddles = clip_footprint(&c).is_none_or(|f| c.offset + f > at);
            match straddles.then(|| split_clip(&c, at)).flatten() {
                Some((left, mut right)) => {
                    right.id = ClipId::from_raw(next_clip);
                    next_clip += 1;
                    stamp_effect_ids(&mut right, &mut next_effect);
                    right.group = c.group.map(|g| {
                        if let Some(&(_, new)) = regrouped.iter().find(|(old, _)| *old == g) {
                            new
                        } else {
                            let new = GroupId::from_raw(next_group);
                            next_group += 1;
                            regrouped.push((g, new));
                            new
                        }
                    });
                    right.offset = at + length;
                    out.push(left);
                    out.push(right);
                }
                None => out.push(c),
            }
        }
        tr.clips = out;
    }
    timeline.next_clip_id = next_clip;
    timeline.next_effect_id = next_effect;
    timeline.next_group_id = next_group;
    for m in &mut timeline.markers {
        if m.pts >= at {
            m.pts += length;
        }
    }
    let placed = placed_clip(timeline, clip, at);
    let tr = find_track_mut(timeline, track).ok_or(EditError::TrackNotFound { id: track })?;
    tr.clips.push(placed);
    tr.clips.sort_by_key(|c| c.offset);
    Ok(())
}

/// [`Command::OverwriteClip`]: replaces `[at, at + length)` on `track` with the clip.
/// Only `track` changes; each clip there is classified from its own position.
fn overwrite_clip(
    timeline: &mut Timeline,
    track: TrackId,
    clip: &Clip,
    at: Duration,
) -> Result<(), EditError> {
    let length = placement_length(clip).ok_or(EditError::PlacementLengthUnknown)?;
    let end = at + length;
    let mut next_clip = timeline.next_clip_id;
    let mut next_effect = timeline.next_effect_id;
    let tr = find_track_mut(timeline, track).ok_or(EditError::TrackNotFound { id: track })?;
    let mut out = Vec::with_capacity(tr.clips.len() + 2);
    for c in tr.clips.drain(..) {
        let c_end = clip_footprint(&c).map(|f| c.offset + f);
        let overlaps = c.offset < end && c_end.is_none_or(|e| e > at);
        if !overlaps {
            out.push(c);
            continue;
        }
        let left = (c.offset < at)
            .then(|| split_clip(&c, at).map(|(l, _)| l))
            .flatten();
        let right = c_end
            .is_none_or(|e| e > end)
            .then(|| split_clip(&c, end).map(|(_, r)| r))
            .flatten();
        match (left, right) {
            (Some(l), Some(mut r)) => {
                // Both sides survive: the right one is a new clip in the same group.
                r.id = ClipId::from_raw(next_clip);
                next_clip += 1;
                stamp_effect_ids(&mut r, &mut next_effect);
                out.push(l);
                out.push(r);
            }
            // One side survives: it is still the clip, so it keeps its id.
            (Some(piece), None) | (None, Some(piece)) => out.push(piece),
            (None, None) => {}
        }
    }
    tr.clips = out;
    timeline.next_clip_id = next_clip;
    timeline.next_effect_id = next_effect;
    let placed = placed_clip(timeline, clip, at);
    let tr = find_track_mut(timeline, track).ok_or(EditError::TrackNotFound { id: track })?;
    tr.clips.push(placed);
    tr.clips.sort_by_key(|c| c.offset);
    Ok(())
}

/// Whether `[start, end)` is a non-empty range inside `clip`'s timeline span. The end
/// is not checked when the clip runs to end-of-file, whose span has no known end.
fn range_within(clip: &Clip, start: Duration, end: Duration) -> bool {
    if start >= end || start < clip.offset {
        return false;
    }
    clip_footprint(clip).is_none_or(|footprint| end <= clip.offset + footprint)
}

/// Whether the timeline range `[start, end)` overlaps `clip`'s span.
fn range_crosses(clip: &Clip, start: Duration, end: Duration) -> bool {
    let clip_end = clip_footprint(clip).map(|f| clip.offset + f);
    start.max(clip.offset) < clip_end.map_or(end, |e| end.min(e))
}

/// Takes the timeline range `[start, end)` out of the clip with `id` and, when
/// `shift_track` is set, closes the gap on its track. A clip the range does not cross
/// is left alone.
///
/// The pieces are cut by [`split_clip`], so the source mapping, fades and transitions
/// follow the same rules as a razor. The left piece keeps the clip's id; a right piece
/// with a left piece beside it takes a fresh id, fresh effect ids and `right_group`,
/// while a right piece alone keeps the clip's id and group.
fn ripple_delete_range_one(
    timeline: &mut Timeline,
    id: ClipId,
    start: Duration,
    end: Duration,
    right_group: Option<GroupId>,
    shift_track: bool,
) {
    let fresh_id = ClipId::from_raw(timeline.next_clip_id);
    let mut effect_counter = timeline.next_effect_id;
    let Some((clips, idx)) = find_clip_track_mut(timeline, id) else {
        return;
    };
    let orig = clips[idx].clone();
    let clip_end = clip_footprint(&orig).map(|f| orig.offset + f);
    let cut_start = start.max(orig.offset);
    let cut_end = clip_end.map_or(end, |e| end.min(e));
    if cut_start >= cut_end {
        return; // the range does not cross this clip
    }

    // Left of the range: `split_clip` refuses a cut at the clip's own start, which is
    // exactly the case where nothing is left.
    let (left, rest) = match split_clip(&orig, cut_start) {
        Some((l, r)) => (Some(l), r),
        None => (None, orig.clone()),
    };
    // Right of the range: refused when the cut is at or past the clip's end, which is
    // the case where nothing is left.
    let right = split_clip(&rest, cut_end).map(|(_, mut r)| {
        r.offset = start;
        r
    });

    let shift = end.saturating_sub(start);
    clips.remove(idx);
    if shift_track {
        for c in clips.iter_mut() {
            if c.offset >= end {
                c.offset = c.offset.saturating_sub(shift);
            }
        }
    }
    let mut minted = false;
    let mut insert_at = idx;
    if let Some(l) = left {
        clips.insert(insert_at, l);
        insert_at += 1;
        if let Some(mut r) = right {
            r.id = fresh_id;
            if let Some(g) = right_group {
                r.group = Some(g);
            }
            stamp_effect_ids(&mut r, &mut effect_counter);
            clips.insert(insert_at, r);
            minted = true;
        }
    } else if let Some(r) = right {
        // No left piece: the remainder is the clip itself, moved and trimmed, so it
        // keeps its id, effect ids and group.
        clips.insert(insert_at, r);
    }
    if minted {
        timeline.next_clip_id += 1;
        timeline.next_effect_id = effect_counter;
    }
}

/// Razors the clip with `id` at timeline position `at`, returning whether it was cut.
///
/// `false` means the cut is not strictly inside the clip's span, which is an error
/// for the addressed clip and a skip for a linked member. The right half takes a
/// fresh [`ClipId`], fresh effect ids, and `right_group` (`None` leaves it carrying
/// whatever the original had, which for an ungrouped clip is nothing).
fn split_one(
    timeline: &mut Timeline,
    id: ClipId,
    at: Duration,
    right_group: Option<GroupId>,
) -> bool {
    // Reserve a fresh clip id and copy the effect counter out before borrowing the
    // tracks (both are written back after the borrow).
    let right_id = ClipId::from_raw(timeline.next_clip_id);
    let mut effect_counter = timeline.next_effect_id;
    let Some((clips, idx)) = find_clip_track_mut(timeline, id) else {
        return false;
    };
    let Some((left, mut right)) = split_clip(&clips[idx], at) else {
        return false;
    };
    right.id = right_id;
    if let Some(g) = right_group {
        right.group = Some(g);
    }
    // The right half is a fresh clip; its cloned effects must get fresh ids (the
    // left half keeps the original clip and its effect ids).
    stamp_effect_ids(&mut right, &mut effect_counter);
    clips[idx] = left;
    clips.insert(idx + 1, right);
    timeline.next_clip_id += 1;
    timeline.next_effect_id = effect_counter;
    true
}

/// Splits `orig` at timeline position `at` into `(left, right)`, or `None` when the
/// cut is not strictly inside the clip's timeline span.
///
/// The source advances `speed` times as fast as the timeline, so the source split
/// point is `in + (at - offset) * speed`. The left half keeps the leading
/// transition/fade-in and ends at the cut (its trailing fade is cleared); the right
/// half starts at the cut, keeps the trailing fade-out, and clears the leading
/// transition/fade-in. The right half's id is left unset for the caller to stamp.
fn split_clip(orig: &Clip, at: Duration) -> Option<(Clip, Clip)> {
    // Timeline elapsed from the clip start to the cut; must be strictly positive.
    let elapsed = at.checked_sub(orig.offset)?;
    if elapsed.is_zero() {
        return None;
    }
    let in_pt = orig.in_point.unwrap_or(Duration::ZERO);
    // A ramp is cut through its curve: the source split point is what the curve has
    // consumed by the cut, not the mean rate times the elapsed time (#1874).
    let advance = if orig.speed_track.is_some() {
        orig.source_elapsed(elapsed.as_secs_f64())
    } else {
        elapsed.as_secs_f64() * orig.playback_rate()
    };
    let source_advance = Duration::try_from_secs_f64(advance).ok()?;
    // `checked_add` keeps this panic-free even for an absurd `at`/speed.
    let source_split = in_pt.checked_add(source_advance)?;
    if source_split <= in_pt {
        return None; // degenerate (e.g. non-positive speed): left half would be empty
    }
    if let Some(out) = orig.out_point
        && source_split >= out
    {
        return None; // the cut is at or past the clip's end
    }

    let mut left = orig.clone();
    left.out_point = Some(source_split);
    left.fade_out = Duration::ZERO; // the left half now ends at a hard cut

    let mut right = orig.clone();
    right.in_point = Some(source_split);
    right.offset = at;
    right.transition = None; // a hard cut carries no leading transition/fade
    right.transition_duration = Duration::ZERO;
    right.fade_in = Duration::ZERO;
    // The right half starts at the cut, so its curve starts where the cut fell.
    right.speed_track = orig
        .speed_track
        .as_ref()
        .map(|t| crate::time_remap::curve_from(t, elapsed));
    // The left half's length is read off its source span, so it needs the in-point
    // an untrimmed clip leaves unset.
    if orig.speed_track.is_some() {
        left.in_point = Some(in_pt);
    }

    Some((left, right))
}

/// Removes the clip with `id` from whichever track holds it and returns it.
fn take_clip(timeline: &mut Timeline, id: ClipId) -> Option<Clip> {
    for tr in timeline
        .video_tracks
        .iter_mut()
        .chain(timeline.audio_tracks.iter_mut())
    {
        if let Some(pos) = tr.clips.iter().position(|c| c.id == id) {
            return Some(tr.clips.remove(pos));
        }
    }
    None
}

/// The clip's timeline footprint: its source duration divided by `speed`, or `None`
/// when the source runs to end-of-file (`out_point` unset).
pub(crate) fn clip_footprint(clip: &Clip) -> Option<Duration> {
    let source = clip.duration()?;
    Duration::try_from_secs_f64(source.as_secs_f64() / clip.playback_rate().max(0.01)).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::path::Path;

    /// A one-video-track timeline with `n` clips; explicit canvas + fps so
    /// `build()` does not probe the (nonexistent) sources.
    fn timeline_with(n: usize) -> Timeline {
        let clips: Vec<Clip> = (0..n).map(|i| Clip::new(format!("clip{i}.mp4"))).collect();
        Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(clips)
            .build()
            .unwrap()
    }

    /// A timeline at a broadcast rate, where a frame is not a whole number of
    /// milliseconds and the placement therefore has something to get wrong.
    fn ntsc_timeline_with(n: usize) -> Timeline {
        let clips: Vec<Clip> = (0..n).map(|i| Clip::new(format!("clip{i}.mp4"))).collect();
        Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(Rational::new(30_000, 1001))
            .video_track(clips)
            .build()
            .unwrap()
    }

    /// A timeline with a tempo, at a rate where a beat is not a whole number of
    /// milliseconds so the placement has something to get wrong.
    fn musical_timeline_with(n: usize) -> Timeline {
        let clips: Vec<Clip> = (0..n).map(|i| Clip::new(format!("clip{i}.mp4"))).collect();
        Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(Rational::new(30_000, 1001))
            .tempo(Tempo::new(Rational::new(174, 1)).unwrap())
            .video_track(clips)
            .build()
            .unwrap()
    }

    fn beat(num: i32, den: i32) -> Beats {
        Beats::new(Rational::new(num, den))
    }

    #[test]
    fn move_clip_to_beat_should_place_the_clip_at_that_beats_position() {
        let t = musical_timeline_with(1);
        let id = t.video_tracks()[0].clips[0].id;

        // Whole beats, a half, a triplet and a long way in.
        for b in [beat(1, 1), beat(7, 2), beat(1, 3), beat(1740, 1)] {
            let out = apply(&t, &Command::MoveClipToBeat { clip: id, beat: b }).unwrap();
            let moved = &out.video_tracks()[0].clips[0];
            assert_eq!(
                moved.offset,
                t.position_of_beat(b).unwrap(),
                "beat {}/{} must land on the position the timeline names for it",
                b.count().num(),
                b.count().den()
            );
        }
    }

    /// The reason this shares `move_clip`: a beat-addressed move that forgot the group
    /// would be a silently different command rather than the same one in another unit.
    #[test]
    fn move_clip_to_beat_should_carry_a_grouped_clip() {
        let t = musical_timeline_with(2);
        let a = t.video_tracks()[0].clips[0].id;
        let b = t.video_tracks()[0].clips[1].id;
        let grouped = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let b_before = grouped.video_tracks()[0].clips[1].offset;

        let out = apply(
            &grouped,
            &Command::MoveClipToBeat {
                clip: a,
                beat: beat(4, 1),
            },
        )
        .unwrap();

        let delta = out.video_tracks()[0].clips[0].offset;
        assert_eq!(delta, grouped.position_of_beat(beat(4, 1)).unwrap());
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            b_before + delta,
            "the linked member moves by the same delta, in one undo step"
        );
    }

    /// Refused rather than defaulted: a tempo the caller did not set would place the clip
    /// somewhere it did not ask for, and silently.
    #[test]
    fn move_clip_to_beat_should_refuse_a_timeline_with_no_tempo() {
        let t = timeline_with(1);
        assert!(t.tempo().is_none(), "the plain helper sets no tempo");
        let id = t.video_tracks()[0].clips[0].id;

        let err = apply(
            &t,
            &Command::MoveClipToBeat {
                clip: id,
                beat: beat(1, 1),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::NoTempo);
    }

    #[test]
    fn move_clip_to_beat_should_refuse_a_clip_that_does_not_exist() {
        let t = musical_timeline_with(1);
        let err = apply(
            &t,
            &Command::MoveClipToBeat {
                clip: ClipId::from_raw(999),
                beat: beat(1, 1),
            },
        )
        .unwrap_err();
        assert!(matches!(err, EditError::ClipNotFound { .. }));
    }

    #[test]
    fn move_clip_to_frame_should_place_the_clip_at_that_frames_position() {
        let t = ntsc_timeline_with(1);
        let id = t.video_tracks()[0].clips[0].id;

        for frame in [1u64, 2, 30, 1800, 107_892] {
            let out = apply(&t, &Command::MoveClipToFrame { clip: id, frame }).unwrap();
            let moved = &out.video_tracks()[0].clips[0];
            assert_eq!(
                moved.offset,
                t.position_of_frame(frame),
                "frame {frame} must land on the position the timeline names for it"
            );
            // And the position reads back as the frame that was asked for, which is the
            // property a host snapping to a frame depends on.
            assert_eq!(out.frame_at(moved.offset), frame);
        }
    }

    /// The reason both arms call one helper: a frame-addressed move that forgot the group
    /// would be a silently different command rather than the same one in another unit.
    #[test]
    fn move_clip_to_frame_should_carry_a_grouped_clip() {
        let t = ntsc_timeline_with(2);
        let a = t.video_tracks()[0].clips[0].id;
        let b = t.video_tracks()[0].clips[1].id;
        let grouped = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let b_before = grouped.video_tracks()[0].clips[1].offset;

        let out = apply(&grouped, &Command::MoveClipToFrame { clip: a, frame: 30 }).unwrap();

        let delta = out.video_tracks()[0].clips[0].offset;
        assert_eq!(delta, grouped.position_of_frame(30));
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            b_before + delta,
            "the linked member moves by the same delta, in one undo step"
        );
    }

    #[test]
    fn move_clip_to_frame_should_refuse_a_clip_that_does_not_exist() {
        let t = ntsc_timeline_with(1);
        let err = apply(
            &t,
            &Command::MoveClipToFrame {
                clip: ClipId::from_raw(999),
                frame: 30,
            },
        )
        .unwrap_err();
        assert!(matches!(err, EditError::ClipNotFound { .. }));
    }

    /// The id of the first video track.
    fn track0(t: &Timeline) -> TrackId {
        t.video_tracks()[0].id
    }

    /// The id of clip `i` on the first video track.
    fn clip_id(t: &Timeline, i: usize) -> ClipId {
        t.video_tracks()[0].clips[i].id
    }

    /// A one-video-track timeline with two clips at the given second offsets.
    fn two_clips_at(off0: u64, off1: u64) -> Timeline {
        Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4").offset(Duration::from_secs(off0)),
                Clip::new("b.mp4").offset(Duration::from_secs(off1)),
            ])
            .build()
            .unwrap()
    }

    #[test]
    fn build_should_assign_set_and_unique_ids() {
        let t = timeline_with(3);
        let track = &t.video_tracks()[0];
        assert!(track.id.is_set());
        let ids: Vec<ClipId> = track.clips.iter().map(|c| c.id).collect();
        assert!(ids.iter().all(|id| id.is_set()));
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "clip ids must be unique");
    }

    #[test]
    fn apply_add_clip_should_append_with_fresh_id() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::AddClip {
                track: track0(&t),
                clip: Box::new(Clip::new("added.mp4")),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 2);
        let added = &out.video_tracks()[0].clips[1];
        assert_eq!(
            added.source_path().and_then(std::path::Path::to_str),
            Some("added.mp4")
        );
        assert!(added.id.is_set());
        assert_ne!(added.id, clip_id(&t, 0), "new clip must get a distinct id");
    }

    #[test]
    fn apply_remove_clip_should_drop_it_by_id() {
        let t = timeline_with(2);
        let out = apply(
            &t,
            &Command::RemoveClip {
                clip: clip_id(&t, 0),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 1);
        assert_eq!(
            out.video_tracks()[0].clips[0]
                .source_path()
                .and_then(std::path::Path::to_str),
            Some("clip1.mp4")
        );
    }

    #[test]
    fn apply_move_clip_should_set_offset() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::MoveClip {
                clip: clip_id(&t, 0),
                offset: Duration::from_secs(3),
            },
        )
        .unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[0].offset,
            Duration::from_secs(3)
        );
    }

    #[test]
    fn apply_trim_clip_should_set_in_out() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::TrimClip {
                clip: clip_id(&t, 0),
                in_point: Some(Duration::from_secs(1)),
                out_point: Some(Duration::from_secs(4)),
            },
        )
        .unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[0].in_point,
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            out.video_tracks()[0].clips[0].out_point,
            Some(Duration::from_secs(4))
        );
    }

    #[test]
    fn set_clip_property_speed_should_clamp_a_degenerate_value() {
        let t = timeline_with(1);
        let clip = clip_id(&t, 0);
        for bad in [0.0, -2.0] {
            let out = apply(
                &t,
                &Command::SetClipProperty {
                    clip,
                    property: ClipProperty::Speed(bad),
                },
            )
            .unwrap();
            let speed = out.video_tracks()[0].clips[0].speed;
            assert!(
                speed >= crate::MIN_SPEED,
                "a speed of {bad} must be clamped, got {speed}"
            );
        }
        let out = apply(
            &t,
            &Command::SetClipProperty {
                clip,
                property: ClipProperty::Speed(2.0),
            },
        )
        .unwrap();
        assert!(
            (out.video_tracks()[0].clips[0].speed - 2.0).abs() < f64::EPSILON,
            "a sane value is untouched"
        );
    }

    #[test]
    fn apply_set_clip_property_should_update_field() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::SetClipProperty {
                clip: clip_id(&t, 0),
                property: ClipProperty::Opacity(0.25),
            },
        )
        .unwrap();
        assert!((out.video_tracks()[0].clips[0].opacity - 0.25).abs() < f32::EPSILON);
    }

    #[test]
    fn apply_set_opacity_should_clamp_to_range() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::SetClipProperty {
                clip: clip_id(&t, 0),
                property: ClipProperty::Opacity(2.0),
            },
        )
        .unwrap();
        assert!((out.video_tracks()[0].clips[0].opacity - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn apply_add_track_should_append_empty_track_with_fresh_id() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::AddTrack {
                kind: TrackKind::Video,
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks().len(), 2);
        let added = &out.video_tracks()[1];
        assert!(added.clips.is_empty());
        assert!(added.id.is_set());
        assert_ne!(added.id, track0(&t), "new track must get a distinct id");
    }

    #[test]
    fn apply_remove_track_should_drop_it_by_id() {
        let t = apply(
            &timeline_with(1),
            &Command::AddTrack {
                kind: TrackKind::Video,
            },
        )
        .unwrap();
        let second = t.video_tracks()[1].id;
        let out = apply(&t, &Command::RemoveTrack { track: second }).unwrap();
        assert_eq!(out.video_tracks().len(), 1);
    }

    #[test]
    fn apply_should_preserve_clip_ids_across_an_unrelated_edit() {
        let t = timeline_with(2);
        let ids_before: Vec<ClipId> = t.video_tracks()[0].clips.iter().map(|c| c.id).collect();
        let out = apply(&t, &Command::SetFrameRate { rate: 24.into() }).unwrap();
        let ids_after: Vec<ClipId> = out.video_tracks()[0].clips.iter().map(|c| c.id).collect();
        assert_eq!(
            ids_before, ids_after,
            "unrelated edit must not renumber clips"
        );
    }

    #[test]
    fn apply_set_canvas_should_update_dims_and_mark_explicit() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::SetCanvas {
                width: 1280,
                height: 720,
            },
        )
        .unwrap();
        assert_eq!(out.canvas_width(), 1280);
        assert_eq!(out.canvas_height(), 720);
        assert_eq!(out.explicit_canvas(), Some((1280, 720)));
    }

    #[test]
    fn apply_set_frame_rate_should_update_fps() {
        let t = timeline_with(1);
        let out = apply(&t, &Command::SetFrameRate { rate: 24.into() }).unwrap();
        assert_eq!(out.frame_rate(), 24.into());
    }

    #[test]
    fn apply_should_not_mutate_the_input() {
        let t = timeline_with(1);
        let before = t.video_tracks()[0].clips.len();
        let _ = apply(
            &t,
            &Command::AddClip {
                track: track0(&t),
                clip: Box::new(Clip::new("x.mp4")),
            },
        )
        .unwrap();
        assert_eq!(
            t.video_tracks()[0].clips.len(),
            before,
            "input timeline must be unchanged"
        );
    }

    #[test]
    fn apply_unknown_track_should_err() {
        let t = timeline_with(1);
        // UNSET is never assigned to a placed track, so it is always absent.
        let err = apply(
            &t,
            &Command::AddClip {
                track: TrackId::UNSET,
                clip: Box::new(Clip::new("x.mp4")),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::TrackNotFound { id: TrackId::UNSET });
    }

    #[test]
    fn apply_unknown_clip_should_err() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::RemoveClip {
                clip: ClipId::UNSET,
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::ClipNotFound { id: ClipId::UNSET });
    }

    #[test]
    fn apply_add_clip_repeated_should_mint_distinct_never_reused_ids() {
        let t = timeline_with(1);
        let a = apply(
            &t,
            &Command::AddClip {
                track: track0(&t),
                clip: Box::new(Clip::new("a.mp4")),
            },
        )
        .unwrap();
        let id_a = a.video_tracks()[0].clips[1].id;
        // Remove it, then add again along the same linear history: the removed id
        // must not be reused (the counter never rewinds within a chain).
        let b = apply(&a, &Command::RemoveClip { clip: id_a }).unwrap();
        let c = apply(
            &b,
            &Command::AddClip {
                track: track0(&b),
                clip: Box::new(Clip::new("b.mp4")),
            },
        )
        .unwrap();
        let id_c = c.video_tracks()[0].clips[1].id;
        assert_ne!(
            id_a, id_c,
            "a removed id must not be reused along a linear history"
        );
    }

    #[test]
    fn apply_remove_unknown_track_should_err() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::RemoveTrack {
                track: TrackId::UNSET,
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::TrackNotFound { id: TrackId::UNSET });
    }

    #[test]
    fn apply_move_unknown_clip_should_err() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::MoveClip {
                clip: ClipId::UNSET,
                offset: Duration::from_secs(1),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::ClipNotFound { id: ClipId::UNSET });
    }

    #[test]
    fn build_should_assign_unique_ids_across_all_tracks() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v0.mp4"), Clip::new("v1.mp4")])
            .video_track(vec![Clip::new("v2.mp4")])
            .audio_track(vec![Clip::new("a0.mp3")])
            .build()
            .unwrap();
        let mut track_ids: Vec<TrackId> = t
            .video_tracks()
            .iter()
            .chain(t.audio_tracks().iter())
            .map(|tr| tr.id)
            .collect();
        let n_tracks = track_ids.len();
        track_ids.sort();
        track_ids.dedup();
        assert_eq!(
            track_ids.len(),
            n_tracks,
            "track ids unique across video+audio"
        );

        let mut clip_ids: Vec<ClipId> = t
            .video_tracks()
            .iter()
            .chain(t.audio_tracks().iter())
            .flat_map(|tr| tr.clips.iter().map(|c| c.id))
            .collect();
        let n_clips = clip_ids.len();
        clip_ids.sort();
        clip_ids.dedup();
        assert_eq!(clip_ids.len(), n_clips, "clip ids unique across all tracks");
    }

    /// #1932's cases, respelled for a ratio rather than relaxed. `NaN` and infinity
    /// cannot be built, but `Rational::new` normalises a negative denominator and does
    /// not reject a zero one, so the degenerate set is still four wide (#1947). Both
    /// halves of `num > 0 && den > 0` are broken on their own here, which is the shape
    /// #1932 found was missing.
    #[test]
    fn set_frame_rate_should_refuse_a_degenerate_rate() {
        let t = timeline_with(1);
        for rate in [
            Rational::new(0, 1),
            Rational::new(-30, 1),
            Rational::new(30, 0),
            Rational::new(0, 0),
        ] {
            let err = apply(&t, &Command::SetFrameRate { rate }).unwrap_err();
            // The components rather than `==`: `Rational`'s `PartialEq` cross-multiplies,
            // so `0/0` equals every ratio and two of these rows would pass even if the
            // error named something else.
            assert!(
                matches!(err, EditError::InvalidFrameRate(got) if got.num() == rate.num() && got.den() == rate.den()),
                "expected InvalidFrameRate naming {}/{}, got {err:?}",
                rate.num(),
                rate.den()
            );
        }
    }

    /// The control: an ordinary rate is accepted, including the broadcast one the model
    /// could not previously hold.
    #[test]
    fn set_frame_rate_should_accept_a_broadcast_rate() {
        let t = timeline_with(1);
        let rate = Rational::new(30_000, 1001);
        let out = apply(&t, &Command::SetFrameRate { rate }).unwrap();
        assert_eq!(out.frame_rate(), rate);
    }

    /// The control: a predicate that refuses everything is not a fix.
    #[test]
    fn set_frame_rate_should_accept_a_normal_rate() {
        let t = timeline_with(1);
        let out = apply(&t, &Command::SetFrameRate { rate: 24.into() }).unwrap();
        assert_eq!(out.frame_rate(), 24.into());
    }

    #[test]
    fn apply_invalid_canvas_should_err() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::SetCanvas {
                width: 0,
                height: 720,
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::InvalidCanvas {
                width: 0,
                height: 720
            }
        );
    }

    #[test]
    fn apply_batch_should_apply_all_sub_commands() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::Batch(vec![
                Command::AddClip {
                    track: track0(&t),
                    clip: Box::new(Clip::new("a.mp4")),
                },
                Command::SetFrameRate { rate: 24.into() },
            ]),
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 2);
        assert_eq!(out.frame_rate(), 24.into());
    }

    #[test]
    fn apply_batch_should_be_atomic_on_failure() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::Batch(vec![
                Command::AddClip {
                    track: track0(&t),
                    clip: Box::new(Clip::new("a.mp4")),
                },
                // Fails: unknown clip id. The whole batch must be rejected.
                Command::RemoveClip {
                    clip: ClipId::UNSET,
                },
                Command::SetFrameRate { rate: 24.into() },
            ]),
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::InBatch {
                index: 1,
                error: Box::new(EditError::ClipNotFound { id: ClipId::UNSET }),
            }
        );
        // apply returned Err, so the caller keeps the original timeline unchanged.
        assert_eq!(t.video_tracks()[0].clips.len(), 1);
        assert_eq!(t.frame_rate(), 30.into());
    }

    #[test]
    fn apply_empty_batch_should_be_a_no_op() {
        let t = timeline_with(1);
        let out = apply(&t, &Command::Batch(vec![])).unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 1);
        assert_eq!(out.frame_rate(), 30.into());
    }

    #[test]
    fn apply_nested_batch_should_apply() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::Batch(vec![Command::Batch(vec![Command::AddClip {
                track: track0(&t),
                clip: Box::new(Clip::new("a.mp4")),
            }])]),
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 2);
    }

    #[test]
    fn apply_batch_failure_should_name_the_failing_command_and_its_root() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::Batch(vec![
                Command::SetFrameRate { rate: 24.into() },
                Command::SetFrameRate { rate: 25.into() },
                Command::RemoveClip {
                    clip: ClipId::UNSET,
                },
                Command::SetFrameRate { rate: 48.into() },
            ]),
        )
        .unwrap_err();
        // Index 2, not 0 or the last, so an off-by-one or a fixed index fails this.
        assert!(
            matches!(err, EditError::InBatch { index: 2, .. }),
            "expected the third command to be named, got {err:?}"
        );
        assert_eq!(err.root(), &EditError::ClipNotFound { id: ClipId::UNSET });
        assert_eq!(
            err.to_string(),
            format!(
                "command 2 of a batch failed: no clip with id {:?}",
                ClipId::UNSET
            )
        );
    }

    #[test]
    fn apply_nested_batch_failure_should_report_the_path() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::Batch(vec![
                Command::SetFrameRate { rate: 24.into() },
                Command::Batch(vec![]),
                Command::Batch(vec![
                    Command::RemoveClip {
                        clip: ClipId::UNSET,
                    },
                    Command::SetFrameRate { rate: 25.into() },
                ]),
            ]),
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::InBatch {
                index: 2,
                error: Box::new(EditError::InBatch {
                    index: 0,
                    error: Box::new(EditError::ClipNotFound { id: ClipId::UNSET }),
                }),
            }
        );
        assert_eq!(err.root(), &EditError::ClipNotFound { id: ClipId::UNSET });
    }

    #[test]
    fn edit_error_root_of_a_plain_error_should_be_itself() {
        let err = EditError::ClipNotFound { id: ClipId::UNSET };
        assert_eq!(err.root(), &err);
    }

    #[test]
    fn apply_batch_of_two_add_clip_should_mint_distinct_ids() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::Batch(vec![
                Command::AddClip {
                    track: track0(&t),
                    clip: Box::new(Clip::new("a.mp4")),
                },
                Command::AddClip {
                    track: track0(&t),
                    clip: Box::new(Clip::new("b.mp4")),
                },
            ]),
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 3);
        assert_ne!(clips[1].id, clips[2].id, "batch must mint distinct ids");
        assert!(clips[1].id.is_set() && clips[2].id.is_set());
    }

    #[test]
    fn apply_set_clip_should_replace_the_whole_value_and_preserve_id() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        // A wholesale patch: a different source and several fields at once, none of
        // which have a dedicated `ClipProperty` command.
        let mut patch = Clip::new("patched.mp4");
        patch.scale = 1.5;
        patch.fade_in = Duration::from_secs(1);
        patch.speed = 2.0;
        let out = apply(
            &t,
            &Command::SetClip {
                clip: id,
                value: Box::new(patch),
            },
        )
        .unwrap();
        let c = &out.video_tracks()[0].clips[0];
        assert_eq!(
            c.source_path().and_then(std::path::Path::to_str),
            Some("patched.mp4")
        );
        assert!((c.scale - 1.5).abs() < f64::EPSILON);
        assert_eq!(c.fade_in, Duration::from_secs(1));
        assert!((c.speed - 2.0).abs() < f64::EPSILON);
        assert_eq!(c.id, id, "SetClip preserves the clip id");
    }

    #[test]
    fn apply_set_clip_should_accept_a_matching_value_id() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let mut patch = Clip::new("patched.mp4");
        patch.id = id; // explicitly matches the target
        let out = apply(
            &t,
            &Command::SetClip {
                clip: id,
                value: Box::new(patch),
            },
        )
        .unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[0]
                .source_path()
                .and_then(std::path::Path::to_str),
            Some("patched.mp4")
        );
    }

    #[test]
    fn apply_set_clip_should_reject_a_mismatched_value_id() {
        let t = timeline_with(2);
        let id0 = clip_id(&t, 0);
        let id1 = clip_id(&t, 1);
        let mut patch = Clip::new("patched.mp4");
        patch.id = id1; // a different clip's id
        let err = apply(
            &t,
            &Command::SetClip {
                clip: id0,
                value: Box::new(patch),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::ClipIdMismatch {
                expected: id0,
                found: id1,
            }
        );
        // The original clip is untouched.
        assert_eq!(
            t.video_tracks()[0].clips[0]
                .source_path()
                .and_then(std::path::Path::to_str),
            Some("clip0.mp4")
        );
    }

    #[test]
    fn apply_set_clip_unknown_clip_should_err() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::SetClip {
                clip: ClipId::UNSET,
                value: Box::new(Clip::new("x.mp4")),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::ClipNotFound { id: ClipId::UNSET });
    }

    #[test]
    fn apply_set_clip_should_replace_a_clip_on_an_audio_track() {
        // `find_clip_mut` scans both track lists, so SetClip resolves an audio clip.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![Clip::new("a.mp3")])
            .build()
            .unwrap();
        let id = t.audio_tracks()[0].clips[0].id;
        let out = apply(
            &t,
            &Command::SetClip {
                clip: id,
                value: Box::new(Clip::new("patched.mp3")),
            },
        )
        .unwrap();
        assert_eq!(
            out.audio_tracks()[0].clips[0]
                .source_path()
                .and_then(std::path::Path::to_str),
            Some("patched.mp3")
        );
        assert_eq!(out.audio_tracks()[0].clips[0].id, id);
    }

    /// A single-video-track timeline holding `clip`, and that clip's id.
    fn split_setup(clip: Clip) -> (Timeline, ClipId) {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![clip])
            .build()
            .unwrap();
        let id = t.video_tracks()[0].clips[0].id;
        (t, id)
    }

    #[test]
    fn apply_split_clip_should_produce_two_contiguous_clips() {
        let (t, id) = split_setup(Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(10)));
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(4),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 2);
        // Left keeps the id and ends at the cut.
        assert_eq!(clips[0].id, id);
        assert_eq!(clips[0].offset, Duration::ZERO);
        assert_eq!(clips[0].out_point, Some(Duration::from_secs(4)));
        // Right gets a fresh id and starts at the cut, running to the original end.
        assert!(clips[1].id.is_set());
        assert_ne!(clips[1].id, id);
        assert_eq!(clips[1].offset, Duration::from_secs(4));
        assert_eq!(clips[1].in_point, Some(Duration::from_secs(4)));
        assert_eq!(clips[1].out_point, Some(Duration::from_secs(10)));
    }

    #[test]
    fn apply_split_clip_should_cut_a_reinterpreted_clip_at_its_source_time() {
        // A 60 fps file read at 30 fps plays at half rate, so one second into the clip
        // on the timeline is half a second into its source (#1980). Mutation: reading
        // `speed` in the split puts the cut at source 1 s.
        let mut clip = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4));
        clip.interpretation.frame_rate =
            Some(crate::FrameRateOverride::new(60.into(), 30.into()).unwrap());
        let (t, id) = split_setup(clip);
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(1),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips[0].out_point, Some(Duration::from_millis(500)));
        assert_eq!(clips[1].in_point, Some(Duration::from_millis(500)));
        assert_eq!(clips[1].offset, Duration::from_secs(1));
    }

    #[test]
    fn apply_split_clip_should_preserve_properties_on_both_halves() {
        let mut clip = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(10));
        clip.scale = 1.5;
        clip.volume_db = -6.0;
        let (t, id) = split_setup(clip);
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(4),
            },
        )
        .unwrap();
        for c in &out.video_tracks()[0].clips {
            assert!((c.scale - 1.5).abs() < f64::EPSILON);
            assert!((c.volume_db + 6.0).abs() < f64::EPSILON);
        }
    }

    #[test]
    fn apply_split_clip_should_move_fades_and_transition() {
        use ff_filter::XfadeTransition;
        let mut clip = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(10));
        clip.fade_in = Duration::from_millis(500);
        clip.fade_out = Duration::from_millis(800);
        clip.transition = Some(XfadeTransition::Fade);
        clip.transition_duration = Duration::from_millis(300);
        let (t, id) = split_setup(clip);
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(4),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        // Left keeps the leading fade-in + transition and clears the trailing fade.
        assert_eq!(clips[0].fade_in, Duration::from_millis(500));
        assert_eq!(clips[0].transition, Some(XfadeTransition::Fade));
        assert_eq!(clips[0].fade_out, Duration::ZERO);
        // Right clears the leading fade-in + transition and keeps the trailing fade.
        assert_eq!(clips[1].fade_in, Duration::ZERO);
        assert_eq!(clips[1].transition, None);
        assert_eq!(clips[1].fade_out, Duration::from_millis(800));
    }

    #[test]
    fn apply_split_clip_should_map_source_position_with_speed() {
        let mut clip = Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(10));
        clip.speed = 2.0;
        let (t, id) = split_setup(clip);
        // At timeline 2s the source has advanced 2s * 2.0 = 4s.
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(2),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips[0].out_point, Some(Duration::from_secs(4)));
        assert_eq!(clips[1].in_point, Some(Duration::from_secs(4)));
        assert_eq!(clips[1].offset, Duration::from_secs(2));
    }

    #[test]
    fn apply_split_clip_should_split_an_open_ended_clip() {
        // No trim: the clip runs to end-of-file (out_point is None).
        let (t, id) = split_setup(Clip::new("a.mp4"));
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(3),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips[0].out_point, Some(Duration::from_secs(3)));
        assert_eq!(clips[1].in_point, Some(Duration::from_secs(3)));
        assert_eq!(clips[1].out_point, None, "the right half still runs to EOF");
        assert_eq!(clips[1].offset, Duration::from_secs(3));
    }

    #[test]
    fn apply_split_clip_at_the_start_should_err() {
        let (t, id) = split_setup(Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(10)));
        let err = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::ZERO,
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::SplitOutOfRange {
                clip: id,
                at: Duration::ZERO
            }
        );
    }

    #[test]
    fn apply_split_clip_past_the_end_should_err() {
        let (t, id) = split_setup(Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(10)));
        let err = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(10),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::SplitOutOfRange {
                clip: id,
                at: Duration::from_secs(10)
            }
        );
    }

    #[test]
    fn apply_split_unknown_clip_should_err() {
        let (t, _id) =
            split_setup(Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(10)));
        let err = apply(
            &t,
            &Command::SplitClip {
                clip: ClipId::UNSET,
                at: Duration::from_secs(4),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::ClipNotFound { id: ClipId::UNSET });
    }

    #[test]
    fn apply_split_clip_should_split_a_clip_on_an_audio_track() {
        // `find_clip_track_mut` scans both lists, so SplitClip resolves an audio clip.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![
                Clip::new("a.mp3").trim(Duration::ZERO, Duration::from_secs(8)),
            ])
            .build()
            .unwrap();
        let id = t.audio_tracks()[0].clips[0].id;
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(3),
            },
        )
        .unwrap();
        let clips = &out.audio_tracks()[0].clips;
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].out_point, Some(Duration::from_secs(3)));
        assert_eq!(clips[1].in_point, Some(Duration::from_secs(3)));
        assert_eq!(clips[1].out_point, Some(Duration::from_secs(8)));
        assert!(clips[1].id.is_set());
        assert_ne!(clips[1].id, id);
    }

    #[test]
    fn apply_move_clip_to_track_should_preserve_id_and_properties() {
        let mut clip = Clip::new("a.mp4");
        clip.scale = 1.5;
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![clip])
            .video_track(vec![]) // empty destination track
            .build()
            .unwrap();
        let clip_id = t.video_tracks()[0].clips[0].id;
        let to = t.video_tracks()[1].id;
        let out = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: clip_id,
                to,
                offset: Duration::from_secs(5),
            },
        )
        .unwrap();
        assert!(out.video_tracks()[0].clips.is_empty());
        let moved = &out.video_tracks()[1].clips[0];
        assert_eq!(moved.id, clip_id, "the id is preserved across the move");
        assert!((moved.scale - 1.5).abs() < f64::EPSILON);
        assert_eq!(moved.offset, Duration::from_secs(5));
    }

    #[test]
    fn apply_move_clip_to_missing_track_should_err_and_not_change() {
        let (t, id) = split_setup(Clip::new("a.mp4"));
        let err = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: id,
                to: TrackId::UNSET,
                offset: Duration::from_secs(1),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::TrackNotFound { id: TrackId::UNSET });
        assert_eq!(t.video_tracks()[0].clips.len(), 1, "timeline unchanged");
    }

    #[test]
    fn apply_move_missing_clip_should_err() {
        let (t, _id) = split_setup(Clip::new("a.mp4"));
        let to = t.video_tracks()[0].id;
        let err = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: ClipId::UNSET,
                to,
                offset: Duration::ZERO,
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::ClipNotFound { id: ClipId::UNSET });
    }

    #[test]
    fn apply_move_clip_to_track_should_preserve_effects_and_transition() {
        use ff_filter::{FilterStep, XfadeTransition};
        let mut clip = Clip::new("a.mp4");
        clip.transition = Some(XfadeTransition::Fade);
        clip.transition_duration = Duration::from_millis(300);
        clip.effects.push(ClipEffect::new(EffectKind::Raw {
            step: FilterStep::Lut3d {
                path: "look.cube".into(),
            },
        }));
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![clip])
            .video_track(vec![])
            .build()
            .unwrap();
        let clip_id = t.video_tracks()[0].clips[0].id;
        let to = t.video_tracks()[1].id;
        let out = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: clip_id,
                to,
                offset: Duration::ZERO,
            },
        )
        .unwrap();
        let moved = &out.video_tracks()[1].clips[0];
        assert_eq!(moved.transition, Some(XfadeTransition::Fade));
        assert_eq!(moved.transition_duration, Duration::from_millis(300));
        assert_eq!(moved.effects.len(), 1);
        assert!(matches!(moved.effects[0].kind, EffectKind::Raw { .. }));
    }

    #[test]
    fn apply_move_clip_same_track_should_re_offset() {
        let (t, id) = split_setup(Clip::new("a.mp4"));
        let to = t.video_tracks()[0].id;
        let out = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: id,
                to,
                offset: Duration::from_secs(7),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 1);
        assert_eq!(
            out.video_tracks()[0].clips[0].offset,
            Duration::from_secs(7)
        );
        assert_eq!(out.video_tracks()[0].clips[0].id, id);
    }

    /// Three back-to-back 4s clips at offsets 0/4/8 on one video track.
    fn ripple_setup() -> Timeline {
        let mk = |name: &str, off: u64| {
            Clip::new(name)
                .trim(Duration::ZERO, Duration::from_secs(4))
                .offset(Duration::from_secs(off))
        };
        Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![mk("a.mp4", 0), mk("b.mp4", 4), mk("c.mp4", 8)])
            .build()
            .unwrap()
    }

    #[test]
    fn apply_ripple_delete_should_close_the_gap() {
        let t = ripple_setup();
        let b_id = t.video_tracks()[0].clips[1].id;
        let out = apply(&t, &Command::RippleDelete { clip: b_id }).unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 2);
        // `a` (offset 0) stays; `c` (was 8) shifts left by b's footprint (4) to 4.
        assert_eq!(
            clips[0].source_path().and_then(std::path::Path::to_str),
            Some("a.mp4")
        );
        assert_eq!(clips[0].offset, Duration::ZERO);
        assert_eq!(
            clips[1].source_path().and_then(std::path::Path::to_str),
            Some("c.mp4")
        );
        assert_eq!(clips[1].offset, Duration::from_secs(4));
    }

    #[test]
    fn apply_ripple_delete_should_not_disturb_other_tracks() {
        let mk = |name: &str, off: u64| {
            Clip::new(name)
                .trim(Duration::ZERO, Duration::from_secs(4))
                .offset(Duration::from_secs(off))
        };
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![mk("a.mp4", 0), mk("b.mp4", 4)])
            .video_track(vec![Clip::new("o.mp4").offset(Duration::from_secs(4))])
            .build()
            .unwrap();
        let a_id = t.video_tracks()[0].clips[0].id;
        let out = apply(&t, &Command::RippleDelete { clip: a_id }).unwrap();
        assert_eq!(out.video_tracks()[0].clips[0].offset, Duration::ZERO);
        assert_eq!(
            out.video_tracks()[1].clips[0].offset,
            Duration::from_secs(4),
            "the other track is untouched"
        );
    }

    #[test]
    fn apply_ripple_delete_should_shift_by_speed_scaled_footprint() {
        // `a`: source 0..10 at speed 2 -> timeline footprint 5. `b` starts at 5.
        let mut a = Clip::new("a.mp4")
            .trim(Duration::ZERO, Duration::from_secs(10))
            .offset(Duration::ZERO);
        a.speed = 2.0;
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![a, Clip::new("b.mp4").offset(Duration::from_secs(5))])
            .build()
            .unwrap();
        let a_id = t.video_tracks()[0].clips[0].id;
        let out = apply(&t, &Command::RippleDelete { clip: a_id }).unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[0].offset,
            Duration::ZERO,
            "shift uses the speed-scaled footprint (5), not the source duration (10)"
        );
    }

    #[test]
    fn apply_ripple_delete_open_ended_should_just_remove() {
        // `a` is open-ended (no trim); its footprint is unknown, so nothing shifts.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4").offset(Duration::ZERO),
                Clip::new("b.mp4").offset(Duration::from_secs(5)),
            ])
            .build()
            .unwrap();
        let a_id = t.video_tracks()[0].clips[0].id;
        let out = apply(&t, &Command::RippleDelete { clip: a_id }).unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 1);
        assert_eq!(
            clips[0].source_path().and_then(std::path::Path::to_str),
            Some("b.mp4")
        );
        assert_eq!(
            clips[0].offset,
            Duration::from_secs(5),
            "no shift when the removed clip's footprint is unknown"
        );
    }

    #[test]
    fn apply_ripple_trim_shorter_should_close_the_gap() {
        // b (offset 4, footprint 4) trimmed to source 0..2 (footprint 2, delta -2):
        // c (was 8) pulls left by 2 to 6; b's own offset is unchanged.
        let t = ripple_setup();
        let b_id = t.video_tracks()[0].clips[1].id;
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: b_id,
                in_point: Some(Duration::ZERO),
                out_point: Some(Duration::from_secs(2)),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips[0].offset, Duration::ZERO, "a unchanged");
        assert_eq!(
            clips[1].offset,
            Duration::from_secs(4),
            "b offset unchanged"
        );
        assert_eq!(
            clips[1].out_point,
            Some(Duration::from_secs(2)),
            "b trimmed"
        );
        assert_eq!(
            clips[2].offset,
            Duration::from_secs(6),
            "c pulled left by 2"
        );
    }

    #[test]
    fn apply_ripple_trim_longer_should_push_later_clips() {
        // b trimmed to source 0..6 (footprint 6, delta +2): c (was 8) pushes to 10.
        let t = ripple_setup();
        let b_id = t.video_tracks()[0].clips[1].id;
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: b_id,
                in_point: Some(Duration::ZERO),
                out_point: Some(Duration::from_secs(6)),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(
            clips[2].offset,
            Duration::from_secs(10),
            "c pushed right by 2"
        );
    }

    #[test]
    fn apply_ripple_trim_should_not_disturb_other_tracks() {
        let mk = |name: &str, off: u64| {
            Clip::new(name)
                .trim(Duration::ZERO, Duration::from_secs(4))
                .offset(Duration::from_secs(off))
        };
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![mk("a.mp4", 0), mk("b.mp4", 4)])
            .video_track(vec![Clip::new("o.mp4").offset(Duration::from_secs(4))])
            .build()
            .unwrap();
        let a_id = t.video_tracks()[0].clips[0].id;
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: a_id,
                in_point: Some(Duration::ZERO),
                out_point: Some(Duration::from_secs(2)),
            },
        )
        .unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            Duration::from_secs(2),
            "b pulled left by 2"
        );
        assert_eq!(
            out.video_tracks()[1].clips[0].offset,
            Duration::from_secs(4),
            "the other track is untouched"
        );
    }

    #[test]
    fn apply_ripple_trim_should_shift_by_speed_scaled_footprint() {
        // a: source 0..10 at speed 2 -> footprint 5. b starts at 5. Trim a to
        // source 0..4 (footprint 2, delta -3): b pulls left to 2.
        let mut a = Clip::new("a.mp4")
            .trim(Duration::ZERO, Duration::from_secs(10))
            .offset(Duration::ZERO);
        a.speed = 2.0;
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![a, Clip::new("b.mp4").offset(Duration::from_secs(5))])
            .build()
            .unwrap();
        let a_id = t.video_tracks()[0].clips[0].id;
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: a_id,
                in_point: Some(Duration::ZERO),
                out_point: Some(Duration::from_secs(4)),
            },
        )
        .unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            Duration::from_secs(2),
            "shift uses the speed-scaled footprint delta (5 -> 2 = -3), not the source delta"
        );
    }

    #[test]
    fn apply_ripple_trim_unknown_footprint_should_trim_without_shifting() {
        // Trimming b to an unbounded out-point makes its new footprint unknown, so
        // nothing shifts, but the trim still applies.
        let t = ripple_setup();
        let b_id = t.video_tracks()[0].clips[1].id;
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: b_id,
                in_point: Some(Duration::ZERO),
                out_point: None,
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips[1].out_point, None, "b trim applied");
        assert_eq!(
            clips[2].offset,
            Duration::from_secs(8),
            "c not shifted when the new footprint is unknown"
        );
    }

    #[test]
    fn apply_ripple_trim_missing_clip_should_err() {
        let t = ripple_setup();
        let missing = ClipId::from_raw(9999);
        let err = apply(
            &t,
            &Command::RippleTrim {
                clip: missing,
                in_point: Some(Duration::ZERO),
                out_point: Some(Duration::from_secs(2)),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::ClipNotFound { id: missing });
    }

    #[test]
    fn apply_ripple_trim_head_should_shift_by_footprint_delta() {
        // Head-trim: b's in-point advances to 2 (source 2..4 -> footprint 2, delta
        // -2). b's own offset is unchanged; c (was 8) pulls left to 6.
        let t = ripple_setup();
        let b_id = t.video_tracks()[0].clips[1].id;
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: b_id,
                in_point: Some(Duration::from_secs(2)),
                out_point: Some(Duration::from_secs(4)),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(
            clips[1].offset,
            Duration::from_secs(4),
            "b offset unchanged"
        );
        assert_eq!(
            clips[1].in_point,
            Some(Duration::from_secs(2)),
            "b head trimmed"
        );
        assert_eq!(
            clips[2].offset,
            Duration::from_secs(6),
            "c pulled left by 2"
        );
    }

    #[test]
    fn apply_ripple_trim_from_unbounded_should_trim_without_shifting() {
        // The clip starts open-ended (footprint unknown). Trimming it to a bounded
        // out-point cannot know how much it shrank, so nothing shifts, but the trim
        // applies.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4").offset(Duration::ZERO),
                Clip::new("b.mp4").offset(Duration::from_secs(5)),
            ])
            .build()
            .unwrap();
        let a_id = t.video_tracks()[0].clips[0].id;
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: a_id,
                in_point: Some(Duration::ZERO),
                out_point: Some(Duration::from_secs(2)),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(
            clips[0].out_point,
            Some(Duration::from_secs(2)),
            "a trim applied"
        );
        assert_eq!(
            clips[1].offset,
            Duration::from_secs(5),
            "no shift when the old footprint was unknown"
        );
    }

    #[test]
    fn apply_ripple_delete_missing_clip_should_err() {
        let (t, _id) = split_setup(Clip::new("a.mp4"));
        let err = apply(
            &t,
            &Command::RippleDelete {
                clip: ClipId::UNSET,
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::ClipNotFound { id: ClipId::UNSET });
    }

    #[test]
    fn apply_add_marker_should_append_with_fresh_id() {
        let t = timeline_with(1);
        let out = apply(
            &t,
            &Command::AddMarker {
                marker: Marker::new(Duration::from_secs(2)).with_name("intro"),
            },
        )
        .unwrap();
        assert_eq!(out.markers().len(), 1);
        let m = &out.markers()[0];
        assert!(m.id.is_set(), "an added marker gets a set id");
        assert_eq!(m.pts, Duration::from_secs(2));
        assert_eq!(m.name.as_deref(), Some("intro"));
    }

    #[test]
    fn apply_add_marker_should_stamp_fresh_id_over_incoming() {
        let t = timeline_with(1);
        let mut incoming = Marker::new(Duration::ZERO);
        incoming.id = MarkerId::from_raw(999);
        let out = apply(&t, &Command::AddMarker { marker: incoming }).unwrap();
        assert_ne!(
            out.markers()[0].id,
            MarkerId::from_raw(999),
            "the incoming id is replaced with a fresh one"
        );
        assert!(out.markers()[0].id.is_set());
    }

    #[test]
    fn apply_add_marker_should_assign_distinct_ids() {
        let t = timeline_with(1);
        let t = apply(
            &t,
            &Command::AddMarker {
                marker: Marker::new(Duration::from_secs(1)),
            },
        )
        .unwrap();
        let t = apply(
            &t,
            &Command::AddMarker {
                marker: Marker::new(Duration::from_secs(2)),
            },
        )
        .unwrap();
        assert_ne!(
            t.markers()[0].id,
            t.markers()[1].id,
            "each marker gets a distinct id"
        );
    }

    #[test]
    fn apply_remove_marker_should_drop_it_by_id() {
        let t = timeline_with(1);
        let t = apply(
            &t,
            &Command::AddMarker {
                marker: Marker::new(Duration::from_secs(1)),
            },
        )
        .unwrap();
        let id = t.markers()[0].id;
        let out = apply(&t, &Command::RemoveMarker { marker: id }).unwrap();
        assert!(out.markers().is_empty());
    }

    #[test]
    fn apply_remove_marker_missing_should_err() {
        let t = timeline_with(1);
        let missing = MarkerId::from_raw(9999);
        let err = apply(&t, &Command::RemoveMarker { marker: missing }).unwrap_err();
        assert_eq!(err, EditError::MarkerNotFound { id: missing });
    }

    #[test]
    fn apply_move_marker_should_set_pts() {
        let t = timeline_with(1);
        let t = apply(
            &t,
            &Command::AddMarker {
                marker: Marker::new(Duration::from_secs(1)),
            },
        )
        .unwrap();
        let id = t.markers()[0].id;
        let out = apply(
            &t,
            &Command::MoveMarker {
                marker: id,
                pts: Duration::from_secs(5),
            },
        )
        .unwrap();
        assert_eq!(out.markers()[0].pts, Duration::from_secs(5));
        assert_eq!(out.markers()[0].id, id, "the marker id is unchanged");
    }

    #[test]
    fn apply_move_marker_missing_should_err() {
        let t = timeline_with(1);
        let missing = MarkerId::from_raw(9999);
        let err = apply(
            &t,
            &Command::MoveMarker {
                marker: missing,
                pts: Duration::from_secs(1),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::MarkerNotFound { id: missing });
    }

    #[test]
    fn apply_add_marker_should_not_change_clips() {
        let t = timeline_with(2);
        let before: Vec<_> = t.video_tracks()[0].clips.iter().map(|c| c.id).collect();
        let out = apply(
            &t,
            &Command::AddMarker {
                marker: Marker::new(Duration::ZERO),
            },
        )
        .unwrap();
        let after: Vec<_> = out.video_tracks()[0].clips.iter().map(|c| c.id).collect();
        assert_eq!(before, after, "adding a marker does not touch clips");
    }

    #[test]
    fn apply_group_clips_should_link_members_with_one_fresh_group() {
        let t = timeline_with(3);
        let (a, b) = (clip_id(&t, 0), clip_id(&t, 1));
        let out = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let ga = out.video_tracks()[0].clips[0].group;
        let gb = out.video_tracks()[0].clips[1].group;
        let gc = out.video_tracks()[0].clips[2].group;
        assert!(
            ga.is_some() && ga == gb,
            "grouped members share one group id"
        );
        assert!(ga.unwrap().is_set());
        assert_eq!(gc, None, "an unnamed clip stays ungrouped");
    }

    #[test]
    fn apply_group_clips_missing_clip_should_err_and_change_nothing() {
        let t = timeline_with(2);
        let a = clip_id(&t, 0);
        let res = apply(
            &t,
            &Command::GroupClips {
                clips: vec![a, ClipId::UNSET],
            },
        );
        assert!(matches!(res, Err(EditError::ClipNotFound { .. })));
    }

    #[test]
    fn apply_group_clips_should_reassign_an_already_grouped_clip() {
        let t = timeline_with(3);
        let (a, b, c) = (clip_id(&t, 0), clip_id(&t, 1), clip_id(&t, 2));
        let t = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let out = apply(&t, &Command::GroupClips { clips: vec![b, c] }).unwrap();
        let ga = out.video_tracks()[0].clips[0].group;
        let gb = out.video_tracks()[0].clips[1].group;
        let gc = out.video_tracks()[0].clips[2].group;
        assert_ne!(gb, ga, "b left a's group");
        assert_eq!(gb, gc, "b joined c's group");
    }

    #[test]
    fn apply_ungroup_clips_should_clear_group_of_all_members() {
        let t = timeline_with(2);
        let (a, b) = (clip_id(&t, 0), clip_id(&t, 1));
        let t = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let out = apply(&t, &Command::UngroupClips { clip: a }).unwrap();
        assert_eq!(out.video_tracks()[0].clips[0].group, None);
        assert_eq!(out.video_tracks()[0].clips[1].group, None);
    }

    #[test]
    fn apply_ungroup_clips_ungrouped_should_be_noop() {
        let t = timeline_with(1);
        let a = clip_id(&t, 0);
        let out = apply(&t, &Command::UngroupClips { clip: a }).unwrap();
        assert_eq!(out.video_tracks()[0].clips[0].group, None);
    }

    #[test]
    fn apply_move_clip_should_carry_grouped_member_by_the_same_delta() {
        let t = two_clips_at(0, 10);
        let (a, b) = (clip_id(&t, 0), clip_id(&t, 1));
        let t = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        // Move a right (0 -> 5, delta +5): b keeps the 10s gap (10 -> 15).
        let out = apply(
            &t,
            &Command::MoveClip {
                clip: a,
                offset: Duration::from_secs(5),
            },
        )
        .unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[0].offset,
            Duration::from_secs(5)
        );
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            Duration::from_secs(15)
        );
        // Move a left (5 -> 2, delta -3): b 15 -> 12.
        let out2 = apply(
            &out,
            &Command::MoveClip {
                clip: a,
                offset: Duration::from_secs(2),
            },
        )
        .unwrap();
        assert_eq!(
            out2.video_tracks()[0].clips[1].offset,
            Duration::from_secs(12)
        );
    }

    #[test]
    fn apply_move_clip_ungrouped_should_not_shift_other_clips() {
        let t = two_clips_at(0, 10);
        let a = clip_id(&t, 0);
        let out = apply(
            &t,
            &Command::MoveClip {
                clip: a,
                offset: Duration::from_secs(5),
            },
        )
        .unwrap();
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            Duration::from_secs(10),
            "a non-grouped move leaves other clips put"
        );
    }

    #[test]
    fn apply_move_clip_to_track_should_carry_grouped_member_and_keep_its_track() {
        // A/V pair (video v, audio a, both @0), grouped. Move v to a 2nd video track @5s.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("v.mp4")])
            .audio_track(vec![Clip::new("a.mp3")])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let t = apply(
            &t,
            &Command::AddTrack {
                kind: TrackKind::Video,
            },
        )
        .unwrap();
        let dest = t.video_tracks()[1].id;
        let out = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: v,
                to: dest,
                offset: Duration::from_secs(5),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[1].clips.len(), 1);
        assert_eq!(
            out.video_tracks()[1].clips[0].offset,
            Duration::from_secs(5)
        );
        // The linked audio clip shifts by the same delta but stays on its track.
        assert_eq!(out.audio_tracks()[0].clips.len(), 1);
        assert_eq!(
            out.audio_tracks()[0].clips[0].offset,
            Duration::from_secs(5)
        );
    }

    #[test]
    fn apply_ripple_delete_should_remove_the_whole_group() {
        // Grouped video v + audio a; an ungrouped video clip w must survive.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4"),
                Clip::new("w.mp4").offset(Duration::from_secs(30)),
            ])
            .audio_track(vec![Clip::new("a.mp3")])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(&t, &Command::RippleDelete { clip: v }).unwrap();
        assert_eq!(
            out.video_tracks()[0].clips.len(),
            1,
            "grouped video clip removed, ungrouped one kept"
        );
        assert_eq!(
            out.audio_tracks()[0].clips.len(),
            0,
            "grouped audio clip removed"
        );
    }

    /// Replaces `apply_trim_clip_should_not_propagate_to_grouped_member`, which
    /// pinned the behaviour #1813 overturned: a group exists so that its members are
    /// edited together, and a trim that stops at the addressed clip loses A/V sync
    /// on the most frequent edit there is.
    #[test]
    fn trim_clip_should_propagate_to_every_group_member() {
        let t = timeline_with(2);
        let (a, b) = (clip_id(&t, 0), clip_id(&t, 1));
        let t = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let out = apply(
            &t,
            &Command::TrimClip {
                clip: a,
                in_point: Some(Duration::from_secs(1)),
                out_point: Some(Duration::from_secs(3)),
            },
        )
        .unwrap();
        // The member carried no explicit window: an unset in-point reads as zero, so
        // it follows the +1s head trim; an unset out-point is the end of a file whose
        // length `apply` cannot know, so the tail does not move.
        assert_eq!(
            out.video_tracks()[0].clips[1].in_point,
            Some(Duration::from_secs(1))
        );
        assert_eq!(out.video_tracks()[0].clips[1].out_point, None);
    }

    #[test]
    fn trim_clip_should_carry_the_delta_not_the_value_to_a_member() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::from_secs(2), Duration::from_secs(6)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::from_secs(10), Duration::from_secs(14)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::TrimClip {
                clip: v,
                in_point: Some(Duration::from_secs(3)),
                out_point: Some(Duration::from_secs(5)),
            },
        )
        .unwrap();
        // +1s on the head, -1s on the tail, applied to the member's own window
        // rather than copied from the addressed clip's absolute values.
        assert_eq!(
            out.audio_tracks()[0].clips[0].in_point,
            Some(Duration::from_secs(11))
        );
        assert_eq!(
            out.audio_tracks()[0].clips[0].out_point,
            Some(Duration::from_secs(13))
        );
    }

    #[test]
    fn trim_propagation_should_scale_by_each_member_speed() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4")
                    .trim(Duration::ZERO, Duration::from_secs(8))
                    .with_speed(2.0),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::TrimClip {
                clip: v,
                in_point: None,
                out_point: Some(Duration::from_secs(4)),
            },
        )
        .unwrap();
        // The video runs at 2x, so cutting 4s of its source is 2s of timeline; the
        // audio runs at 1x and must lose 2s of its own source, not 4s. A plain
        // source-time delta would leave it at 0s and the two would end apart.
        assert_eq!(
            out.audio_tracks()[0].clips[0].out_point,
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn trim_propagation_should_clamp_a_member_instead_of_inverting_it() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(10)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(1)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::TrimClip {
                clip: v,
                in_point: Some(Duration::from_secs(5)),
                out_point: Some(Duration::from_secs(10)),
            },
        )
        .unwrap();
        let audio = &out.audio_tracks()[0].clips[0];
        // The member holds only 1s, so the +5s head trim stops at its own tail
        // rather than producing a window that runs backwards. `apply` performs no
        // I/O, so this is the only clamp available to it.
        assert_eq!(audio.in_point, Some(Duration::from_secs(1)));
        assert_eq!(audio.out_point, Some(Duration::from_secs(1)));
        // The clamp is not silent: a member left with nothing to play is reported,
        // so a host can tell the user which half of the pair ran out.
        let id = audio.id;
        assert!(
            out.validate()
                .iter()
                .any(|i| matches!(i, crate::TimelineIssue::EmptyFootprint { clip } if *clip == id)),
            "a clamped-empty member should be reported by validate"
        );
    }

    #[test]
    fn trim_should_not_propagate_an_unset_out_point() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::TrimClip {
                clip: v,
                in_point: Some(Duration::from_secs(1)),
                out_point: None,
            },
        )
        .unwrap();
        let audio = &out.audio_tracks()[0].clips[0];
        // Clearing the out-point means "to end of file", a position `apply` cannot
        // know, so the tail cannot be expressed as a delta and the member keeps its
        // own. The head still follows.
        assert_eq!(audio.in_point, Some(Duration::from_secs(1)));
        assert_eq!(audio.out_point, Some(Duration::from_secs(4)));
    }

    #[test]
    fn ripple_trim_should_propagate_to_every_group_member_and_ripple_each_track() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
                Clip::new("v2.mp4")
                    .trim(Duration::ZERO, Duration::from_secs(4))
                    .offset(Duration::from_secs(4)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
                Clip::new("a2.mp4")
                    .trim(Duration::ZERO, Duration::from_secs(4))
                    .offset(Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::RippleTrim {
                clip: v,
                // An explicit head: `Clip::duration` reads an unset edge as unknown,
                // and `RippleTrim` shifts nothing when the footprint is unknown.
                in_point: Some(Duration::ZERO),
                out_point: Some(Duration::from_secs(3)),
            },
        )
        .unwrap();
        assert_eq!(
            out.audio_tracks()[0].clips[0].out_point,
            Some(Duration::from_secs(3)),
            "the linked member is trimmed too"
        );
        // Each member closes the gap on its own track, so the two following clips
        // stay level with each other.
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            Duration::from_secs(3)
        );
        assert_eq!(
            out.audio_tracks()[0].clips[1].offset,
            Duration::from_secs(3)
        );
    }

    /// Replaces `apply_split_clip_should_keep_both_halves_in_the_group`, which pinned
    /// the behaviour #1813 measured as a tear: with both halves in one group, a later
    /// `MoveClip` on either half dragged the other half on the same track.
    #[test]
    fn split_clip_should_put_the_right_halves_in_one_new_group() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(10)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v] }).unwrap();
        let g = t.video_tracks()[0].clips[0].group;
        assert!(g.is_some());
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: v,
                at: Duration::from_secs(4),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 2);
        assert_eq!(
            out.video_tracks()[0].clips[0].group,
            g,
            "the left half keeps the original group"
        );
        let right = out.video_tracks()[0].clips[1].group;
        assert!(right.is_some(), "the right half is still linked");
        assert_ne!(right, g, "but to its own side of the cut, not to the left");
    }

    /// A video and an audio clip, linked, each four seconds from the top.
    fn linked_pair() -> (Timeline, ClipId, ClipId) {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        (t, v, a)
    }

    #[test]
    fn split_clip_should_razor_every_group_member_that_spans_the_cut() {
        let (t, v, _a) = linked_pair();
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: v,
                at: Duration::from_secs(2),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 2);
        assert_eq!(
            out.audio_tracks()[0].clips.len(),
            2,
            "the linked audio is razored at the same timeline position"
        );
        assert_eq!(
            out.audio_tracks()[0].clips[1].offset,
            Duration::from_secs(2)
        );
        assert_eq!(
            out.audio_tracks()[0].clips[1].in_point,
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn split_clip_should_skip_a_group_member_that_does_not_span_the_cut() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(8)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(2)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: v,
                at: Duration::from_secs(5),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 2);
        // The audio ends at 2s, so the cut is past it. A group whose members are not
        // aligned is still editable: the member that cannot be cut is left alone
        // rather than failing the razor.
        assert_eq!(out.audio_tracks()[0].clips.len(), 1);
        assert_eq!(
            out.audio_tracks()[0].clips[0].out_point,
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn moving_one_half_after_a_grouped_split_should_not_move_the_other_half() {
        let (t, v, _a) = linked_pair();
        let split = apply(
            &t,
            &Command::SplitClip {
                clip: v,
                at: Duration::from_secs(2),
            },
        )
        .unwrap();
        let right = split.video_tracks()[0].clips[1].id;
        let out = apply(
            &split,
            &Command::MoveClip {
                clip: right,
                offset: Duration::from_secs(9),
            },
        )
        .unwrap();
        // Before #1813 both halves carried one group id, so this move dragged the
        // left half from 0s to 7s and tore the material apart.
        assert_eq!(out.video_tracks()[0].clips[0].offset, Duration::ZERO);
        assert_eq!(
            out.video_tracks()[0].clips[1].offset,
            Duration::from_secs(9)
        );
        // The right halves are linked to each other, so the audio right half follows.
        assert_eq!(
            out.audio_tracks()[0].clips[1].offset,
            Duration::from_secs(9)
        );
        assert_eq!(out.audio_tracks()[0].clips[0].offset, Duration::ZERO);
    }

    #[test]
    fn split_clip_should_cut_a_ramp_through_its_curve() {
        // A ramp from 1x to 2x over 2 s, then held at 2x, over 5 s of source: it
        // consumes 3 s of source in its first 2 s and lasts 3 s. Cut at 2 s, the left
        // half ends 3 s into the source and the right starts its curve at 2x.
        // Mutation: cutting at the mean rate (5/3) puts the split at 3.33 s.
        use ff_filter::{AnimationTrack, Easing, Keyframe};
        let ramp = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 1.0, Easing::Linear))
            .push(Keyframe::new(Duration::from_secs(2), 2.0, Easing::Linear));
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4")
                    .trim(Duration::ZERO, Duration::from_secs(5))
                    .with_speed_track(ramp),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let whole = clip_footprint(&t.video_tracks()[0].clips[0]).unwrap();
        assert!((whole.as_secs_f64() - 3.0).abs() < 1e-6, "{whole:?}");
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: v,
                at: Duration::from_secs(2),
            },
        )
        .unwrap();
        let (left, right) = (
            &out.video_tracks()[0].clips[0],
            &out.video_tracks()[0].clips[1],
        );
        let cut = left.out_point.unwrap().as_secs_f64();
        assert!((cut - 3.0).abs() < 1e-6, "left ends at {cut}");
        assert_eq!(right.in_point, left.out_point);
        let right_curve = right.speed_track.as_ref().unwrap();
        assert!((right_curve.value_at(Duration::ZERO) - 2.0).abs() < 1e-9);
        let total = clip_footprint(left).unwrap() + clip_footprint(right).unwrap();
        assert!(
            (total.as_secs_f64() - 3.0).abs() < 1e-6,
            "the halves keep the length"
        );
    }

    fn ramp_1x_to_2x_over_1s() -> ff_filter::AnimationTrack<f64> {
        use ff_filter::{AnimationTrack, Easing, Keyframe};
        AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 1.0, Easing::Linear))
            .push(Keyframe::new(Duration::from_secs(1), 2.0, Easing::Linear))
    }

    #[test]
    fn a_head_trim_should_keep_the_speeds_of_the_material_a_ramp_keeps() {
        // 5 s of source ramping 1x to 2x over 1 s lasts 1 + 3.5 / 2 = 2.75 s. Cutting
        // the first 1.5 s of source, which the curve took 1 s to play, leaves 3.5 s at
        // 2x: 1.75 s. A grouped unramped clip moves its in-point by the same 1 s and
        // lasts as long. Mutation: a curve left anchored replays the ramp on the kept
        // material, 2.0 s, and the pair falls out of step.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4")
                    .trim(Duration::ZERO, Duration::from_secs(5))
                    .with_speed_track(ramp_1x_to_2x_over_1s()),
            ])
            .audio_track(vec![
                Clip::new("a.wav").trim(Duration::ZERO, Duration::from_millis(2_750)),
            ])
            .build()
            .unwrap();
        let (v, a) = (
            t.video_tracks()[0].clips[0].id,
            t.audio_tracks()[0].clips[0].id,
        );
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::TrimClip {
                clip: v,
                in_point: Some(Duration::from_millis(1_500)),
                out_point: Some(Duration::from_secs(5)),
            },
        )
        .unwrap();
        let video = &out.video_tracks()[0].clips[0];
        let audio = &out.audio_tracks()[0].clips[0];
        let (vf, af) = (
            clip_footprint(video).unwrap(),
            clip_footprint(audio).unwrap(),
        );
        assert!((vf.as_secs_f64() - 1.75).abs() < 1e-6, "video {vf:?}");
        assert!((af.as_secs_f64() - 1.75).abs() < 1e-6, "audio {af:?}");
        let curve = video.speed_track.as_ref().unwrap();
        assert!((curve.value_at(Duration::ZERO) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn split_clip_should_give_an_untrimmed_ramps_left_half_its_length() {
        // An untrimmed clip has no in-point; its left half must still count its length
        // from the start of the file. Mutation: leaving the in-point unset gives the
        // left half no source span, so its rate falls back to the curve's start.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").with_speed_track(ramp_1x_to_2x_over_1s()),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: v,
                at: Duration::from_millis(500),
            },
        )
        .unwrap();
        let left = &out.video_tracks()[0].clips[0];
        assert_eq!(left.in_point, Some(Duration::ZERO));
        let f = clip_footprint(left).unwrap();
        assert!((f.as_secs_f64() - 0.5).abs() < 1e-6, "{f:?}");
    }

    #[test]
    fn split_clip_should_keep_the_length_of_an_eased_ramp() {
        // Cut inside an eased segment, the halves together last as long as the whole.
        // Mutation: moving the keyframes restarts the easing and adds up to 30 ms.
        use ff_filter::{AnimationTrack, Easing, Keyframe};
        let eased = AnimationTrack::new()
            .push(Keyframe::new(Duration::ZERO, 1.0, Easing::EaseIn))
            .push(Keyframe::new(Duration::from_secs(1), 2.0, Easing::Linear));
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4")
                    .trim(Duration::ZERO, Duration::from_secs(5))
                    .with_speed_track(eased),
            ])
            .build()
            .unwrap();
        let whole = clip_footprint(&t.video_tracks()[0].clips[0]).unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        for ms in [250, 500, 750] {
            let out = apply(
                &t,
                &Command::SplitClip {
                    clip: v,
                    at: Duration::from_millis(ms),
                },
            )
            .unwrap();
            let c = &out.video_tracks()[0].clips;
            let sum = clip_footprint(&c[0]).unwrap() + clip_footprint(&c[1]).unwrap();
            let gap = (sum.as_secs_f64() - whole.as_secs_f64()).abs();
            assert!(gap < 1e-3, "cut at {ms} ms: {sum:?} against {whole:?}");
        }
    }

    #[test]
    fn split_clip_should_leave_an_ungrouped_clip_ungrouped() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let before = t.next_group_id;
        let out = apply(
            &t,
            &Command::SplitClip {
                clip: v,
                at: Duration::from_secs(2),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips[0].group, None);
        assert_eq!(out.video_tracks()[0].clips[1].group, None);
        assert_eq!(
            out.next_group_id, before,
            "an ungrouped razor mints no group id"
        );
    }

    /// A locked video track holding one clip, plus an unlocked audio track holding
    /// one, so a grouped edit can cross the boundary.
    fn locked_and_unlocked() -> (Timeline, ClipId, ClipId, TrackId) {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track_with(
                Track::new(vec![
                    Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
                ])
                .locked(true),
            )
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let locked_clip = t.video_tracks()[0].clips[0].id;
        let free_clip = t.audio_tracks()[0].clips[0].id;
        let locked_track = t.video_tracks()[0].id;
        (t, locked_clip, free_clip, locked_track)
    }

    /// Three video tracks, the first locked, and one audio track.
    fn three_tracks() -> (Timeline, [TrackId; 3], TrackId) {
        let t = Timeline::builder()
            .canvas(320, 240)
            .frame_rate(30.into())
            .video_track_with(Track::new(vec![Clip::new("a.mp4")]).locked(true))
            .video_track(vec![Clip::new("b.mp4")])
            .video_track(vec![Clip::new("c.mp4")])
            .audio_track(vec![Clip::new("d.wav")])
            .audio_track(vec![Clip::new("e.wav")])
            .audio_track(vec![Clip::new("f.wav")])
            .build()
            .unwrap();
        let v = [
            t.video_tracks()[0].id,
            t.video_tracks()[1].id,
            t.video_tracks()[2].id,
        ];
        let audio = t.audio_tracks()[0].id;
        (t, v, audio)
    }

    #[test]
    fn track_flag_commands_should_set_their_flag_and_undo() {
        // Mutation: any of the arms left a no-op.
        let (t, [locked, ..], _) = three_tracks();
        let mut editor = crate::Editor::new(t.clone());
        let cases: [(Command, fn(&Track) -> bool); 4] = [
            (
                Command::SetTrackMute {
                    track: locked,
                    mute: true,
                },
                |tr| tr.mute,
            ),
            (
                Command::SetTrackSolo {
                    track: locked,
                    solo: true,
                },
                |tr| tr.solo,
            ),
            (
                Command::SetTrackEnabled {
                    track: locked,
                    enabled: false,
                },
                |tr| !tr.enabled,
            ),
            (
                Command::RenameTrack {
                    track: locked,
                    name: "Titles".to_string(),
                },
                |tr| tr.name == "Titles",
            ),
        ];
        for (command, changed) in cases {
            // The track is locked: these leave its contents alone, so it accepts them.
            let after = editor.apply(&command).unwrap().clone();
            assert!(changed(&after.video_tracks()[0]), "{command:?}");
            let undone = editor.undo().unwrap();
            assert!(!changed(&undone.video_tracks()[0]), "undo of {command:?}");
        }
    }

    #[test]
    fn muting_or_disabling_a_track_should_take_it_out_of_the_scene() {
        let (t, [_, b, _], _) = three_tracks();
        for command in [
            Command::SetTrackMute {
                track: b,
                mute: true,
            },
            Command::SetTrackEnabled {
                track: b,
                enabled: false,
            },
        ] {
            let scene = apply(&t, &command).unwrap().to_scene();
            assert!(scene.video_tracks[1].placements.is_empty(), "{command:?}");
        }
        assert_eq!(t.to_scene().video_tracks[1].placements.len(), 1);
    }

    #[test]
    fn move_track_should_reorder_within_its_list_and_keep_its_id() {
        // Mutation: inserting at the index before removing the track shifts it one
        // place too far.
        let (t, [a, b, c], audio) = three_tracks();
        let ids = |t: &Timeline| t.video_tracks().iter().map(|tr| tr.id).collect::<Vec<_>>();
        let moved = apply(&t, &Command::MoveTrack { track: c, index: 0 }).unwrap();
        assert_eq!(ids(&moved), vec![c, a, b]);
        let moved = apply(&t, &Command::MoveTrack { track: a, index: 1 }).unwrap();
        assert_eq!(ids(&moved), vec![b, a, c]);
        let moved = apply(
            &t,
            &Command::MoveTrack {
                track: a,
                index: 99,
            },
        )
        .unwrap();
        assert_eq!(
            ids(&moved),
            vec![b, c, a],
            "past the end is the last position"
        );
        let audio_ids = |t: &Timeline| t.audio_tracks().iter().map(|tr| tr.id).collect::<Vec<_>>();
        let [d, e, f] = [
            t.audio_tracks()[0].id,
            t.audio_tracks()[1].id,
            t.audio_tracks()[2].id,
        ];
        assert_eq!(audio, d);
        let moved = apply(&t, &Command::MoveTrack { track: f, index: 0 }).unwrap();
        assert_eq!(
            audio_ids(&moved),
            vec![f, d, e],
            "an audio track moves in its own list"
        );
        assert_eq!(
            ids(&moved),
            vec![a, b, c],
            "and the video list is untouched"
        );

        // Undone through the editor, the order is the original one.
        let mut editor = crate::Editor::new(t.clone());
        editor
            .apply(&Command::MoveTrack { track: c, index: 0 })
            .unwrap();
        assert_eq!(ids(editor.undo().unwrap()), vec![a, b, c]);
    }

    #[test]
    fn track_commands_should_refuse_an_unknown_track() {
        let (t, _, _) = three_tracks();
        let ghost = TrackId::from_raw(9_999);
        for command in [
            Command::SetTrackMute {
                track: ghost,
                mute: true,
            },
            Command::SetTrackSolo {
                track: ghost,
                solo: true,
            },
            Command::SetTrackEnabled {
                track: ghost,
                enabled: false,
            },
            Command::RenameTrack {
                track: ghost,
                name: String::new(),
            },
            Command::MoveTrack {
                track: ghost,
                index: 0,
            },
        ] {
            assert!(
                matches!(apply(&t, &command), Err(EditError::TrackNotFound { id }) if id == ghost),
                "{command:?}"
            );
        }
    }

    #[test]
    fn disabling_a_clip_should_disable_its_group_and_nothing_else() {
        // Mutation: setting the flag on the named clip only leaves the sound on.
        let (t, v, a) = linked_pair();
        let off = apply(
            &t,
            &Command::SetClipProperty {
                clip: v,
                property: ClipProperty::Enabled(false),
            },
        )
        .unwrap();
        let clip = |t: &Timeline, id| clip_of(t, id).unwrap().clone();
        assert!(!clip(&off, v).enabled);
        assert!(
            !clip(&off, a).enabled,
            "the linked sound goes with its picture"
        );
        assert_eq!(clip(&off, v).offset, clip(&t, v).offset, "nothing moves");
        let on = apply(
            &off,
            &Command::SetClipProperty {
                clip: a,
                property: ClipProperty::Enabled(true),
            },
        )
        .unwrap();
        assert!(clip(&on, v).enabled && clip(&on, a).enabled);
    }

    #[test]
    fn disabling_a_clip_grouped_with_a_locked_one_should_be_refused() {
        // Mutation: checking only the named clip's track lets the toggle reach a
        // locked member through its group.
        let (mut t, locked, free, track) = locked_and_unlocked();
        // Grouping is itself refused across a locked track, so link them by hand.
        let group = GroupId::from_raw(t.next_group_id.max(1));
        t.next_group_id = t.next_group_id.max(1) + 1;
        for tr in t.video_tracks.iter_mut().chain(t.audio_tracks.iter_mut()) {
            for c in &mut tr.clips {
                if c.id == locked || c.id == free {
                    c.group = Some(group);
                }
            }
        }
        let out = apply(
            &t,
            &Command::SetClipProperty {
                clip: free,
                property: ClipProperty::Enabled(false),
            },
        );
        assert!(
            matches!(out, Err(EditError::TrackLocked { id, .. }) if id == track),
            "{out:?}"
        );
    }

    #[test]
    fn move_clip_on_a_locked_track_should_be_refused() {
        let (t, clip, _free, track) = locked_and_unlocked();
        let out = apply(
            &t,
            &Command::MoveClip {
                clip,
                offset: Duration::from_secs(99),
            },
        );
        assert_eq!(out.unwrap_err(), EditError::TrackLocked { id: track });
    }

    #[test]
    fn add_clip_to_a_locked_track_should_be_refused() {
        let (t, _clip, _free, track) = locked_and_unlocked();
        let out = apply(
            &t,
            &Command::AddClip {
                track,
                clip: Box::new(Clip::new("new.mp4")),
            },
        );
        assert_eq!(out.unwrap_err(), EditError::TrackLocked { id: track });
    }

    #[test]
    fn remove_track_should_be_refused_when_the_track_is_locked() {
        let (t, _clip, _free, track) = locked_and_unlocked();
        let out = apply(&t, &Command::RemoveTrack { track });
        assert_eq!(out.unwrap_err(), EditError::TrackLocked { id: track });
    }

    #[test]
    fn move_clip_to_a_locked_destination_should_be_refused() {
        let (t, _clip, free, track) = locked_and_unlocked();
        // The clip itself sits on an unlocked track; the destination is the locked
        // one, which is the half a check on the source alone would miss.
        let out = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: free,
                to: track,
                offset: Duration::ZERO,
            },
        );
        assert_eq!(out.unwrap_err(), EditError::TrackLocked { id: track });
    }

    #[test]
    fn an_effect_command_on_a_locked_track_should_be_refused() {
        let (t, clip, _free, track) = locked_and_unlocked();
        let out = apply(
            &t,
            &Command::AddEffect {
                clip,
                kind: blur(4.0),
            },
        );
        assert_eq!(out.unwrap_err(), EditError::TrackLocked { id: track });
    }

    #[test]
    fn a_grouped_edit_reaching_a_locked_member_should_be_refused() {
        let (t, locked_clip, free_clip, track) = locked_and_unlocked();
        let t = apply(
            &t,
            &Command::GroupClips {
                clips: vec![free_clip, locked_clip],
            },
        );
        // Grouping itself names a clip on the locked track, so it is refused too.
        assert_eq!(t.unwrap_err(), EditError::TrackLocked { id: track });
    }

    #[test]
    fn a_grouped_move_should_be_refused_when_a_member_is_locked() {
        // Group first, then lock: the group exists, and the edit is addressed at the
        // member that is still free.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let video_track = t.video_tracks()[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let t = apply(
            &t,
            &Command::SetTrackLock {
                track: video_track,
                lock: true,
            },
        )
        .unwrap();

        let out = apply(
            &t,
            &Command::MoveClip {
                clip: a,
                offset: Duration::from_secs(9),
            },
        );
        assert_eq!(
            out.unwrap_err(),
            EditError::TrackLocked { id: video_track },
            "a grouped move must not half-apply because one member is locked"
        );
    }

    #[test]
    fn ungrouping_from_a_free_member_should_be_refused_when_another_is_locked() {
        // `UngroupClips` clears `group` on every member, so it writes to the locked
        // track even when the clip it names sits on a free one.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .audio_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let v = t.video_tracks()[0].clips[0].id;
        let a = t.audio_tracks()[0].clips[0].id;
        let video_track = t.video_tracks()[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let t = apply(
            &t,
            &Command::SetTrackLock {
                track: video_track,
                lock: true,
            },
        )
        .unwrap();

        let out = apply(&t, &Command::UngroupClips { clip: a });
        assert_eq!(
            out.unwrap_err(),
            EditError::TrackLocked { id: video_track },
            "ungrouping would have cleared the locked member's group"
        );
    }

    #[test]
    fn set_track_lock_should_release_a_locked_track() {
        let (t, clip, _free, track) = locked_and_unlocked();
        let unlocked = apply(&t, &Command::SetTrackLock { track, lock: false }).unwrap();
        assert!(!unlocked.video_tracks()[0].lock);
        let moved = apply(
            &unlocked,
            &Command::MoveClip {
                clip,
                offset: Duration::from_secs(9),
            },
        )
        .unwrap();
        assert_eq!(
            moved.video_tracks()[0].clips[0].offset,
            Duration::from_secs(9),
            "the edit goes through once the lock is released"
        );
    }

    #[test]
    fn a_batch_containing_a_locked_edit_should_change_nothing() {
        let (t, clip, free, track) = locked_and_unlocked();
        let out = apply(
            &t,
            &Command::Batch(vec![
                Command::MoveClip {
                    clip: free,
                    offset: Duration::from_secs(3),
                },
                Command::MoveClip {
                    clip,
                    offset: Duration::from_secs(9),
                },
            ]),
        );
        assert_eq!(
            out.unwrap_err(),
            EditError::InBatch {
                index: 1,
                error: Box::new(EditError::TrackLocked { id: track }),
            }
        );
    }

    #[test]
    fn timeline_level_commands_should_be_unaffected_by_a_lock() {
        let (t, _clip, _free, _track) = locked_and_unlocked();
        let out = apply(&t, &Command::SetFrameRate { rate: 25.into() }).unwrap();
        assert_eq!(out.frame_rate(), 25.into());
        let out = apply(
            &out,
            &Command::SetCanvas {
                width: 640,
                height: 360,
            },
        )
        .unwrap();
        assert_eq!((out.canvas_width(), out.canvas_height()), (640, 360));
        // And a new track can still be added while another is locked.
        let out = apply(
            &out,
            &Command::AddTrack {
                kind: TrackKind::Video,
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks().len(), 2);
    }

    fn color_correct(brightness: f64) -> EffectKind {
        use crate::effect::Param;
        EffectKind::ColorCorrect {
            brightness: Param::Const(brightness),
            contrast: Param::Const(1.0),
            saturation: Param::Const(1.0),
            temperature: Param::Const(0.0),
            tint: Param::Const(0.0),
        }
    }

    fn blur(radius: f64) -> EffectKind {
        use crate::effect::Param;
        EffectKind::Blur {
            radius: Param::Const(radius),
        }
    }

    /// The effect ids on clip `i` of the first video track, in order.
    fn effect_ids(t: &Timeline, i: usize) -> Vec<EffectId> {
        t.video_tracks()[0].clips[i]
            .effects
            .iter()
            .map(|e| e.id)
            .collect()
    }

    #[test]
    fn apply_add_effect_should_append_with_a_fresh_id() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let out = apply(
            &t,
            &Command::AddEffect {
                clip: id,
                kind: color_correct(0.5),
            },
        )
        .unwrap();
        let effects = &out.video_tracks()[0].clips[0].effects;
        assert_eq!(effects.len(), 1);
        assert!(effects[0].id.is_set(), "the effect gets a document id");
        assert!(effects[0].enabled);
        // A second add mints a distinct id and appends after the first.
        let out2 = apply(
            &out,
            &Command::AddEffect {
                clip: id,
                kind: blur(3.0),
            },
        )
        .unwrap();
        let ids = effect_ids(&out2, 0);
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1], "each effect id is unique");
    }

    #[test]
    fn apply_add_effect_to_missing_clip_should_err() {
        let t = timeline_with(1);
        let err = apply(
            &t,
            &Command::AddEffect {
                clip: ClipId::UNSET,
                kind: color_correct(0.5),
            },
        )
        .unwrap_err();
        assert!(matches!(err, EditError::ClipNotFound { .. }));
    }

    #[test]
    fn apply_remove_effect_should_drop_the_addressed_effect() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let out = apply(
            &t,
            &Command::AddEffect {
                clip: id,
                kind: color_correct(0.5),
            },
        )
        .unwrap();
        let eff = effect_ids(&out, 0)[0];
        let out = apply(
            &out,
            &Command::RemoveEffect {
                clip: id,
                effect: eff,
            },
        )
        .unwrap();
        assert!(out.video_tracks()[0].clips[0].effects.is_empty());
    }

    #[test]
    fn apply_remove_effect_with_unknown_id_should_err() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let err = apply(
            &t,
            &Command::RemoveEffect {
                clip: id,
                effect: EffectId::UNSET,
            },
        )
        .unwrap_err();
        assert!(matches!(err, EditError::EffectNotFound { .. }));
    }

    #[test]
    fn apply_set_effect_kind_should_replace_params_and_keep_id() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let out = apply(
            &t,
            &Command::AddEffect {
                clip: id,
                kind: color_correct(0.5),
            },
        )
        .unwrap();
        let eff = effect_ids(&out, 0)[0];
        let out = apply(
            &out,
            &Command::SetEffectKind {
                clip: id,
                effect: eff,
                kind: blur(2.0),
            },
        )
        .unwrap();
        let e = &out.video_tracks()[0].clips[0].effects[0];
        assert_eq!(e.id, eff, "the id is preserved across a kind change");
        assert!(matches!(e.kind, EffectKind::Blur { .. }));
    }

    #[test]
    fn apply_set_effect_enabled_should_toggle_and_drop_from_chain() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let out = apply(
            &t,
            &Command::AddEffect {
                clip: id,
                kind: color_correct(0.5),
            },
        )
        .unwrap();
        let eff = effect_ids(&out, 0)[0];
        // Non-neutral color correction contributes an Eq step while enabled.
        assert_eq!(out.video_tracks()[0].clips[0].video_effect_chain().len(), 1);
        let out = apply(
            &out,
            &Command::SetEffectEnabled {
                clip: id,
                effect: eff,
                enabled: false,
            },
        )
        .unwrap();
        let c = &out.video_tracks()[0].clips[0];
        assert!(!c.effects[0].enabled);
        assert!(
            c.video_effect_chain().is_empty(),
            "a disabled effect is skipped in derivation but kept in the list"
        );
    }

    /// A clip with one blur effect, and the document that holds it.
    fn timeline_with_one_effect() -> (Timeline, ClipId, EffectId) {
        let t = timeline_with(1);
        let clip = clip_id(&t, 0);
        let t = apply(
            &t,
            &Command::AddEffect {
                clip,
                kind: blur(4.0),
            },
        )
        .unwrap();
        let effect = t.video_tracks()[0].clips[0].effects[0].id;
        (t, clip, effect)
    }

    #[test]
    fn set_clip_should_keep_an_effect_id_the_clip_already_has() {
        let (t, clip, effect) = timeline_with_one_effect();
        let mut patched = t.video_tracks()[0].clips[0].clone();
        patched.opacity = 0.5;
        let out = apply(
            &t,
            &Command::SetClip {
                clip,
                value: Box::new(patched),
            },
        )
        .unwrap();
        let after = &out.video_tracks()[0].clips[0];
        assert_eq!(after.opacity, 0.5, "the patch was applied");
        assert_eq!(
            after.effects[0].id, effect,
            "an edit that never touched the effect must not renumber it"
        );
    }

    #[test]
    fn set_clip_should_restamp_an_effect_id_the_clip_does_not_have() {
        let (t, clip, effect) = timeline_with_one_effect();
        let mut patched = t.video_tracks()[0].clips[0].clone();
        // Above `next_effect_id`, so keeping it would also collide with a later mint.
        patched.effects[0].id = EffectId::from_raw(9_000);
        let out = apply(
            &t,
            &Command::SetClip {
                clip,
                value: Box::new(patched),
            },
        )
        .unwrap();
        let after = out.video_tracks()[0].clips[0].effects[0].id;
        assert_ne!(after, EffectId::from_raw(9_000), "a foreign id is not kept");
        assert_ne!(after, effect, "nor is it silently mapped back");
        assert!(after.is_set());
    }

    #[test]
    fn set_clip_should_not_hand_out_a_duplicate_effect_id_afterwards() {
        let (t, clip, _effect) = timeline_with_one_effect();
        let mut patched = t.video_tracks()[0].clips[0].clone();
        // Exactly the value the document is about to mint: keeping a foreign id has
        // to be a real collision here, or this test would pass on a rule that keeps
        // whatever the patch carries.
        patched.effects[0].id = EffectId::from_raw(t.next_effect_id);
        let out = apply(
            &t,
            &Command::SetClip {
                clip,
                value: Box::new(patched),
            },
        )
        .unwrap();
        let out = apply(
            &out,
            &Command::AddEffect {
                clip,
                kind: blur(8.0),
            },
        )
        .unwrap();
        let ids: Vec<EffectId> = out.video_tracks()[0].clips[0]
            .effects
            .iter()
            .map(|e| e.id)
            .collect();
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "two effects share an id: {ids:?}");
    }

    #[test]
    fn set_clip_should_not_keep_the_same_effect_id_twice_in_one_patch() {
        let (t, clip, effect) = timeline_with_one_effect();
        // A host duplicating an effect row clones the struct, id included.
        let mut patched = t.video_tracks()[0].clips[0].clone();
        let duplicate = patched.effects[0].clone();
        patched.effects.push(duplicate);
        let out = apply(
            &t,
            &Command::SetClip {
                clip,
                value: Box::new(patched),
            },
        )
        .unwrap();
        let effects = &out.video_tracks()[0].clips[0].effects;
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0].id, effect, "the first occurrence keeps the id");
        assert_ne!(
            effects[1].id, effect,
            "the copy must not share it: two effects under one id is what unique ids rule out"
        );
    }

    #[test]
    fn apply_set_clip_should_stamp_effect_ids_on_the_patch() {
        // A SetClip patch built with `with_color_correction` carries an effect with
        // an UNSET id; installing it must mint a real, addressable document id.
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let patch = Clip::new("patched.mp4").with_color_correction(0.5, 1.0, 1.0);
        let out = apply(
            &t,
            &Command::SetClip {
                clip: id,
                value: Box::new(patch),
            },
        )
        .unwrap();
        let effects = &out.video_tracks()[0].clips[0].effects;
        assert_eq!(effects.len(), 1);
        assert!(
            effects[0].id.is_set(),
            "the patch's effect gets a fresh document id"
        );
    }

    #[test]
    fn apply_add_clip_should_stamp_effect_ids_on_a_caller_built_clip() {
        // A clip built with `with_color_correction` carries an effect with an UNSET
        // id; adding it must mint a real, document-unique id so it is addressable.
        let t = timeline_with(1);
        let track = track0(&t);
        let clip = Clip::new("built.mp4").with_color_correction(0.5, 1.0, 1.0);
        let out = apply(
            &t,
            &Command::AddClip {
                track,
                clip: Box::new(clip),
            },
        )
        .unwrap();
        let added = out.video_tracks()[0].clips.last().unwrap();
        assert_eq!(added.effects.len(), 1);
        assert!(
            added.effects[0].id.is_set(),
            "the caller-built effect gets a document id"
        );
    }

    #[test]
    fn apply_split_clip_should_remint_right_half_effect_ids() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let with_effect = apply(
            &t,
            &Command::Batch(vec![
                Command::TrimClip {
                    clip: id,
                    in_point: Some(Duration::ZERO),
                    out_point: Some(Duration::from_secs(10)),
                },
                Command::AddEffect {
                    clip: id,
                    kind: color_correct(0.5),
                },
            ]),
        )
        .unwrap();
        let left_effect = effect_ids(&with_effect, 0)[0];
        let out = apply(
            &with_effect,
            &Command::SplitClip {
                clip: id,
                at: Duration::from_secs(4),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 2);
        let left = clips[0].effects[0].id;
        let right = clips[1].effects[0].id;
        assert_eq!(
            left, left_effect,
            "the left half keeps the original effect id"
        );
        assert_ne!(
            left, right,
            "the right half's cloned effect is re-minted (document-unique)"
        );
    }

    #[test]
    fn apply_reorder_effects_should_apply_a_permutation() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let out = apply(
            &t,
            &Command::Batch(vec![
                Command::AddEffect {
                    clip: id,
                    kind: color_correct(0.5),
                },
                Command::AddEffect {
                    clip: id,
                    kind: blur(3.0),
                },
            ]),
        )
        .unwrap();
        let ids = effect_ids(&out, 0);
        let out = apply(
            &out,
            &Command::ReorderEffects {
                clip: id,
                order: vec![ids[1], ids[0]],
            },
        )
        .unwrap();
        assert_eq!(effect_ids(&out, 0), vec![ids[1], ids[0]]);
    }

    #[test]
    fn apply_reorder_effects_with_non_permutation_should_err_and_not_change() {
        let t = timeline_with(1);
        let id = clip_id(&t, 0);
        let out = apply(
            &t,
            &Command::Batch(vec![
                Command::AddEffect {
                    clip: id,
                    kind: color_correct(0.5),
                },
                Command::AddEffect {
                    clip: id,
                    kind: blur(3.0),
                },
            ]),
        )
        .unwrap();
        let ids = effect_ids(&out, 0);
        // An order that omits one id (not a full permutation) is rejected.
        let err = apply(
            &out,
            &Command::ReorderEffects {
                clip: id,
                order: vec![ids[0]],
            },
        )
        .unwrap_err();
        assert!(matches!(err, EditError::EffectNotFound { .. }));
        // An order naming an unknown id is rejected too.
        let err = apply(
            &out,
            &Command::ReorderEffects {
                clip: id,
                order: vec![ids[0], ids[1], EffectId::UNSET],
            },
        )
        .unwrap_err();
        assert!(matches!(err, EditError::EffectNotFound { .. }));
    }

    /// One video track and one audio track, each holding a file-backed clip.
    fn video_and_audio() -> (Timeline, ClipId, TrackId, TrackId) {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .audio_track(vec![
                Clip::new("a.mp3").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .build()
            .unwrap();
        let video_clip = t.video_tracks()[0].clips[0].id;
        let video_track = t.video_tracks()[0].id;
        let audio_track = t.audio_tracks()[0].id;
        (t, video_clip, video_track, audio_track)
    }

    fn text_clip() -> Clip {
        Clip::text(ff_format::TextSpec::new("TITLE")).trim(Duration::ZERO, Duration::from_secs(2))
    }

    /// The reported clip is the one the caller passed, which `Clip::text` leaves
    /// unset: `AddClip` mints the id, so there is no timeline clip to name.
    #[test]
    fn add_clip_should_refuse_a_generated_source_on_an_audio_track() {
        let (t, _v, _vt, audio_track) = video_and_audio();
        let err = apply(
            &t,
            &Command::AddClip {
                track: audio_track,
                clip: Box::new(text_clip()),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::ClipCannotServeTrack {
                clip: ClipId::UNSET,
                track: audio_track,
                kind: TrackKind::Audio,
            }
        );
    }

    #[test]
    fn move_clip_to_track_should_refuse_a_generated_source_on_an_audio_track() {
        let (t, _v, _vt, audio_track) = video_and_audio();
        // Put a title on the video track first, then try to carry it across.
        let t = apply(
            &t,
            &Command::AddClip {
                track: t.video_tracks()[0].id,
                clip: Box::new(text_clip()),
            },
        )
        .unwrap();
        let title = *t.video_tracks()[0].clips.last().map(|c| &c.id).unwrap();
        let err = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: title,
                to: audio_track,
                offset: Duration::ZERO,
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::ClipCannotServeTrack {
                clip: title,
                track: audio_track,
                kind: TrackKind::Audio,
            }
        );
    }

    /// The patch can change the source under a clip that is not moving.
    #[test]
    fn set_clip_should_refuse_a_patch_that_cannot_serve_the_holding_track() {
        let (t, _v, _vt, audio_track) = video_and_audio();
        let audio_clip = t.audio_tracks()[0].clips[0].id;
        let err = apply(
            &t,
            &Command::SetClip {
                clip: audio_clip,
                value: Box::new(text_clip()),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            EditError::ClipCannotServeTrack {
                clip: audio_clip,
                track: audio_track,
                kind: TrackKind::Audio,
            }
        );
    }

    /// The file-backed half of the rule needs to read the file, so it is not decided
    /// on the edit path and stays #1850's. This pins that it was not taken quietly.
    #[test]
    fn move_clip_to_track_should_accept_a_file_source_on_an_audio_track() {
        let (t, video_clip, _vt, audio_track) = video_and_audio();
        let out = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: video_clip,
                to: audio_track,
                offset: Duration::ZERO,
            },
        )
        .unwrap();
        assert_eq!(out.audio_tracks()[0].clips.len(), 2);
        assert!(out.video_tracks()[0].clips.is_empty());
    }

    #[test]
    fn move_clip_to_track_should_accept_any_source_on_a_video_track() {
        let (t, _v, video_track, _at) = video_and_audio();
        let t = apply(
            &t,
            &Command::AddClip {
                track: video_track,
                clip: Box::new(text_clip()),
            },
        )
        .unwrap();
        let title = *t.video_tracks()[0].clips.last().map(|c| &c.id).unwrap();
        // A second video track is a legitimate destination for a title.
        let t = apply(
            &t,
            &Command::AddTrack {
                kind: TrackKind::Video,
            },
        )
        .unwrap();
        let other = t.video_tracks()[1].id;
        let out = apply(
            &t,
            &Command::MoveClipToTrack {
                clip: title,
                to: other,
                offset: Duration::ZERO,
            },
        );
        assert!(out.is_ok(), "a title belongs on a video track: {out:?}");
    }

    /// A locked track refuses every edit before any other rule is consulted,
    /// so an edit that is both locked out and cross-kind reports the lock.
    #[test]
    fn a_locked_track_should_be_refused_before_the_kind_rule() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("v.mp4").trim(Duration::ZERO, Duration::from_secs(4)),
            ])
            .audio_track_with(
                Track::new(vec![
                    Clip::new("a.mp3").trim(Duration::ZERO, Duration::from_secs(4)),
                ])
                .locked(true),
            )
            .build()
            .unwrap();
        let audio_track = t.audio_tracks()[0].id;
        let err = apply(
            &t,
            &Command::AddClip {
                track: audio_track,
                clip: Box::new(text_clip()),
            },
        )
        .unwrap_err();
        assert_eq!(err, EditError::TrackLocked { id: audio_track });
    }

    #[test]
    fn batch_should_refuse_a_sub_command_that_cannot_serve_its_track() {
        let (t, _v, video_track, audio_track) = video_and_audio();
        let err = apply(
            &t,
            &Command::Batch(vec![
                Command::AddClip {
                    track: video_track,
                    clip: Box::new(text_clip()),
                },
                Command::AddClip {
                    track: audio_track,
                    clip: Box::new(text_clip()),
                },
            ]),
        )
        .unwrap_err();
        assert!(
            matches!(err, EditError::InBatch { index: 1, .. }),
            "the batch should name its second command, got {err:?}"
        );
        assert!(
            matches!(err.root(), EditError::ClipCannotServeTrack { track, .. } if *track == audio_track),
            "the batch should be refused for the audio sub-command, got {err:?}"
        );
    }

    fn secs(v: f64) -> Duration {
        Duration::from_secs_f64(v)
    }

    /// One video track: a 10 s clip at 0 and a 2 s clip right after it at 10 s.
    fn clip_then_neighbour() -> (Timeline, ClipId, ClipId) {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, secs(10.0)),
                Clip::new("b.mp4")
                    .trim(Duration::ZERO, secs(2.0))
                    .offset(secs(10.0)),
            ])
            .build()
            .unwrap();
        (t.clone(), clip_id(&t, 0), clip_id(&t, 1))
    }

    fn range(clip: ClipId, start: f64, end: f64) -> Command {
        Command::RippleDeleteRange {
            clip,
            start: secs(start),
            end: secs(end),
        }
    }

    #[test]
    fn ripple_delete_range_should_cut_the_middle_and_close_the_gap() {
        let (t, a, b) = clip_then_neighbour();
        let out = apply(&t, &range(a, 3.0, 5.0)).unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 3, "left piece, right piece, neighbour");
        let (left, right) = (&clips[0], &clips[1]);
        assert_eq!(left.id, a, "the left piece keeps the clip's id");
        assert_eq!(
            (left.offset, left.in_point, left.out_point),
            (secs(0.0), Some(secs(0.0)), Some(secs(3.0)))
        );
        assert_ne!(right.id, a, "the right piece is a new clip");
        assert!(right.id.is_set());
        assert_eq!(right.offset, secs(3.0), "the right piece closes the gap");
        assert_eq!(
            (right.in_point, right.out_point),
            (Some(secs(5.0)), Some(secs(10.0)))
        );
        let neighbour = clips.iter().find(|c| c.id == b).unwrap();
        assert_eq!(
            neighbour.offset,
            secs(8.0),
            "a later clip moves left by the range"
        );
    }

    #[test]
    fn ripple_delete_range_at_the_clip_start_should_keep_the_id_on_the_remainder() {
        let (t, a, _) = clip_then_neighbour();
        let next_before = t.next_clip_id;
        let out = apply(&t, &range(a, 0.0, 2.0)).unwrap();
        let first = &out.video_tracks()[0].clips[0];
        assert_eq!(
            first.id, a,
            "with no left piece, the remainder is still the clip"
        );
        assert_eq!((first.offset, first.in_point), (secs(0.0), Some(secs(2.0))));
        assert_eq!(out.next_clip_id, next_before, "no id was minted");
    }

    #[test]
    fn ripple_delete_range_to_the_clip_end_should_leave_only_the_left_piece() {
        let (t, a, b) = clip_then_neighbour();
        let out = apply(&t, &range(a, 7.0, 10.0)).unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 2);
        assert_eq!((clips[0].id, clips[0].out_point), (a, Some(secs(7.0))));
        assert_eq!((clips[1].id, clips[1].offset), (b, secs(7.0)));
    }

    #[test]
    fn ripple_delete_range_over_the_whole_clip_should_remove_it() {
        let (t, a, b) = clip_then_neighbour();
        let out = apply(&t, &range(a, 0.0, 10.0)).unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].id, clips[0].offset), (b, secs(0.0)));
    }

    #[test]
    fn ripple_delete_range_should_map_through_speed() {
        // 2x: 10 s of source plays in 5 s of timeline, so timeline 1..2 is source 2..4.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4")
                    .trim(Duration::ZERO, secs(10.0))
                    .with_speed(2.0),
            ])
            .build()
            .unwrap();
        let a = clip_id(&t, 0);
        let out = apply(&t, &range(a, 1.0, 2.0)).unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips[0].out_point, Some(secs(2.0)));
        assert_eq!(
            (clips[1].offset, clips[1].in_point),
            (secs(1.0), Some(secs(4.0)))
        );
    }

    #[test]
    fn ripple_delete_range_should_cut_every_group_member_and_regroup_the_right_pieces() {
        let (t, v, _vt, _at) = video_and_audio();
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let old_group = t.video_tracks()[0].clips[0].group;
        let out = apply(&t, &range(v, 1.0, 2.0)).unwrap();
        for (kind, clips) in [
            ("video", &out.video_tracks()[0].clips),
            ("audio", &out.audio_tracks()[0].clips),
        ] {
            assert_eq!(clips.len(), 2, "{kind}: both pieces remain");
            assert_eq!(
                clips[0].out_point,
                Some(secs(1.0)),
                "{kind}: left piece ends at the range"
            );
            assert_eq!(
                (clips[1].offset, clips[1].in_point),
                (secs(1.0), Some(secs(2.0))),
                "{kind}"
            );
            assert_eq!(
                clips[0].group, old_group,
                "{kind}: the left piece keeps the group"
            );
            assert_ne!(
                clips[1].group, old_group,
                "{kind}: the right piece is regrouped"
            );
        }
        assert_eq!(
            out.video_tracks()[0].clips[1].group,
            out.audio_tracks()[0].clips[1].group,
            "the right pieces are linked to each other"
        );
        assert_ne!(
            out.video_tracks()[0].clips[1].id,
            out.audio_tracks()[0].clips[1].id
        );
    }

    #[test]
    fn ripple_delete_range_outside_the_clip_should_fail_and_change_nothing() {
        let (t, a, _) = clip_then_neighbour();
        for (start, end) in [(5.0, 5.0), (6.0, 5.0), (8.0, 11.0)] {
            let err = apply(&t, &range(a, start, end)).unwrap_err();
            assert_eq!(
                err,
                EditError::RangeOutOfClip {
                    clip: a,
                    start: secs(start),
                    end: secs(end),
                }
            );
        }
        let (t2, _, b) = clip_then_neighbour();
        // Starts before the neighbour's offset.
        assert!(matches!(
            apply(&t2, &range(b, 9.0, 11.0)).unwrap_err(),
            EditError::RangeOutOfClip { .. }
        ));
    }

    #[test]
    fn ripple_delete_range_on_a_locked_track_should_be_refused() {
        let (t, clip, _free, track) = locked_and_unlocked();
        assert_eq!(
            apply(&t, &range(clip, 1.0, 2.0)).unwrap_err(),
            EditError::TrackLocked { id: track }
        );
    }
    #[test]
    fn ripple_delete_range_should_not_cut_a_group_member_the_gap_moves_into_the_range() {
        // `a` and `b` are grouped on one track. Closing the 3..8 gap in `a` moves `b`
        // from 10 s to 5 s, inside the range; it must be moved, not cut.
        let (t, a, b) = clip_then_neighbour();
        let t = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let out = apply(&t, &range(a, 3.0, 8.0)).unwrap();
        let clips = &out.video_tracks()[0].clips;
        let shape: Vec<(Duration, Option<Duration>, Option<Duration>)> = clips
            .iter()
            .map(|c| (c.offset, c.in_point, c.out_point))
            .collect();
        assert_eq!(
            shape,
            vec![
                (secs(0.0), Some(secs(0.0)), Some(secs(3.0))),
                (secs(3.0), Some(secs(8.0)), Some(secs(10.0))),
                (secs(5.0), Some(secs(0.0)), Some(secs(2.0))),
            ]
        );
        assert_eq!(
            clips[2].id, b,
            "the neighbour is untouched apart from its move"
        );
    }

    /// Video track: `a` 0..4 and `b` 4..8. Audio track: `d` 0..8. A marker at 5 s.
    fn two_tracks() -> (Timeline, ClipId, ClipId, ClipId) {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, secs(4.0)),
                Clip::new("b.mp4")
                    .trim(Duration::ZERO, secs(4.0))
                    .offset(secs(4.0)),
            ])
            .audio_track(vec![Clip::new("d.wav").trim(Duration::ZERO, secs(8.0))])
            .build()
            .unwrap();
        let t = apply(
            &t,
            &Command::AddMarker {
                marker: Marker::new(secs(5.0)),
            },
        )
        .unwrap();
        let (a, b) = (clip_id(&t, 0), clip_id(&t, 1));
        let d = t.audio_tracks()[0].clips[0].id;
        (t, a, b, d)
    }

    fn shot(secs_long: f64) -> Box<Clip> {
        Box::new(Clip::new("shot.mp4").trim(Duration::ZERO, secs(secs_long)))
    }

    fn spans(clips: &[Clip]) -> Vec<(Duration, Option<Duration>, Option<Duration>)> {
        clips
            .iter()
            .map(|c| (c.offset, c.in_point, c.out_point))
            .collect()
    }

    #[test]
    fn insert_should_open_the_gap_on_every_track_and_place_the_clip() {
        let (t, a, b, d) = two_tracks();
        let v = track0(&t);
        let out = apply(
            &t,
            &Command::InsertClip {
                track: v,
                clip: shot(2.0),
                at: secs(4.0),
            },
        )
        .unwrap();
        let video = &out.video_tracks()[0].clips;
        assert_eq!(
            spans(video),
            vec![
                (secs(0.0), Some(secs(0.0)), Some(secs(4.0))),
                (secs(4.0), Some(secs(0.0)), Some(secs(2.0))),
                (secs(6.0), Some(secs(0.0)), Some(secs(4.0))),
            ]
        );
        assert_eq!((video[0].id, video[2].id), (a, b));
        assert!(video[1].id.is_set() && ![a, b, d].contains(&video[1].id));
        // The audio straddling 4 s is cut there and its right piece moves.
        let audio = &out.audio_tracks()[0].clips;
        assert_eq!(
            spans(audio),
            vec![
                (secs(0.0), Some(secs(0.0)), Some(secs(4.0))),
                (secs(6.0), Some(secs(4.0)), Some(secs(8.0))),
            ]
        );
        assert_eq!(audio[0].id, d, "the left piece keeps the id");
        assert_ne!(audio[1].id, d);
        assert_eq!(out.markers()[0].pts, secs(7.0), "a later marker moves");
    }

    #[test]
    fn insert_should_open_a_gap_as_long_as_the_reinterpreted_clip() {
        // One second of a 60 fps file read at 30 fps occupies two seconds, so that is the
        // gap an insert opens (#1980). Mutation: reading `speed` in the footprint opens a
        // one-second gap and this fails.
        let (t, _, _, _) = two_tracks();
        let v = track0(&t);
        let mut clip = shot(1.0);
        clip.interpretation.frame_rate =
            Some(crate::FrameRateOverride::new(60.into(), 30.into()).unwrap());
        let out = apply(
            &t,
            &Command::InsertClip {
                track: v,
                clip,
                at: secs(4.0),
            },
        )
        .unwrap();
        let video = &out.video_tracks()[0].clips;
        assert_eq!(video[2].offset, secs(6.0), "{:?}", spans(video));
    }

    #[test]
    fn replace_source_should_keep_everything_but_the_source_and_the_proxy() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("old.mp4")
                    .trim(Duration::from_secs(1), Duration::from_secs(3))
                    .proxy("old_proxy.mp4"),
            ])
            .build()
            .unwrap();
        let clip = t.video_tracks()[0].clips[0].id;
        let t = apply(
            &t,
            &Command::AddEffect {
                clip,
                kind: blur(4.0),
            },
        )
        .unwrap();
        let before = t.video_tracks()[0].clips[0].clone();
        let out = apply(
            &t,
            &Command::ReplaceSource {
                clip,
                source: ClipSource::File("new.mp4".into()),
            },
        )
        .unwrap();
        let mut expected = before;
        expected.source = ClipSource::File("new.mp4".into());
        expected.proxy = None;
        // `Clip` has no equality of its own; its `Debug` text covers every field.
        assert_eq!(
            format!("{:?}", out.video_tracks()[0].clips[0]),
            format!("{expected:?}")
        );
    }

    #[test]
    fn replace_source_should_carry_to_a_grouped_member_of_the_same_file() {
        // The video's own sound is replaced with it; a separately recorded sound is
        // not. Mutation: replacing only the named clip leaves the sound on the old file.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("take.mp4").trim(Duration::ZERO, secs(2.0))])
            .audio_track(vec![Clip::new("take.mp4").trim(Duration::ZERO, secs(2.0))])
            .audio_track(vec![Clip::new("boom.wav").trim(Duration::ZERO, secs(2.0))])
            .build()
            .unwrap();
        let ids = [
            t.video_tracks()[0].clips[0].id,
            t.audio_tracks()[0].clips[0].id,
            t.audio_tracks()[1].clips[0].id,
        ];
        let t = apply(
            &t,
            &Command::GroupClips {
                clips: ids.to_vec(),
            },
        )
        .unwrap();
        let out = apply(
            &t,
            &Command::ReplaceSource {
                clip: ids[0],
                source: ClipSource::File("take2.mp4".into()),
            },
        )
        .unwrap();
        let path = |c: &Clip| c.source_path().map(Path::to_path_buf);
        assert_eq!(
            path(&out.video_tracks()[0].clips[0]),
            Some("take2.mp4".into())
        );
        assert_eq!(
            path(&out.audio_tracks()[0].clips[0]),
            Some("take2.mp4".into())
        );
        assert_eq!(
            path(&out.audio_tracks()[1].clips[0]),
            Some("boom.wav".into())
        );
    }

    #[test]
    fn replace_source_should_refuse_a_generated_source_for_a_grouped_sound() {
        let (t, v, _vt, at) = video_and_audio();
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(
            &t,
            &Command::SetClip {
                clip: a,
                value: Box::new(Clip::new("v.mp4").trim(Duration::ZERO, secs(4.0))),
            },
        )
        .unwrap();
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let err = apply(
            &t,
            &Command::ReplaceSource {
                clip: v,
                source: ClipSource::Solid(ff_format::Color::BLACK),
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, EditError::ClipCannotServeTrack { clip, track, .. } if clip == a && track == at),
            "{err:?}"
        );
    }

    #[test]
    fn replace_source_should_refuse_when_a_grouped_member_of_the_same_file_is_locked() {
        // The named clip is unlocked; its own sound is on a locked track, and a sound
        // of another file on a locked track does not block. Mutation: no lock guard
        // for the command replaces the locked sound.
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![Clip::new("take.mp4").trim(Duration::ZERO, secs(2.0))])
            .audio_track(vec![Clip::new("take.mp4").trim(Duration::ZERO, secs(2.0))])
            .audio_track(vec![Clip::new("boom.wav").trim(Duration::ZERO, secs(2.0))])
            .build()
            .unwrap();
        let video = t.video_tracks()[0].clips[0].id;
        let own = t.audio_tracks()[0].clips[0].id;
        let other = t.audio_tracks()[1].clips[0].id;
        let (own_track, other_track) = (t.audio_tracks()[0].id, t.audio_tracks()[1].id);
        let t = apply(
            &t,
            &Command::GroupClips {
                clips: vec![video, own, other],
            },
        )
        .unwrap();
        let replace = Command::ReplaceSource {
            clip: video,
            source: ClipSource::File("take2.mp4".into()),
        };
        let other_locked = apply(
            &t,
            &Command::SetTrackLock {
                track: other_track,
                lock: true,
            },
        )
        .unwrap();
        assert!(
            apply(&other_locked, &replace).is_ok(),
            "another file's track does not block"
        );
        let own_locked = apply(
            &t,
            &Command::SetTrackLock {
                track: own_track,
                lock: true,
            },
        )
        .unwrap();
        assert_eq!(
            apply(&own_locked, &replace).err(),
            Some(EditError::TrackLocked { id: own_track })
        );
    }

    #[test]
    fn replace_source_on_the_timeline_should_swap_every_use_but_a_proxy() {
        let t = Timeline::builder()
            .canvas(1920, 1080)
            .frame_rate(30.into())
            .video_track(vec![
                Clip::new("a.mp4").trim(Duration::ZERO, secs(1.0)),
                Clip::new("b.mp4")
                    .trim(Duration::ZERO, secs(1.0))
                    .proxy("a.mp4")
                    .offset(secs(1.0)),
            ])
            .audio_track(vec![Clip::new("a.mp4").trim(Duration::ZERO, secs(1.0))])
            .build()
            .unwrap();
        let out = apply(&t, &t.replace_source(Path::new("a.mp4"), "c.mp4")).unwrap();
        let path = |c: &Clip| c.source_path().map(Path::to_path_buf);
        let v = &out.video_tracks()[0].clips;
        assert_eq!(path(&v[0]), Some("c.mp4".into()));
        assert_eq!(path(&v[1]), Some("b.mp4".into()));
        assert_eq!(v[1].proxy.as_deref(), Some(Path::new("a.mp4")));
        assert_eq!(path(&out.audio_tracks()[0].clips[0]), Some("c.mp4".into()));
    }

    #[test]
    fn set_interpretation_should_refuse_a_frame_rate_that_is_not_positive() {
        let (t, a, _, _) = two_tracks();
        let interpretation = crate::Interpretation {
            frame_rate: Some(crate::FrameRateOverride {
                file: Rational::new(30, 1),
                read_as: Rational::new(0, 1),
                timing: crate::FrameTiming::Timestamps,
            }),
            ..crate::Interpretation::default()
        };
        assert_eq!(
            apply(
                &t,
                &Command::SetInterpretation {
                    clip: a,
                    interpretation
                }
            )
            .err(),
            Some(EditError::InvalidFrameRate(Rational::new(0, 1)))
        );
    }

    #[test]
    fn insert_should_relink_the_right_pieces_of_a_cut_group() {
        let (t, v, _vt, _at) = video_and_audio();
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let old = t.video_tracks()[0].clips[0].group;
        let out = apply(
            &t,
            &Command::InsertClip {
                track: track0(&t),
                clip: shot(1.0),
                at: secs(2.0),
            },
        )
        .unwrap();
        let vr = out.video_tracks()[0]
            .clips
            .iter()
            .find(|c| c.offset == secs(3.0))
            .unwrap();
        let ar = out.audio_tracks()[0]
            .clips
            .iter()
            .find(|c| c.offset == secs(3.0))
            .unwrap();
        assert_eq!(
            vr.group, ar.group,
            "the right pieces stay linked to each other"
        );
        assert!(vr.group.is_some());
        assert_ne!(vr.group, old, "and not to the left pieces");
        assert_eq!(out.video_tracks()[0].clips[0].group, old);
    }

    #[test]
    fn insert_should_move_a_later_same_track_group_member_not_cut_it() {
        // `a` 0..10 and `b` 10..12 grouped on one track; inserting at 3 s must
        // cut `a` and move `b`, deciding each from where it was.
        let (t, a, b) = clip_then_neighbour();
        let t = apply(&t, &Command::GroupClips { clips: vec![a, b] }).unwrap();
        let out = apply(
            &t,
            &Command::InsertClip {
                track: track0(&t),
                clip: shot(5.0),
                at: secs(3.0),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        let moved = clips.iter().find(|c| c.id == b).unwrap();
        assert_eq!(
            (moved.offset, moved.in_point, moved.out_point),
            (secs(15.0), Some(secs(0.0)), Some(secs(2.0)))
        );
        assert_eq!(clips.len(), 4, "left of a, the shot, right of a, b");
    }

    #[test]
    fn overwrite_should_handle_every_partial_cover_and_touch_no_other_track() {
        // Video: a 0..4, b 4..8. Overwrite 3..5 covers a's tail and b's head.
        let (t, a, b, d) = two_tracks();
        let v = track0(&t);
        let out = apply(
            &t,
            &Command::OverwriteClip {
                track: v,
                clip: shot(2.0),
                at: secs(3.0),
            },
        )
        .unwrap();
        let video = &out.video_tracks()[0].clips;
        assert_eq!(
            spans(video),
            vec![
                (secs(0.0), Some(secs(0.0)), Some(secs(3.0))),
                (secs(3.0), Some(secs(0.0)), Some(secs(2.0))),
                (secs(5.0), Some(secs(1.0)), Some(secs(4.0))),
            ]
        );
        assert_eq!(
            (video[0].id, video[2].id),
            (a, b),
            "each surviving side keeps its id"
        );
        let audio = &out.audio_tracks()[0].clips;
        assert_eq!(
            spans(audio),
            vec![(secs(0.0), Some(secs(0.0)), Some(secs(8.0)))]
        );
        assert_eq!(audio[0].id, d);
        assert_eq!(out.markers()[0].pts, secs(5.0), "nothing moves");
    }

    #[test]
    fn overwrite_inside_a_clip_should_keep_both_sides() {
        let (t, a, b) = clip_then_neighbour();
        let out = apply(
            &t,
            &Command::OverwriteClip {
                track: track0(&t),
                clip: shot(2.0),
                at: secs(3.0),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(
            spans(clips),
            vec![
                (secs(0.0), Some(secs(0.0)), Some(secs(3.0))),
                (secs(3.0), Some(secs(0.0)), Some(secs(2.0))),
                (secs(5.0), Some(secs(5.0)), Some(secs(10.0))),
                (secs(10.0), Some(secs(0.0)), Some(secs(2.0))),
            ]
        );
        assert_eq!(clips[0].id, a);
        assert_ne!(clips[2].id, a, "the right side is a new clip");
        assert_eq!(clips[3].id, b, "the next clip does not move");
    }

    #[test]
    fn overwrite_covering_a_whole_clip_should_remove_it() {
        let (t, a, b, _) = two_tracks();
        let out = apply(
            &t,
            &Command::OverwriteClip {
                track: track0(&t),
                clip: shot(4.0),
                at: secs(4.0),
            },
        )
        .unwrap();
        let clips = &out.video_tracks()[0].clips;
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].id, a);
        assert!(clips.iter().all(|c| c.id != b), "b was entirely covered");
    }

    #[test]
    fn overwrite_should_leave_a_linked_partner_uncut() {
        let (t, v, _vt, _at) = video_and_audio();
        let a = t.audio_tracks()[0].clips[0].id;
        let t = apply(&t, &Command::GroupClips { clips: vec![v, a] }).unwrap();
        let out = apply(
            &t,
            &Command::OverwriteClip {
                track: track0(&t),
                clip: shot(1.0),
                at: secs(1.0),
            },
        )
        .unwrap();
        assert_eq!(out.video_tracks()[0].clips.len(), 3);
        assert_eq!(
            spans(&out.audio_tracks()[0].clips),
            vec![(secs(0.0), Some(secs(0.0)), Some(secs(4.0)))],
            "the voice under the picture is kept"
        );
    }

    #[test]
    fn placing_a_clip_of_unknown_length_should_fail_and_change_nothing() {
        let (t, _, _, _) = two_tracks();
        for cmd in [
            Command::InsertClip {
                track: track0(&t),
                clip: Box::new(Clip::new("open.mp4")),
                at: secs(1.0),
            },
            Command::OverwriteClip {
                track: track0(&t),
                clip: Box::new(Clip::new("open.mp4")),
                at: secs(1.0),
            },
        ] {
            assert_eq!(
                apply(&t, &cmd).unwrap_err(),
                EditError::PlacementLengthUnknown
            );
        }
    }

    #[test]
    fn placing_a_clip_a_track_cannot_serve_should_fail() {
        let (t, _v, _video_track, audio_track) = video_and_audio();
        let err = apply(
            &t,
            &Command::InsertClip {
                track: audio_track,
                clip: Box::new(text_clip()),
                at: secs(1.0),
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, EditError::ClipCannotServeTrack { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn insert_should_be_refused_by_a_locked_track_it_would_change() {
        // The video track is locked and its clip runs 0..4. Inserting on the unlocked
        // audio track at 1 s would cut that clip, so the lock refuses it; at 4 s
        // nothing on the locked track would change, so it goes through.
        let (t, _clip, free, track) = locked_and_unlocked();
        let audio = t.audio_tracks()[0].id;
        let at = |s: f64| Command::InsertClip {
            track: audio,
            clip: Box::new(Clip::new("x.wav").trim(Duration::ZERO, secs(1.0))),
            at: secs(s),
        };
        assert_eq!(
            apply(&t, &at(1.0)).unwrap_err(),
            EditError::TrackLocked { id: track }
        );
        let out = apply(&t, &at(4.0)).unwrap();
        assert!(out.audio_tracks()[0].clips.iter().any(|c| c.id == free));
        assert_eq!(out.audio_tracks()[0].clips.len(), 2);
    }
}
