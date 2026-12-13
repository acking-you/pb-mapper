//! A JPEG still of a display, for viewers that decode nothing else: xcap's
//! capture, scaled into 1600x1000 at quality 65.
use super::desktop::display_lost;
use crate::{Display, Result, error, platform::StillCapture};

pub(crate) struct XcapJpeg;
impl StillCapture for XcapJpeg {
    fn independent(&self) -> impl FnOnce() -> Option<Self> + Send + 'static {
        || Some(Self)
    }

    fn observe(&mut self, display: &Display) -> Result<Vec<u8>> {
        use windows::Win32::{
            System::StationsAndDesktops::GetThreadDesktop, System::Threading::GetCurrentThreadId,
        };
        let _dpi = super::desktop::DpiScope::enter();
        // This worker never binds to the secure desktop, even in a
        // privileged helper process. Refuse a non-default thread desktop.
        // SAFETY: the borrowed handle belongs to this live thread.
        let own = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.map_err(error)?;
        if !super::win32::is_default_desktop(own)? {
            return Err(crate::BackendError::new(
                crate::FailureKind::SecureDesktop,
                "ordinary desktop required",
            )
            .into());
        }
        super::desktop::available()?;
        let jpeg = self.jpeg(display)?;
        super::desktop::available()?;
        Ok(jpeg)
    }
    fn jpeg(&mut self, display: &Display) -> Result<Vec<u8>> {
        // A JPEG session captures a still each tick: it keeps the display
        // and the system awake as the encoder's submit does.
        super::power::touch();
        let monitor = xcap::Monitor::all()
            .map_err(error)?
            .into_iter()
            .find(|m| m.id().ok() == Some(display.id))
            .ok_or_else(|| {
                display_lost(
                    "Selected display is no longer available; stop sharing and select a display",
                )
            })?;
        let start = std::time::Instant::now();
        let image = monitor.capture_image().map_err(error)?;
        let captured = std::time::Instant::now();
        let image = image::DynamicImage::ImageRgba8(image);
        let rgb = image
            .resize(1600, 1000, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let scaled = std::time::Instant::now();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 65)
            .encode_image(&rgb)
            .map_err(error)?;
        tracing::trace!(
            readback_us = captured.duration_since(start).as_micros() as u64,
            scale_us = scaled.duration_since(captured).as_micros() as u64,
            jpeg_us = scaled.elapsed().as_micros() as u64,
            bytes = jpeg.len(),
            "Windows still capture"
        );
        Ok(jpeg)
    }
}
