//! What part of which display a screenshot takes and at what size, the
//! same on every OS, and encoding pixels where the OS does not.

use pb_mapper_computer_proto::{
    CaptureMeta, DEFAULT_MAX_SIZE, DisplayInfo, Failure, FailureKind, Point, Rect,
    ScreenshotRequest, fit_within,
};

/// The largest encoded image a reply carries: one payload record, less room
/// for its JSON.
pub(crate) const MAX_IMAGE: usize = pb_mapper_desktop_transport::wire::MAX_PAYLOAD - 64 * 1024;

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

/// RGBA pixels as `format`, falling back to JPEG, then a lower quality, when
/// a PNG would not fit in one reply.
#[cfg(windows)]
pub(crate) fn encode_rgba(
    image: &image::RgbaImage,
    format: pb_mapper_computer_proto::ImageFormat,
    quality: u8,
) -> Result<(pb_mapper_computer_proto::ImageFormat, Vec<u8>), Failure> {
    use image::ImageEncoder;
    use pb_mapper_computer_proto::ImageFormat;
    let encoded =
        |format: ImageFormat, quality: u8| -> Result<Vec<u8>, Failure> {
            let mut bytes = Vec::new();
            let (width, height) = image.dimensions();
            match format {
                ImageFormat::Png => image::codecs::png::PngEncoder::new(&mut bytes).write_image(
                    image.as_raw(),
                    width,
                    height,
                    image::ExtendedColorType::Rgba8,
                ),
                ImageFormat::Jpeg => {
                    // JPEG has no alpha.
                    let rgb = image::DynamicImage::ImageRgba8(image.clone()).to_rgb8();
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                        .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
                }
            }
            .map_err(|e| Failure::failed(format!("cannot encode the screenshot: {e}")))?;
            Ok(bytes)
        };
    let first = encoded(format, quality)?;
    if first.len() <= MAX_IMAGE {
        return Ok((format, first));
    }
    for quality in [80, 60] {
        let jpeg = encoded(ImageFormat::Jpeg, quality)?;
        if jpeg.len() <= MAX_IMAGE {
            return Ok((ImageFormat::Jpeg, jpeg));
        }
    }
    Err(Failure::failed(
        "the screenshot does not fit in a reply even as JPEG",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn displays() -> Vec<DisplayInfo> {
        vec![
            DisplayInfo {
                id: 1,
                name: "main".into(),
                bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
                scale: 2.0,
                primary: true,
            },
            DisplayInfo {
                id: 2,
                name: "side".into(),
                bounds: Rect::new(1512.0, 0.0, 1920.0, 1080.0),
                scale: 1.0,
                primary: false,
            },
        ]
    }

    #[test]
    fn a_retina_display_is_fitted_and_maps_back() {
        let plan = plan_capture(&displays(), &ScreenshotRequest::default(), None).unwrap();
        assert_eq!(plan.display.id, 1);
        assert_eq!((plan.width, plan.height), (1568, 1018));
        // A pixel of the picture lands on the point under it.
        let point = plan.meta.to_screen(784.0, 509.0);
        assert!(
            (point.x - 756.0).abs() < 0.5 && (point.y - 491.0).abs() < 0.5,
            "{point:?}"
        );
        let full = plan_capture(
            &displays(),
            &ScreenshotRequest {
                max_size: Some(0),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!((full.width, full.height), (3024, 1964));
        assert_eq!(full.meta.scale, 2.0);
    }

    #[test]
    fn a_window_is_taken_from_the_display_holding_most_of_it() {
        let window = Rect::new(1400.0, 100.0, 800.0, 600.0);
        let plan = plan_capture(&displays(), &ScreenshotRequest::default(), Some(window)).unwrap();
        assert_eq!(plan.display.id, 2);
        assert_eq!(plan.source, Rect::new(1512.0, 100.0, 688.0, 600.0));
        assert_eq!(plan.meta.origin, Point::new(1512.0, 100.0));
        assert_eq!((plan.width, plan.height), (688, 600));
        assert!(
            plan_capture(
                &displays(),
                &ScreenshotRequest::default(),
                Some(Rect::new(-500.0, -500.0, 10.0, 10.0))
            )
            .is_err()
        );
        assert!(
            plan_capture(
                &displays(),
                &ScreenshotRequest {
                    display: Some(9),
                    ..Default::default()
                },
                None
            )
            .is_err()
        );
    }
}
