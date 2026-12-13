//! Mapping the picture to input: a point in the video to a pointer on the
//! host's display, and text to input chunks the host accepts.
use crate::{DesktopView, Input};

impl DesktopView {
    /// The pointer move to the display pixel under `(nx, ny)`, a point in
    /// the video normalised to 0.0..=1.0 from its top left. The video keeps
    /// the display's aspect ratio, so the same fractions address the
    /// display, whose physical pixels are what input is in; a point outside
    /// the picture is held to its edge. `None` until the host has described
    /// its display, or for a coordinate that is not a number.
    pub fn display_point(&self, nx: f32, ny: f32) -> Option<Input> {
        self.display_pixel(f64::from(nx), f64::from(ny), 1, 1)
    }

    /// Map a pixel in a full picture of the given width and height to
    /// the host display. Use the decoded picture size, even for a scaled
    /// still. As with [`Self::display_point`], points beyond the picture
    /// clamp to its edge. Missing dimensions or non-finite points return
    /// `None`.
    pub fn display_pixel(&self, x: f64, y: f64, width: u32, height: u32) -> Option<Input> {
        // Multiply before dividing. Even a small rounding error in a
        // normalised fraction can floor an exact pixel to its neighbour.
        let axis = |at: f64, image: u32, display: u32| {
            (at.is_finite() && image > 0 && display > 0).then(|| {
                let pixel = at * f64::from(display) / f64::from(image);
                pixel.floor().clamp(0.0, f64::from(display - 1)) as u32
            })
        };
        Some(Input::Move {
            x: axis(x, width, self.display_width)?,
            y: axis(y, height, self.display_height)?,
        })
    }
}
