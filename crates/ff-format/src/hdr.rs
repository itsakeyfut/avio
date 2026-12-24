//! HDR metadata types for high-dynamic-range video.
//!
//! This module provides [`Hdr10Metadata`] and [`MasteringDisplay`] for HDR10
//! static metadata embedding.

/// HDR10 static metadata (`MaxCLL` + `MaxFALL` + mastering display).
///
/// Pass to `VideoEncoderBuilder::hdr10_metadata` (in `ff-encode`) to embed
/// HDR10 static metadata in the encoded output using
/// `AV_PKT_DATA_CONTENT_LIGHT_LEVEL` and
/// `AV_PKT_DATA_MASTERING_DISPLAY_METADATA` packet side data.
///
/// Setting this automatically configures the codec context with:
/// - `color_primaries = BT.2020`
/// - `color_trc = SMPTE ST 2084 (PQ)`
/// - `colorspace = BT.2020 NCL`
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Hdr10Metadata {
    /// Maximum Content Light Level in nits (e.g. 1000).
    pub max_cll: u16,
    /// Maximum Frame-Average Light Level in nits (e.g. 400).
    pub max_fall: u16,
    /// Mastering display colour volume (SMPTE ST 2086).
    pub mastering_display: MasteringDisplay,
}

impl Hdr10Metadata {
    /// Creates HDR10 static metadata from its light levels (in nits) and mastering
    /// display. Every field is set from an argument.
    ///
    /// # Examples
    ///
    /// ```
    /// use ff_format::hdr::{Hdr10Metadata, MasteringDisplay};
    ///
    /// let display = MasteringDisplay::new(
    ///     (17000, 8500),
    ///     (13250, 34500),
    ///     (7500, 3000),
    ///     (15635, 16450),
    ///     50,
    ///     10_000_000,
    /// );
    /// let meta = Hdr10Metadata::new(1000, 400, display);
    /// assert_eq!(meta.max_cll, 1000);
    /// ```
    #[must_use]
    pub const fn new(max_cll: u16, max_fall: u16, mastering_display: MasteringDisplay) -> Self {
        Self {
            max_cll,
            max_fall,
            mastering_display,
        }
    }
}

/// Mastering display colour volume (SMPTE ST 2086).
///
/// Chromaticity coordinates use a denominator of 50000 (each value represents
/// `n / 50000` in CIE 1931 xy).  Luminance values use a denominator of 10000
/// (each value represents `n / 10000` nits).
///
/// # Examples
///
/// BT.2020 D65 primaries / 1000 nit peak / 0.005 nit black:
///
/// ```
/// use ff_format::hdr::MasteringDisplay;
///
/// let md = MasteringDisplay::new(
///     (17000, 8500),
///     (13250, 34500),
///     (7500, 3000),
///     (15635, 16450),
///     50,         // 0.005 nits
///     10_000_000, // 1000 nits
/// );
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MasteringDisplay {
    /// Red primary x coordinate (×50000).
    pub red_x: u16,
    /// Red primary y coordinate (×50000).
    pub red_y: u16,
    /// Green primary x coordinate (×50000).
    pub green_x: u16,
    /// Green primary y coordinate (×50000).
    pub green_y: u16,
    /// Blue primary x coordinate (×50000).
    pub blue_x: u16,
    /// Blue primary y coordinate (×50000).
    pub blue_y: u16,
    /// White point x coordinate (×50000).
    pub white_x: u16,
    /// White point y coordinate (×50000).
    pub white_y: u16,
    /// Minimum display luminance (×10000, in nits).
    pub min_luminance: u32,
    /// Maximum display luminance (×10000, in nits).
    pub max_luminance: u32,
}

impl MasteringDisplay {
    /// Creates a mastering display description from its primaries, white point and
    /// luminance range.
    ///
    /// Each of `red`, `green`, `blue` and `white` is an `(x, y)` chromaticity pair
    /// (×50000). `min_luminance` and `max_luminance` are ×10000, in nits. Every field
    /// is set from an argument.
    ///
    /// # Examples
    ///
    /// ```
    /// use ff_format::hdr::MasteringDisplay;
    ///
    /// let md = MasteringDisplay::new(
    ///     (17000, 8500),
    ///     (13250, 34500),
    ///     (7500, 3000),
    ///     (15635, 16450),
    ///     50,
    ///     10_000_000,
    /// );
    /// assert_eq!(md.green_y, 34500);
    /// ```
    #[must_use]
    pub const fn new(
        red: (u16, u16),
        green: (u16, u16),
        blue: (u16, u16),
        white: (u16, u16),
        min_luminance: u32,
        max_luminance: u32,
    ) -> Self {
        Self {
            red_x: red.0,
            red_y: red.1,
            green_x: green.0,
            green_y: green.1,
            blue_x: blue.0,
            blue_y: blue.1,
            white_x: white.0,
            white_y: white.1,
            min_luminance,
            max_luminance,
        }
    }
}
