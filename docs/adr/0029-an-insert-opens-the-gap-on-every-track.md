---
status: "accepted"
date: 2026-12-20
decision-makers: itsakeyfut
---

# An insert opens the gap on every track, and an overwrite changes only its own

## Context and Problem Statement

Three-point editing places a clip at a timeline position in one of two ways (#1825). An **insert**
makes room for the clip; an **overwrite** replaces what is there. Before this, the model had only
`AddClip`, which appends to a track's list with whatever offset the clip carries and can leave two
clips overlapping.

An overwrite changes no length, so which tracks it touches is not in question. An insert lengthens
the programme from the insertion point on, and the question is which tracks open the gap. The
existing ripple commands answer it narrowly: `RippleDelete` and `RippleDeleteRange` (ADR-0028) close
the gap only on the tracks of the clip they address and its group members.

## Decision Drivers

* A shot inserted on the picture track must not leave the dialogue and music under the rest of the
  programme late by the shot's length.
* A group (ADR-0019) must stay aligned through the edit.
* A locked track refuses any edit that would change it (ADR-0021).

## Considered Options

* Open the gap on every video and audio track.
* Open it on the target track only, like `RippleDelete`.
* Open it on the target track and on the tracks linked to the clips it moves or cuts through groups.

## Decision Outcome

Chosen option: every track, because it is the only one that keeps the whole programme in sync
whatever the grouping, and it is what an editor expects an insert to do.

Everything at or after `at` moves later by the inserted clip's length, on every track, and so do
markers at or after `at`. A clip straddling `at` on any track is cut there. The right pieces get
fresh ids and move, and the right pieces of one group are linked in a new group, by the rule
`SplitClip` follows. Every clip is classified from its own position before anything moves
(RK-039). An insert is refused if it would move or cut a clip on a locked track.

An overwrite replaces `[at, at + length)` on its target track and nothing else. The pieces it leaves
keep their group, and a linked partner on another track is not cut.

### Confirmation

* `insert_should_open_the_gap_on_every_track_and_place_the_clip` (`crates/avio/src/edit.rs`): the
  audio track's clip under the insertion point is cut and moved, and a later marker moves.
  Rippling only the target track fails it.
* `overwrite_should_leave_a_linked_partner_uncut` (`crates/avio/src/edit.rs`): the audio partner of
  an overwritten video clip keeps its full span.
* `an_inserted_clip_should_render_between_the_clips_it_pushed_apart`
  (`crates/avio/tests/insert_overwrite.rs`): the render plays the inserted clip at its position,
  read off the decoded frames.

### Consequences

* Good, because an insert never desynchronises picture from sound, whether or not the clips are
  grouped.
* Good, because a linked video and audio pair can be placed as an insert on the video track and an
  overwrite of the audio into the gap that insert opened, inside one `Editor` group.
* Bad, because an insert changes tracks the caller did not name, and a lock on any of them refuses
  the edit even when the caller cares only about the target track.
* Bad, and a deliberate exception to ADR-0019: an overwrite cuts a grouped clip without its partner.
  That is the operation's point, since overwriting the picture over someone talking keeps their
  voice, and the group still links material from the same take.
* What would reverse this: per-track sync controls in the model (a track that opts out of ripples),
  which would make the set of tracks an insert moves a property of the timeline, not of this command.

## Pros and Cons of the Options

### Every track

* Good, because sync holds for unlinked material too, such as music.
* Bad, because the insert touches tracks it was not given, and any locked track behind `at` blocks it.

### The target track only

* Good, because it matches `RippleDelete` and touches nothing the caller did not name.
* Bad, because the dialogue under an inserted shot is late by the shot's length, and a group is torn
  apart by exactly that amount.

### The target track and its linked tracks

* Good, because groups stay aligned.
* Bad, because which tracks move depends on how the clips happen to be grouped, and unlinked music
  still drifts.

## More Information

* Issue #1825 and its design comment.
* `crates/avio/src/edit.rs` (`Command::InsertClip`, `Command::OverwriteClip`, `insert_clip`,
  `overwrite_clip`).
* ADR-0019 (group propagation), ADR-0021 (locks), ADR-0028 (`RippleDeleteRange`).
