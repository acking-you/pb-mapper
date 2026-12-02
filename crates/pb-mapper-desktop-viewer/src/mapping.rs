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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_point_lands_on_the_display_pixel_under_it() {
        let view = DesktopView {
            display_width: 2560,
            display_height: 1440,
            video_width: 1920,
            video_height: 1080,
            ..Default::default()
        };
        let mv = |nx, ny| match view.display_point(nx, ny) {
            Some(Input::Move { x, y }) => Some((x, y)),
            _ => None,
        };
        assert_eq!(mv(0.5, 0.25), Some((1280, 360)));
        // The far edge and beyond stay on the display, where the host
        // accepts them.
        assert_eq!(mv(1.0, 2.0), Some((2559, 1439)));
        assert_eq!(mv(-0.1, 0.0), Some((0, 0)));
        assert_eq!(mv(f32::NAN, 0.5), None);
        assert!(DesktopView::default().display_point(0.5, 0.5).is_none());
    }
}
