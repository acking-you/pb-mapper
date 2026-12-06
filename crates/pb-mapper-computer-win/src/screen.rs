//! Stills through xcap (GDI), cropped and scaled as planned, encoded by the
//! image crate.

use crate::encode::encode_rgba;
use pb_mapper_computer_backend::Picture;
use pb_mapper_computer_backend::plan_capture;
use pb_mapper_computer_proto::{DisplayInfo, Failure, Rect, ScreenshotRequest};

pub(super) fn capture(
    displays: &[DisplayInfo],
    request: &ScreenshotRequest,
    window: Option<Rect>,
) -> Result<Picture, Failure> {
    let plan = plan_capture(displays, request, window)?;
    let monitor = xcap::Monitor::all()
        .map_err(|e| Failure::failed(format!("cannot list the monitors: {e}")))?
        .into_iter()
        .find(|monitor| monitor.id().ok() == Some(plan.display.id))
        .ok_or_else(|| Failure::not_found(format!("no monitor {}", plan.display.id)))?;
    let image = monitor
        .capture_image()
        .map_err(|e| Failure::failed(format!("cannot capture the monitor: {e}")))?;
    let (full_width, full_height) = image.dimensions();
    let left = ((plan.source.x - plan.display.bounds.x).round().max(0.0) as u32)
        .min(full_width.saturating_sub(1));
    let top = ((plan.source.y - plan.display.bounds.y).round().max(0.0) as u32)
        .min(full_height.saturating_sub(1));
    let width = (plan.source.width.round() as u32).clamp(1, full_width - left);
    let height = (plan.source.height.round() as u32).clamp(1, full_height - top);
    let mut image = if (left, top, width, height) == (0, 0, full_width, full_height) {
        image
    } else {
        image::imageops::crop_imm(&image, left, top, width, height).to_image()
    };
    if image.dimensions() != (plan.width, plan.height) {
        image = image::imageops::resize(
            &image,
            plan.width,
            plan.height,
            image::imageops::FilterType::Triangle,
        );
    }
    let (format, bytes) = encode_rgba(&image, request.format, request.quality.unwrap_or(80))?;
    Ok(Picture {
        meta: plan.meta,
        format,
        bytes,
    })
}
