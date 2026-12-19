---
status: "accepted"
date: 2026-12-20
decision-makers: itsakeyfut
---

# Removing a time range is a command, because a batch cannot name the pieces it creates

## Context and Problem Statement

Cutting detected silence (#1880) removes a range of time from a clip: split at the start, split at
the end, ripple-delete the piece between. The model had each step as a command, and `Command::Batch`
makes a list of commands one atomic edit and one undo step. But a `Batch` is a list of values built
before it runs, and the middle piece's id is minted by the second split inside the batch. The batch
has no way to name the clip it has to delete.

## Decision Drivers

* The cut has to be one undo step and atomic, so it has to go through `apply`.
* A command must stay correct when another command changes how ids are minted.
* Trimming dead heads and tails (#1884) and a three-point extract (#1825) remove a range too.

## Considered Options

* `Command::RippleDeleteRange { clip, start, end }`: one command removes the range from the clip and
  its group and closes the gap.
* Build the `Batch` from `SplitClip` and `RippleDelete`, predicting the middle piece's id from
  `next_clip_id`.
* A function that edits a `Timeline` directly, outside `apply`.

## Decision Outcome

Chosen option: `Command::RippleDeleteRange`, because it is the only option that fits in a `Batch`
without relying on how a previous command mints ids.

It acts on the addressed clip and on every member of its group that the range crosses. On each
affected track, what starts at or after `end` moves left by `end - start`. The pieces are cut by the
same `split_clip` a razor uses, so source mapping, fades and transitions follow the razor's rules.
The left piece keeps the clip's id. A right piece beside it gets a fresh id and fresh effect ids,
and the right pieces of a group form a new group, as `SplitClip` does (ADR-0019). A right piece with
no left piece is the clip itself and keeps its id and group. A range that is empty or outside the
addressed clip's span is `EditError::RangeOutOfClip`, and nothing changes.

### Confirmation

These tests fail if the command stops doing one of the things above:

* `ripple_delete_range_should_cut_the_middle_and_close_the_gap` (`crates/avio/src/edit.rs`): the
  pieces' source points, the fresh id and the neighbour's shift.
* `ripple_delete_range_should_cut_every_group_member_and_regroup_the_right_pieces`
  (`crates/avio/src/edit.rs`): the group is cut together and the right pieces are relinked.
* `linked_picture_should_stay_in_sync_with_the_cut_sound` (`crates/avio/tests/silence_cut.rs`): a
  render of a silence cut keeps the linked picture on its sound, measured off the decoded streams.

Cutting only the addressed clip instead of its group fails the last two.

### Consequences

* Good, because a cut built before it runs is correct however the commands before it mint ids, and
  `silence_cut_command` can be a plain list of ranges, latest first.
* Good, because #1884 and #1825 have the operation they need.
* Bad, because `Command` and `EditError` each gain a variant, which breaks an exhaustive `match`
  before 1.0 (#1887 settles the attribute policy).
* Bad, because clips on an affected track that are not group members and overlap the range are left
  where they are, as `RippleDelete` leaves them, and can end up overlapping.
* What would reverse this: commands referring to the clips earlier commands created (a symbolic id,
  or a command that returns ids to the next), which would make the split-and-delete batch expressible.

## Pros and Cons of the Options

### `Command::RippleDeleteRange`

* Good, because it is one value, so it fits in a `Batch` and goes through the lock and group rules
  of `apply`.
* Bad, because it is a second way to split, beside `SplitClip`, which it shares `split_clip` with to
  keep the two from drifting.

### Predicted ids in a `Batch`

* Good, because it needs no new command.
* Bad, because the prediction depends on how many ids each earlier command mints, so a change to
  `SplitClip` or to group splitting would make the batch delete the wrong clip, with no error.

### A function outside `apply`

* Good, because it can read the ids it creates as it goes.
* Bad, because it cannot sit in a `Batch` beside other commands, and it is a second way to change the
  document that skips the lock and serve checks `apply` makes.

## More Information

* Issue #1880 and its design comment.
* `crates/avio/src/edit.rs` (`Command::RippleDeleteRange`, `ripple_delete_range_one`),
  `crates/avio/src/silence_cut.rs`.
* ADR-0019 for how a group's right-hand pieces are relinked; ADR-0027 for the label the host gives the
  cut's undo step.
