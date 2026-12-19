---
status: "accepted"
date: 2026-12-19
decision-makers: itsakeyfut
---

# A history label belongs to the `Editor` step, not to the `Command`

## Context and Problem Statement

One user action is often many commands: cutting every detected silence, a roll that moves two clips,
duplicating a selection. `Command::Batch` and `Editor::begin_group` … `commit_group` already make
such an action one atomic edit and one undo step. But a host could not name that step in its undo
menu: `Editor` kept `Vec<Timeline>`, and nothing recorded what an edit was called (#1885). The label
had to live somewhere, and two places could hold it.

## Decision Drivers

* A label is read by the undo menu, which asks about the step `undo` or `redo` would cross. Only
  `Editor` knows steps.
* `apply(&Timeline, &Command)` is pure and has no use for a label.
* An undo step is made in three ways: `Editor::apply` of a single command, `Editor::apply` of a
  `Batch`, and a `begin_group` … `commit_group` gesture. All three need to be nameable.

## Considered Options

* A label on each history step, set where the step is created (`Editor::apply_labeled`,
  `Editor::commit_group_labeled`) and read with `Editor::undo_label` / `Editor::redo_label`.
* A label inside the command: `Command::Batch { label, commands }`.

## Decision Outcome

Chosen option: a label on each history step, because it is the only option that names all three
kinds of step, and it keeps the pure edit free of a field only the history reads.

History is `Vec<Step { timeline, label: Option<String> }>`, private to `Editor`. A step created by
`apply` or `commit_group` has no label. `amend` and `replace_current` change the current step's
version in place, so it keeps its label. Labels go with the redo tail when a new edit discards it.
An `apply_labeled` inside a group keeps no label, because the group is the step and is named at
commit.

### Confirmation

These tests in `crates/avio/src/editor.rs` fail if the label stops following its step:

* `editor_labeled_step_should_move_from_undo_to_redo_label`: the label moves from `undo_label` to
  `redo_label` and back as the cursor moves.
* `editor_discarded_redo_tail_should_take_its_labels`: a discarded redo tail does not leave its
  label behind.
* `editor_commit_group_labeled_should_label_the_one_step`: a group's label is the commit's, not that
  of an edit inside it.

Moving the label into `Command` would leave a single command and a group with no way to carry one,
and `editor_commit_group_labeled_should_label_the_one_step` would have nothing to call.

### Consequences

* Good, because any undo step can be named, however it was made, and an unnamed step reads `None`
  so the host can fall back to its own text.
* Good, because `Command` and the pure `apply` are unchanged, and one `Batch` value can be reused
  under different labels.
* Bad, because the label is not part of the command, so a host that logs or replays commands has
  to keep the label beside them itself.
* What would reverse this: commands becoming the persisted or transmitted record of an edit (a
  collaborative or replayable history), where the label would have to travel with the command.

The same change makes a failing batch say which command failed: `EditError::InBatch { index, error }`
wraps the sub-command's error, nesting for a nested batch, and `EditError::root` returns the
innermost one. It is tested by `apply_batch_failure_should_name_the_failing_command_and_its_root` and
`apply_nested_batch_failure_should_report_the_path` (`crates/avio/src/edit.rs`). It is recorded here
rather than in a record of its own because there was no competing placement: `EditError` is already
the error of `apply`.

## Pros and Cons of the Options

### A label on each history step

* Good, because the three kinds of step are all labelled the same way.
* Good, because labels are dropped and kept exactly as steps are, with no second structure to keep
  in step.
* Bad, because it adds four methods to `Editor` (`apply_labeled`, `commit_group_labeled`,
  `undo_label`, `redo_label`).

### A label inside `Command::Batch`

* Good, because the label travels with the batch value.
* Bad, because a single command and a `begin_group` gesture still could not be labelled.
* Bad, because the pure `apply` would carry a field it never reads, and every match on `Batch`
  would change shape.

## More Information

* Issue #1885 and its design comment.
* `crates/avio/src/editor.rs` (`Step`, `Editor::undo_label`), `crates/avio/src/edit.rs`
  (`EditError::InBatch`).
* ADR-0001 (`0001-clip-and-track-identity.md`) for the id high-water that `Editor` keeps beside
  its history.
