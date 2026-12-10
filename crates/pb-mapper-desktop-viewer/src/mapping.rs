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
        let axis = |n: f32, size: u32| {
            (n.is_finite() && size > 0)
                .then(|| (f64::from(n) * f64::from(size)).floor() as i64)
                .map(|pixel| pixel.clamp(0, i64::from(size) - 1) as u32)
        };
        Some(Input::Move {
            x: axis(nx, self.display_width)?,
            y: axis(ny, self.display_height)?,
        })
    }
}
