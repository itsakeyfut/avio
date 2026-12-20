---
status: "accepted"
date: 2026-12-20
decision-makers: itsakeyfut
---

# A clip occupies a fixed number of frame slots, and both export routes make it fill them

## Context and Problem Statement

The export's length and each clip's frames were computed in different places. `composition_end`
ended the canvas on a per-clip formula, `offset_frames(offset) + ceil(span * fps)`, while each
layer delivered whatever its filter chain emitted. When the two disagreed, an extra slot rendered as
background, or the canvas cut the clip's last picture frame off the export (#1972).

#1974 measured 54 combinations of speed, in/out-point phase and source rate. The formula disagreed
with the delivered count in 36 of them, and no closed-form rule tried predicted the delivered count
in every cell: with `setpts` and `fps` in the chain, it depends on rounding inside the filters. So the
length cannot be made to match the layers by predicting them.

## Decision Drivers

* The CPU canvas, the GPU drain and the audio all need the programme's length before the video ends.
* The two export routes have to agree frame for frame (ADR-0007).
* Adjacent clips that meet between two frames must not leave a slot over or count one twice.

## Considered Options

* Define each clip's slots, and make both routes fill exactly that many.
* Keep predicting what each layer delivers with a better formula.
* End the programme on the last frame the layers actually deliver.

## Decision Outcome

Chosen option: define the slots and make both routes fill them, because it is the only option that
gives every consumer the same length up front and does not depend on what the filters happen to
emit.

**The definition.** `derive::clip_slots` is the frame the clip's end rounds to minus the frame its
start rounds to, both by `offset_frames`, the same rule the placement uses. It is at least one.
One clip's end is the next one's start, so adjacent clips tile exactly. The per-clip `ceil` this
replaces counted the shared frame of two clips meeting between frames twice.

**The CPU route.** After the retime, a file clip of known length is conformed to the output rate at
unity speed (`fps=<rate>:round=down`; a retimed clip is conformed by `Speed` already). Its last frame
is then held (`tpad=stop=-1:stop_mode=clone`) and the result is cut on time at `slots / fps` plus the
transition handle. The conform is what makes a time cut keep exactly `slots` frames: a 25 fps frame
left unconformed runs past the cut into the next slot. `OffsetPts` rounds its shift to whole
time-base units, because after the conform the time base is one frame and a truncated float landed
the layer a frame early.

**The GPU route.** The clip reader's budget is `clip_slots`, and a source that runs out first holds
its last frame until the budget is spent.

### Confirmation

* `every_measured_cell_should_render_exactly_its_slots_on_the_cpu_route`
  (`crates/avio/tests/clip_slots_render.rs`): #1974's 54 cells each render exactly their slots,
  contiguous from the clip's first frame. Removing the CPU cap fails 18 of them.
* `the_gpu_route_should_render_the_same_frames_for_the_unity_speed_cells` and
  `a_source_ending_before_the_last_slot_should_be_held_on_the_gpu_route_too` (same file): the GPU
  route matches the CPU route frame for frame, including a source that runs out before its last
  slot through both of the reader's branches (one-to-one at 30 fps, conforming at 25 fps). Both
  place the clip at offset 0, because the GPU route declines a track that does not tile from zero,
  and a later clip would compare the CPU route with itself.
* `a_source_ending_before_the_last_slot_should_be_held_on_the_cpu_route` (same file): the held
  slot on the route every build has.
* `a_razor_at_a_half_frame_should_leave_pieces_that_tile` (`crates/avio/src/derive.rs`): 1904
  razor cuts at half frames leave pieces that meet on one frame. Without the tie snap in
  `frame_at_seconds`, 70 of them came apart.
* `slots_should_tile_two_clips_meeting_mid_frame_without_counting_it_twice`
  (`crates/avio/src/derive.rs`): two 34.5-frame pieces occupy 69 slots, not 70.

### Consequences

* Good, because the canvas, the CPU layer and the GPU reader cannot disagree about a clip's length:
  all three read one function.
* Good, because a clip whose source runs one frame short shows its last frame in that slot instead of
  background, and one whose filters emit a frame too many no longer pushes it past the programme.
* Bad, because every file clip of known length at unity speed now passes through an `fps` filter on
  the CPU route, one more filter per layer.
* Bad, and a reversal of #1862's per-clip `ceil`: two adjacent 13.5-frame clips now occupy 14 + 13 =
  27 frames, the timeline's own length, where they used to occupy 28. The test that pinned 28 was
  rewritten to assert 27 with every slot filled.
* An end that falls exactly half way between two frames used to be decided by nanosecond noise,
  and the two sides of a razor could round apart. `ff_format::time::frame_at_seconds` now snaps
  the frame count to a millionth of a frame before rounding, so both sides of a tie land on the
  half and round the same way (away from zero). That also changes `Timeline::frame_at`, which
  reads the same function, within a millionth of a frame of a tie.
* What would reverse this: compositing that schedules every layer frame by frame itself (as the GPU
  drain does) on both routes, where the length could be read off the schedule instead of defined.

## Pros and Cons of the Options

### Define the slots and make both routes fill them

* Good, because the length is known before rendering and identical on both routes.
* Bad, because the CPU chain gains `fps`, `tpad` and `trim` per capped layer.

### A better prediction formula

* Good, because nothing in the filter chain changes.
* Bad, because #1974 refuted the candidates: the delivered count depends on filter-internal rounding
  that no formula tried reproduced in every cell.

### End on the last delivered frame

* Good, because no length has to be computed.
* Bad, because the GPU drain and the audio need the length up front, and ending on a layer is what
  #1862 removed for making the result depend on which layer finished last.

## More Information

* Issue #1972 (root cause and design comments) and experiment #1974 (the 54-cell table).
* `crates/avio/src/derive.rs` (`clip_slots`, `slots_for_span`, the cap in `video_layer`),
  `crates/avio/src/timeline.rs` (`composition_end`), `crates/avio/src/gpu_export.rs`
  (`budget_frames`, the hold in `ClipSource::next`), `crates/ff-filter/src/graph/filter_step.rs`
  (`HoldLastFrame`, `Fps`, `OffsetPts`).
* ADR-0007 (GPU parity), ADR-0009 (transition handles).
