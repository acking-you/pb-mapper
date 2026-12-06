//! Stills from ScreenCaptureKit (macOS 14): the planned part of a display,
//! scaled by the system to the planned size, with the pointer, encoded by
//! ImageIO.

use super::cf;
use block2::RcBlock;
use objc2::{AnyThread, Message, rc::Retained, runtime::AnyClass};
use objc2_core_foundation::{
    CFMutableData, CFNumber, CFRetained, CFString, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{CGImage, CGMainDisplayID, kCGColorSpaceSRGB};
use objc2_foundation::{NSArray, NSError};
use objc2_image_io::{CGImageDestination, kCGImageDestinationLossyCompressionQuality};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCWindow,
};
use pb_mapper_computer_backend::Picture;
use pb_mapper_computer_backend::{MAX_IMAGE, plan_capture};
use pb_mapper_computer_proto::{
    DisplayInfo, Failure, FailureKind, ImageFormat, Rect, ScreenshotRequest,
};
use std::sync::mpsc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);

/// The filter of the display last captured, kept between stills.
#[derive(Default)]
pub(super) struct Screen {
    filter: Option<(u32, Retained<SCContentFilter>)>,
}

struct Sendable<T>(T);
// SAFETY: a retained, immutable ScreenCaptureKit or Core Graphics object
// handed from the completion queue to the waiting thread, which only reads it.
unsafe impl<T> Send for Sendable<T> {}

fn capture_failure(error: Option<&NSError>) -> Failure {
    if !objc2_core_graphics::CGPreflightScreenCaptureAccess() {
        return Failure::new(
            FailureKind::PermissionDenied,
            "macOS has not granted Screen Recording to the app running pb-mapper: allow it in System Settings > Privacy & Security > Screen Recording",
        );
    }
    match error {
        Some(error) => Failure::failed(format!(
            "ScreenCaptureKit failed ({}): {}",
            error.code(),
            error.localizedDescription()
        )),
        None => Failure::failed("ScreenCaptureKit returned nothing"),
    }
}

fn answer<T>(receiver: mpsc::Receiver<Result<T, Failure>>, what: &str) -> Result<T, Failure> {
    receiver.recv_timeout(WAIT).map_err(|_| {
        Failure::new(
            FailureKind::Timeout,
            format!("ScreenCaptureKit did not answer the {what} within 5 s"),
        )
    })?
}

fn display(id: u32) -> Result<Retained<SCDisplay>, Failure> {
    // ScreenCaptureKit asserts the window server connection is up.
    CGMainDisplayID();
    let (sender, receiver) = mpsc::sync_channel(1);
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: null or valid during the call; retained to outlive it.
            let content = unsafe { content.as_ref() }.map(|content| Sendable(content.retain()));
            // SAFETY: the callback owns the optional error for this call.
            let _ = sender.send(content.ok_or_else(|| capture_failure(unsafe { error.as_ref() })));
        },
    );
    // SAFETY: the handler outlives the call; ScreenCaptureKit copies it.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &handler,
        );
    }
    drop(handler);
    let Sendable(content) = answer(receiver, "display list")?;
    // SAFETY: the content's displays and their ids, read on this thread.
    unsafe { content.displays() }
        .to_vec()
        .into_iter()
        .find(|display| unsafe { display.displayID() } == id)
        .ok_or_else(|| Failure::not_found(format!("ScreenCaptureKit does not list display {id}")))
}

impl Screen {
    fn filter(&mut self, id: u32) -> Result<Retained<SCContentFilter>, Failure> {
        if let Some((cached, filter)) = &self.filter
            && *cached == id
        {
            return Ok(filter.clone());
        }
        let display = display(id)?;
        let none: Retained<NSArray<SCWindow>> = NSArray::new();
        // SAFETY: a display and an empty window list.
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &none,
            )
        };
        self.filter = Some((id, filter.clone()));
        Ok(filter)
    }

    pub(super) fn capture(
        &mut self,
        displays: &[DisplayInfo],
        request: &ScreenshotRequest,
        window: Option<Rect>,
    ) -> Result<Picture, Failure> {
        if AnyClass::get(c"SCScreenshotManager").is_none() {
            return Err(Failure::unsupported("screenshots need macOS 14 or later"));
        }
        let plan = plan_capture(displays, request, window)?;
        let filter = self.filter(plan.display.id)?;
        // SAFETY: a fresh configuration, set before ScreenCaptureKit reads it.
        let config = unsafe {
            let config = SCStreamConfiguration::new();
            config.setWidth(plan.width as usize);
            config.setHeight(plan.height as usize);
            if plan.source != plan.display.bounds {
                // In the display's own points.
                config.setSourceRect(CGRect::new(
                    CGPoint::new(
                        plan.source.x - plan.display.bounds.x,
                        plan.source.y - plan.display.bounds.y,
                    ),
                    CGSize::new(plan.source.width, plan.source.height),
                ));
            }
            config.setShowsCursor(true);
            config.setColorSpaceName(kCGColorSpaceSRGB);
            config
        };
        let (sender, receiver) = mpsc::sync_channel(1);
        let handler = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            let image = std::ptr::NonNull::new(image).map(|image| {
                // SAFETY: valid during the call; retained to outlive it.
                Sendable(unsafe { CFRetained::retain(image) })
            });
            // SAFETY: the callback owns the optional error for this call.
            let _ = sender.send(image.ok_or_else(|| capture_failure(unsafe { error.as_ref() })));
        });
        // SAFETY: the handler outlives the call; ScreenCaptureKit copies it.
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &filter,
                &config,
                Some(&handler),
            );
        }
        drop(handler);
        let Sendable(image) = answer(receiver, "screenshot").inspect_err(|_| self.filter = None)?;
        let mut meta = plan.meta;
        // The system may round the size; map by what came back.
        let (width, height) = (
            CGImage::width(Some(&image)) as u32,
            CGImage::height(Some(&image)) as u32,
        );
        if width > 0 && height > 0 {
            meta.width = width;
            meta.height = height;
            meta.scale = f64::from(width) / plan.source.width;
        }
        let (format, bytes) = encode(&image, request.format, request.quality.unwrap_or(80))?;
        Ok(Picture {
            meta,
            format,
            bytes,
        })
    }
}

/// `image` as `format`, falling back to JPEG, then a lower quality, when it
/// would not fit in one reply.
fn encode(
    image: &CGImage,
    format: ImageFormat,
    quality: u8,
) -> Result<(ImageFormat, Vec<u8>), Failure> {
    let encoded = |format: ImageFormat, quality: u8| -> Result<Vec<u8>, Failure> {
        let data = CFMutableData::new(None, 0)
            .ok_or_else(|| Failure::failed("no buffer for the image"))?;
        let kind = CFString::from_static_str(match format {
            ImageFormat::Png => "public.png",
            ImageFormat::Jpeg => "public.jpeg",
        });
        // SAFETY: a mutable data, a type identifier, one image and no options.
        let destination = unsafe { CGImageDestination::with_data(&data, &kind, 1, None) }
            .ok_or_else(|| Failure::failed("ImageIO cannot write the image"))?;
        let quality = CFNumber::new_f64(f64::from(quality.clamp(1, 100)) / 100.0);
        // SAFETY: a static key.
        let options = cf::dictionary(&[(
            unsafe { kCGImageDestinationLossyCompressionQuality },
            &quality,
        )]);
        // SAFETY: one image, as the destination was made for.
        let written = unsafe {
            destination.add_image(image, Some(&options));
            destination.finalize()
        };
        if !written {
            return Err(Failure::failed("ImageIO could not encode the image"));
        }
        Ok(data.to_vec())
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
