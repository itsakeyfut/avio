//! The YCbCr matrices libswscale converts with.

use std::os::raw::c_int;

/// A YCbCr matrix as libswscale names it (`SWS_CS_*`, `libswscale/swscale.h`).
///
/// BT.470BG and SMPTE 170M share BT.601's coefficients, so they are one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwsMatrix {
    /// BT.709 (`SWS_CS_ITU709`), the HD matrix.
    Bt709,
    /// BT.601 (`SWS_CS_ITU601`), the SD matrix; also BT.470BG and SMPTE 170M.
    Bt601,
}

impl SwsMatrix {
    /// The `SWS_CS_*` code `sws_getCoefficients` takes.
    #[must_use]
    pub const fn code(self) -> c_int {
        match self {
            Self::Bt709 => 1,
            Self::Bt601 => 5,
        }
    }
}
