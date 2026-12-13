//! Stills for a viewer with no decoder: ScreenCaptureKit's screenshot
//! (macOS 14) fitted inside 1600x1000, as a quality-65 JPEG from ImageIO,
//! as Windows sends. Below macOS 14 there is none. A display that sleeps
//! fails the still and is lit (`power.rs`), at once at a session's start or
//! a resume, a moment later when it turned off between two stills.

use super::{capture, cf, frame::Frame, power, wake::SleepWatch};
use block2::RcBlock;
use objc2::{rc::Retained, runtime::AnyClass};
use objc2_core_foundation::{CFMutableData, CFRetained, CFString};
use objc2_core_graphics::CGImage;
use objc2_foundation::NSError;
use objc2_image_io::{CGImageDestination, kCGImageDestinationLossyCompressionQuality};
use objc2_screen_capture_kit::{SCContentFilter, SCScreenshotManager};
use pb_mapper_desktop_platform::{BackendError, FailureKind, Result, StillCapture, error};
use pb_mapper_desktop_proto::Display;
use pb_mapper_desktop_qos::scaled_size;
use std::{sync::mpsc, time::Instant};

const MAX_SIZE: (u32, u32) = (1600, 1000);
const QUALITY: f64 = 0.65;

/// The filter of the display last captured, kept between stills, and
/// what the stills found of the display's sleep.
#[derive(Default)]
pub struct SckStill {
    filter: Option<(u32, Retained<SCContentFilter>)>,
    watch: SleepWatch,
}

impl SckStill {
    fn filter(&mut self, id: u32) -> Result<Retained<SCContentFilter>> {
        if let Some((cached, filter)) = &self.filter
            && *cached == id
        {
            return Ok(filter.clone());
        }
        let filter = capture::filter(&*capture::display(id)?);
        self.filter = Some((id, filter.clone()));
        Ok(filter)
    }
}

impl StillCapture for SckStill {
    fn independent(&self) -> impl FnOnce() -> Option<Self> + Send + 'static {
        || Some(Self::default())
    }
    fn observe(&mut self, display: &Display) -> Result<Vec<u8>> {
        let check = || match super::desktop::on_console()? {
            pb_mapper_desktop_proto::DesktopKind::Ordinary => Ok(()),
            _ => Err(std::io::Error::from(BackendError::new(
                FailureKind::SecureDesktop,
                "screen is locked",
            ))),
        };
        check()?;
        let jpeg = self.jpeg(display)?;
        check()?;
        Ok(jpeg)
    }
    /// In an autorelease pool of its own, which thread C lacks.
    fn jpeg(&mut self, display: &Display) -> Result<Vec<u8>> {
        objc2::rc::autoreleasepool(|_| self.screenshot(display))
    }
}

impl SckStill {
    fn screenshot(&mut self, display: &Display) -> Result<Vec<u8>> {
        if AnyClass::get(c"SCScreenshotManager").is_none() {
            return Err(BackendError::new(
                FailureKind::Unsupported,
                "still capture needs macOS 14 or later",
            )
            .into());
        }
        // `PlatformBackend::still` checked the session just before: this
        // login owns the screen, unlocked. A sleeping display would give
        // ScreenCaptureKit nothing to show.
        let now = Instant::now();
        if power::sleeping(display.id) {
            if self.watch.asleep(now) {
                power::light();
            }
            return Err(power::waking());
        }
        self.watch.awake(now);
        let filter = self.filter(display.id)?;
        let (width, height) = scaled_size(display.width, display.height, MAX_SIZE.0, MAX_SIZE.1);
        let prepared = capture::configuration(Frame::exact(width, height), false);
        let (sender, receiver) = mpsc::sync_channel(1);
        // `backgroundColor` is not retained. The block keeps one retain
        // until ScreenCaptureKit releases it, which is after the callback,
        // including when the wait below has already timed out. The clone
        // inside only borrows, so the block stays `Fn`.
        let background = prepared.background();
        let handler = RcBlock::new(move |image: *mut CGImage, failure: *mut NSError| {
            let _background = background.clone();
            let image = std::ptr::NonNull::new(image).map(|image| {
                // SAFETY: valid during the call; retained to outlive it.
                unsafe { CFRetained::retain(image) }
            });
            // SAFETY: the callback owns the optional error for this call.
            let _ = sender
                .send(image.ok_or_else(|| capture::failure(unsafe { failure.as_ref() }).into()));
        });
        // SAFETY: the handler outlives the call; ScreenCaptureKit copies it.
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &filter,
                &prepared.config,
                Some(&handler),
            );
        }
        drop(handler);
        let image = capture::answer(receiver, "screenshot").inspect_err(|_| self.filter = None)?;
        jpeg(&image)
    }
}

/// `image` as a JPEG.
fn jpeg(image: &CGImage) -> Result<Vec<u8>> {
    let data = CFMutableData::new(None, 0).ok_or_else(|| error("no buffer for the JPEG"))?;
    let kind = CFString::from_static_str("public.jpeg");
    let quality = cf::float(QUALITY);
    // SAFETY: a static key.
    let options = cf::dictionary(&[(
        unsafe { kCGImageDestinationLossyCompressionQuality },
        &quality,
    )]);
    // SAFETY: a mutable data, a type identifier and no options.
    let destination = unsafe { CGImageDestination::with_data(&data, &kind, 1, None) }
        .ok_or_else(|| error("ImageIO cannot write JPEG"))?;
    // SAFETY: one image, as the destination was made for.
    let written = unsafe {
        destination.add_image(image, Some(&options));
        destination.finalize()
    };
    if !written {
        return Err(error("ImageIO could not encode the JPEG"));
    }
    Ok(data.to_vec())
}
