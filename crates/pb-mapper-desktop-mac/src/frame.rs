//! What a Mac host's session codes, and what its viewers see of it.
//! VideoToolbox encodes a picture inside its encode call where the
//! picture's buffer covers a multiple of 16 both ways, by its own size or
//! with the pixels it says it extends by; any other it encodes in the
//! background, at a longer dwell. A padded frame is coded at the content's size rounded up to 16,
//! the content in its top left and the rest black, so that its pictures
//! cover a multiple of 16 whatever ScreenCaptureKit allocates at the
//! content's own size, and its sequence parameter set crops the rest away,
//! byte for byte as VideoToolbox's own SPS at the content's size does:
//! every decoder shows the content alone. Where ScreenCaptureKit's own
//! pictures of that size already extend to a multiple of 16
//! (`macos_capture_layout`), padding gains nothing.

/// The multiple VideoToolbox's fast path wants of both dimensions: H.264's
/// macroblock.
pub(crate) const ALIGN: u32 = 16;

/// A session's coded size and the content in its top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    /// What the capture fills and the encoder codes.
    pub coded: (u32, u32),
    /// What the viewers see: `VideoFormat`'s size, and the SPS's after its
    /// cropping. Never larger than `coded`.
    pub content: (u32, u32),
}

impl Frame {
    /// Coded at `width` x `height` itself.
    pub(crate) fn exact(width: u32, height: u32) -> Self {
        Self {
            coded: (width, height),
            content: (width, height),
        }
    }

    /// `width` x `height` coded at each rounded up to `ALIGN`.
    pub(crate) fn padded(width: u32, height: u32) -> Self {
        let up = |side: u32| side.div_ceil(ALIGN).saturating_mul(ALIGN);
        Self {
            coded: (up(width), up(height)),
            content: (width, height),
        }
    }

    /// Whether the SPS must crop the coded picture to the content.
    pub(crate) fn cropped(self) -> bool {
        self.coded != self.content
    }
}
