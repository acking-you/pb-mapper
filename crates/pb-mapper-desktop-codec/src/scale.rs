//! How a captured picture becomes the encoded one, independent of the
//! platform that captures it: the quarter turn that stands it upright, and
//! whether its encoded size is a crop of it or a scaling. The Windows host
//! sets its video processor up from these; they are pure, and tested on
//! every platform.

/// The quarter turn, clockwise, that stands a captured picture upright: a
/// rotated display scans out its desktop turned, and its capture delivers
/// the picture as scanned out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    /// Captured upright.
    Identity,
    /// Turned 90° clockwise: the captured top row becomes the right column.
    Cw90,
    Cw180,
    /// Turned 270° clockwise: the captured top row becomes the left column.
    Cw270,
}

impl Rotation {
    /// The upright size of a captured `(width, height)` picture.
    pub fn upright(self, (width, height): (u32, u32)) -> (u32, u32) {
        match self {
            Self::Identity | Self::Cw180 => (width, height),
            Self::Cw90 | Self::Cw270 => (height, width),
        }
    }

    /// The size a display's pictures are captured at, as scanned out, from
    /// the size its display `mode` is given at and its upright `desktop`'s.
    /// A quarter-turned display's mode may be given either way round: it is
    /// taken as scanned out only where that reading alone matches the
    /// desktop, and as upright otherwise, as Windows' Desktop Duplication is
    /// read elsewhere (WebRTC's capturer requires the mode to equal the
    /// output's desktop rectangle, and its pictures to be that size turned
    /// back). A desktop that matches neither reading, or none read, leaves
    /// the mode upright.
    pub fn scanned_out(self, mode: (u32, u32), desktop: (u32, u32)) -> (u32, u32) {
        // A quarter turn's swap is its own inverse: the upright size of an
        // upright mode is the size it is scanned out at.
        let turned = self.upright(mode);
        if mode != desktop && turned == desktop {
            mode
        } else {
            turned
        }
    }

    /// Where captured pixel `(x, y)` of a `size` picture lands upright: the
    /// turn itself, written out apart from `source_rect`, which the tests
    /// check against it, and the Windows video processor too.
    #[doc(hidden)]
    pub fn upright_point(self, (x, y): (u32, u32), (width, height): (u32, u32)) -> (u32, u32) {
        match self {
            Self::Identity => (x, y),
            Self::Cw90 => (height - 1 - y, x),
            Self::Cw180 => (width - 1 - x, height - 1 - y),
            Self::Cw270 => (y, width - 1 - x),
        }
    }

    /// The region of a captured `input` picture that becomes the top-left
    /// `kept` (width, height) of the upright picture, as `[left, top, right,
    /// bottom]` in the captured picture: what is left out is the upright
    /// picture's right columns and bottom rows, whichever edges of the
    /// captured picture they come from. `kept` is at most the upright size;
    /// the whole upright size keeps the whole picture.
    pub fn source_rect(self, input: (u32, u32), kept: (u32, u32)) -> [u32; 4] {
        let (width, height) = input;
        let (upright_width, upright_height) = self.upright(input);
        let (kept_width, kept_height) = (kept.0.min(upright_width), kept.1.min(upright_height));
        match self {
            Self::Identity => [0, 0, kept_width, kept_height],
            // Upright (x, y) is captured (y, height - 1 - x).
            Self::Cw90 => [0, height - kept_width, kept_height, height],
            // Upright (x, y) is captured (width - 1 - x, height - 1 - y).
            Self::Cw180 => [width - kept_width, height - kept_height, width, height],
            // Upright (x, y) is captured (width - 1 - y, x).
            Self::Cw270 => [width - kept_height, 0, width, kept_width],
        }
    }
}

/// Whether an `input` picture becomes `output` by cropping alone: each of
/// its dimensions equal to the output's or one pixel larger, as rounding an
/// odd size down to the even one NV12 needs leaves it. Scaling it instead,
/// by a factor a hair under 1, would resample every pixel at a drifting
/// phase and blur text across the whole picture. Both sizes are upright.
pub fn crop_only(input: (u32, u32), output: (u32, u32)) -> bool {
    (output.0..=output.0.saturating_add(1)).contains(&input.0)
        && (output.1..=output.1.saturating_add(1)).contains(&input.1)
}

/// Whether making `output` of `input` shrinks the picture: either dimension
/// smaller, beyond the edge pixel a crop drops (`crop_only`). Both sizes are
/// upright.
pub fn downscales(input: (u32, u32), output: (u32, u32)) -> bool {
    !crop_only(input, output) && (output.0 < input.0 || output.1 < input.1)
}
