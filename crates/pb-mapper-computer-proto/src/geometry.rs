//! Screen space and picture space. Every coordinate the host takes or gives
//! is in its screen space: global points on macOS (top left of the main
//! display, y down), virtual-desktop physical pixels on Windows. A
//! screenshot says where its picture sits in that space (`origin`) and how
//! many picture pixels one screen unit spans (`scale`), so a pixel the agent
//! picked in a picture maps back with one formula, on any OS.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn center(&self) -> Point {
        Point::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.x
            && point.y >= self.y
            && point.x < self.x + self.width
            && point.y < self.y + self.height
    }
    pub fn is_empty(&self) -> bool {
        !(self.width > 0.0 && self.height > 0.0)
    }
    /// The overlap of two rectangles, if they overlap.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        let overlap = Rect::new(x, y, right - x, bottom - y);
        (!overlap.is_empty()).then_some(overlap)
    }
}

/// Where a screenshot's picture sits in screen space.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CaptureMeta {
    /// The picture's size in pixels.
    pub width: u32,
    pub height: u32,
    /// The screen-space point of the picture's top-left corner.
    pub origin: Point,
    /// Picture pixels per screen unit (a Retina display at full size is 2).
    pub scale: f64,
    /// The display the picture was taken of.
    #[serde(default)]
    pub display: Option<u32>,
}

impl CaptureMeta {
    /// The screen-space point under picture pixel `(x, y)`.
    pub fn to_screen(&self, x: f64, y: f64) -> Point {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        Point::new(self.origin.x + x / scale, self.origin.y + y / scale)
    }
    /// The picture pixel over screen-space `point`.
    pub fn to_picture(&self, point: Point) -> Point {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        Point::new(
            (point.x - self.origin.x) * scale,
            (point.y - self.origin.y) * scale,
        )
    }
    /// Whether picture pixel `(x, y)` lies inside the picture.
    pub fn holds(&self, x: f64, y: f64) -> bool {
        x >= 0.0 && y >= 0.0 && x < f64::from(self.width) && y < f64::from(self.height)
    }
}

/// `(width, height)` scaled down, keeping its shape, so that neither side
/// exceeds `max`; never scaled up, never below one pixel.
pub fn fit_within(width: u32, height: u32, max: u32) -> (u32, u32) {
    let longest = width.max(height);
    if max == 0 || longest <= max {
        return (width.max(1), height.max(1));
    }
    let ratio = f64::from(max) / f64::from(longest);
    let side = |value: u32| ((f64::from(value) * ratio).round() as u32).max(1);
    (side(width), side(height))
}
