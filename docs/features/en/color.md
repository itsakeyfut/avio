# Colour

This page sets out how avio reads a source's colour, how it handles colour between compositing and
export, and what colour information it writes to the output. The CPU export, the GPU export and the
preview all follow these rules.

## Working colour space

**Compositing happens in BT.709.** Before a source reaches the compositor, it is brought to the BT.709
matrix, BT.709 primaries and transfer, and limited range.

- Reason: if each route worked in its own colour space, the same timeline would come out in different
  colours depending on the route. Most HD and larger sources are BT.709 already, so it needs the fewest
  conversions.

## Choosing a source's YCbCr matrix

A source's matrix is chosen in this order:

1. the value set on the clip with `Interpretation::color_space`;
2. the file's tag;
3. with no tag, BT.601 for a picture under 720 lines and BT.709 for anything taller.

- Reason: untagged SD material is usually made in BT.601 and HD material in BT.709. FFmpeg and common
  players read untagged files by the same rule.
- Test: `ycbcr_matrix.rs`

Conversions from YCbCr to RGB use swscale's `ACCURATE_RND` and `FULL_CHR_H_INT`. The conversions a
filter graph inserts by itself get the same flags and the BT.709 coefficients through the graph's
`scale_sws_opts`.

- Reason: with the default rounding and chroma interpolation, grey came out one to four levels off.

Conversions from YCbCr to YCbCr are given no matrix.

- Reason: setting one squeezed the range and shifted the colour.

## Primaries and transfer

**A source with primaries or a transfer other than BT.709 is converted to BT.709 by the `colorspace`
filter at the start of its picture.** The values come from the clip's
`Interpretation::color_primaries` and `Interpretation::color_transfer`, or else from the file's tags.
An sRGB transfer counts as BT.709.

These sources are refused before the export starts:

- PQ or HLG sources (HDR): tone mapping needs zscale (zimg), which this build does not have, and the
  error says so;
- a source that needs converting and has alpha: `colorspace` cannot carry alpha;
- an RGB source with overridden primaries or transfer, and a source with an odd width or height:
  limits of `colorspace`.

Only clips used for their picture are checked; a clip used only for its sound is not.

- Reason: exporting a source that cannot be converted would return a result in the wrong colours as a
  success.
- Test: `gamut_conversion.rs`

The GPU export has no such conversion, so a timeline that needs one is exported on the CPU. The
preview converts with the same `colorspace` filter as the CPU route.

## Range

A source's range comes from the clip's `Interpretation::color_range`, or else from the file's tag.

## Output tags

**An exported file is tagged with BT.709 primaries, transfer and matrix by default, and with limited
range when the output is YUV.** This is also what happens when the `EncoderConfig` sets no colour tags.

- Reason: the pixels are BT.709. Without tags a player guesses from the height and shows an SD-sized
  output as BT.601.
- Test: `export_settings::a_default_export_should_be_tagged_bt709_limited`

An `EncoderConfig` that asks for colour tags other than BT.709 is refused.

- Reason: the pixels are BT.709, so any other tag would be wrong.

When the encoder is given an untagged stream, it reads the matrix by the same rule as a reader does
(from the height).
