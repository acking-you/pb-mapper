//! What part of which display a screenshot takes and at what size, the
//! same on every OS, and encoding pixels where the OS does not.

use pb_mapper_computer_proto::{
    CaptureMeta, DEFAULT_MAX_SIZE, DisplayInfo, Failure, FailureKind, Point, Rect,
    ScreenshotRequest, fit_within,
};

/// The largest encoded image a reply carries: one payload record, less room
/// for its JSON.
pub const MAX_IMAGE: usize = pb_mapper_desktop_transport::wire::MAX_PAYLOAD - 64 * 1024;

/// A screenshot to take: `source` of `display`, in screen space, scaled to
/// `width` x `height` pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturePlan {
    pub display: DisplayInfo,
    pub source: Rect,
    pub width: u32,
    pub height: u32,
    pub meta: CaptureMeta,
}

/// Plan `request` over `displays`; `window` is the bounds of the window it
/// names, which the caller looked up.
pub fn plan_capture(
    displays: &[DisplayInfo],
    request: &ScreenshotRequest,
    window: Option<Rect>,
) -> Result<CapturePlan, Failure> {
    let area = window.or(request.region);
    let display = match (request.display, area) {
        (Some(id), _) => displays
            .iter()
            .find(|display| display.id == id)
            .ok_or_else(|| Failure::not_found(format!("no display {id}")))?,
        // The display holding most of the area.
        (None, Some(area)) => displays
            .iter()
            .filter_map(|display| {
                let overlap = display.bounds.intersect(&area)?;
                Some((overlap.width * overlap.height, display))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, display)| display)
            .ok_or_else(|| Failure::invalid("the area is on no display"))?,
        (None, None) => displays
            .iter()
            .find(|display| display.primary)
            .or_else(|| displays.first())
            .ok_or_else(|| Failure::new(FailureKind::Failed, "no display is attached"))?,
    };
    let source = match area {
        Some(area) => display
            .bounds
            .intersect(&area)
            .ok_or_else(|| Failure::invalid("the area is outside the display"))?,
        None => display.bounds,
    };
    let scale = if display.scale > 0.0 {
        display.scale
    } else {
        1.0
    };
    let native = (
        (source.width * scale).round().max(1.0) as u32,
        (source.height * scale).round().max(1.0) as u32,
    );
    let (width, height) = fit_within(
        native.0,
        native.1,
        request.max_size.unwrap_or(DEFAULT_MAX_SIZE),
    );
    Ok(CapturePlan {
        display: display.clone(),
        source,
        width,
        height,
        meta: CaptureMeta {
            width,
            height,
            origin: Point::new(source.x, source.y),
            scale: f64::from(width) / source.width.max(f64::MIN_POSITIVE),
            display: Some(display.id),
        },
    })
}
