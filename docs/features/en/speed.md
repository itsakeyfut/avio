# Speed and speed ramps

This page sets out how a clip plays when its speed is a constant, and when its speed changes over
keyframes (a speed ramp).

## A constant speed

A clip's `speed` is a multiplier on its playback speed. The rate at which the source is actually read
(`Clip::playback_rate`) is `speed` times the factor of its frame-rate reinterpretation
(`Interpretation::frame_rate`). The lowest value is `MIN_SPEED`; anything below it, and NaN, count as
that.

- Reason: counting a clip's length and rendering it must use the same rate, or the length counted and
  the length rendered disagree.

A clip's length on the timeline is its source range (from in-point to out-point) divided by the
playback rate.

At a constant speed, the sound changes speed through `asetrate` and `aresample`, so its pitch moves with
the speed.

The GPU export has no speed change, so a timeline holding a clip whose speed is not 1 is exported on the
CPU.

## Speed ramps

**`Clip::speed_track` lets the speed change over keyframes.** Its values are speed multipliers.

**The curve runs on the clip's own time,** zero at the clip's start, not on the timeline's time as the
other animation tracks do.

- Reason: the clip's length comes from the curve, so a curve read at timeline time would change the
  clip's length whenever the clip moved.

**The in-point and out-point stay fixed, and the length follows the curve.** The clip lasts as long as
the curve takes to consume its source range.

- Reason: it is the rule a constant speed already follows. Fixing the length and stretching the curve
  instead would change how much source the clip uses behind the user's back.
- Test: `speed_ramp::every_output_frame_should_show_the_source_frame_the_curve_has_reached`

For a clip with a curve, `playback_rate` returns the mean rate (its source range over its length).
Everything that counts length uses that value, so it counts the curve's length.

### Edits

**Splits and trims are converted to source positions through the integral of the curve.** The right
half of a split takes the curve from the point of the cut. A head trim cuts the curve by the source it
removes. When the cut falls inside an eased segment, the rest of that segment is split into short
straight pieces that keep the original speeds. Silence cutting places its cuts the same way.

- Reason: converting at the mean rate puts a split in the wrong place and changes the speed of what is
  kept.
- Tests: `edit::tests::split_clip_should_cut_a_ramp_through_its_curve`,
  `edit::tests::a_head_trim_should_keep_the_speeds_of_the_material_a_ramp_keeps`,
  `edit::tests::split_clip_should_keep_the_length_of_an_eased_ramp`

### Picture

The picture is retimed by a `setpts` expression: the integral of the curve as a broken line of up to 256
pieces.

### Sound

**The sound's speed is changed by `atempo`, its `tempo` set as the clip plays,** so the pitch is kept. A
constant speed moves the pitch, so the two sound different.

**On a clip with sound, the curve has to stay within 0.5 to 2.0.** A curve that leaves the range is
refused with `TimelineError::SpeedRampOutOfRange`. The range is checked at every keyframe and through
each segment between keyframes. The values given to `atempo` are also turned into straight pieces
clamped to that range.

- Reason: above 2.0 `atempo` stops checking its buffer and corrupts the sound without an error, and it
  takes nothing below 0.5.
- Tests: `speed_ramp::a_ramp_with_sound_should_be_refused_outside_the_range_atempo_follows`,
  `speed_ramp::a_short_spike_between_samples_should_still_be_refused`

### On each route

- The GPU export has no speed ramp, so a timeline with one is exported on the CPU, even when its mean
  rate is 1.
- The preview plays a ramp at its mean rate. Its length and cut points match the export, but the frames
  shown inside the ramp do not (#2055).
- A transition beside a ramped clip sizes its handle at the mean rate (#2057).
