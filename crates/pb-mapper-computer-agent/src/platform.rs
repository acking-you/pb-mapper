//! Vision on a macOS controller. A small picture is read at twice its size:
//! Vision misses isolated characters (a calculator's keys) at their own
//! size and finds them doubled (measured on a 460x816 window: 7 lines
//! against 11).

use crate::ocr::{self, TextBox};
use objc2::AnyThread;
use objc2_core_foundation::{CFData, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage,
    CGImageAlphaInfo, CGInterpolationQuality,
};
use objc2_foundation::{NSArray, NSDictionary, NSRange, NSString};
use objc2_image_io::CGImageSource;
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};
use pb_mapper_computer_proto::Failure;

/// Pictures with no side longer than this are read at twice their size.
const UPSCALE_BELOW: usize = 2000;

/// `image` decoded, and drawn twice as large when small.
fn prepared(image: &[u8]) -> Result<CFRetained<CGImage>, Failure> {
    let unreadable = || Failure::failed("the picture does not decode");
    let data = CFData::from_bytes(image);
    // SAFETY: image data and no options; the first image of it.
    let decoded = unsafe { CGImageSource::with_data(&data, None) }
        .and_then(|source| unsafe { source.image_at_index(0, None) })
        .ok_or_else(unreadable)?;
    let (width, height) = (
        CGImage::width(Some(&decoded)),
        CGImage::height(Some(&decoded)),
    );
    if width == 0 || height == 0 || width.max(height) > UPSCALE_BELOW {
        return Ok(decoded);
    }
    let (width, height) = (width * 2, height * 2);
    let space = CGColorSpace::new_device_rgb().ok_or_else(unreadable)?;
    // SAFETY: a context that allocates its own pixels (null data, rows of
    // its choosing), 8-bit RGBA.
    let context = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            0,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .ok_or_else(unreadable)?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    let all = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&context), all, Some(&decoded));
    CGBitmapContextCreateImage(Some(&context)).ok_or_else(unreadable)
}

pub(crate) fn recognize(
    image: &[u8],
    width: u32,
    height: u32,
    query: Option<&str>,
) -> Result<Vec<TextBox>, Failure> {
    objc2::rc::autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setUsesLanguageCorrection(true);
        request.setAutomaticallyDetectsLanguage(true);
        let languages = NSArray::from_retained_slice(&[
            NSString::from_str("zh-Hans"),
            NSString::from_str("en-US"),
        ]);
        request.setRecognitionLanguages(&languages);
        let picture = prepared(image)?;
        // SAFETY: a decoded image and no options.
        let handler = unsafe {
            VNImageRequestHandler::initWithCGImage_options(
                VNImageRequestHandler::alloc(),
                &picture,
                &NSDictionary::new(),
            )
        };
        let base: &VNRequest = &request;
        handler
            .performRequests_error(&NSArray::from_slice(&[base]))
            .map_err(|error| {
                Failure::failed(format!(
                    "Vision could not read the picture: {}",
                    error.localizedDescription()
                ))
            })?;
        let (w, h) = (f64::from(width), f64::from(height));
        let lowered = query.map(str::to_lowercase);
        let mut boxes = Vec::new();
        for observation in request
            .results()
            .map(|results| results.to_vec())
            .unwrap_or_default()
        {
            let Some(best) = observation.topCandidates(1).firstObject() else {
                continue;
            };
            let text = best.string().to_string();
            // Vision's boxes are normalised, origin bottom left.
            let to_picture = |rect: objc2_core_foundation::CGRect| {
                (
                    rect.origin.x * w,
                    (1.0 - rect.origin.y - rect.size.height) * h,
                    rect.size.width * w,
                    rect.size.height * h,
                )
            };
            // SAFETY: a plain property read of an observation.
            let mut area = to_picture(unsafe { observation.boundingBox() });
            let mut quality = None;
            if let Some(query) = &lowered {
                let lower = text.to_lowercase();
                let Some((start, end, found)) = ocr::locate(&lower, query) else {
                    continue;
                };
                quality = Some(found);
                // Box only the match, where lowering kept every offset.
                if lower.len() == text.len()
                    && let (Some(before), Some(part)) = (text.get(..start), text.get(start..end))
                {
                    let range =
                        NSRange::new(before.encode_utf16().count(), part.encode_utf16().count());
                    // SAFETY: a range inside the candidate's string, in UTF-16
                    // units as NSString counts them.
                    if let Ok(rectangle) = unsafe { best.boundingBoxForRange_error(range) } {
                        // SAFETY: as above.
                        area = to_picture(unsafe { rectangle.boundingBox() });
                    }
                }
            }
            boxes.push(TextBox {
                text,
                confidence: best.confidence(),
                x: area.0,
                y: area.1,
                width: area.2,
                height: area.3,
                quality,
            });
        }
        Ok(boxes)
    })
}
