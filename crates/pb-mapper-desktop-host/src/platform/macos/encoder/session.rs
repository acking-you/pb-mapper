//! The compression session's properties: what VideoToolbox is asked to
//! create, and what it says it can encode.
use super::*;

pub(super) fn codec_type(codec: VideoCodec) -> Result<CMVideoCodecType> {
    match codec {
        VideoCodec::H264 => Ok(kCMVideoCodecType_H264),
        VideoCodec::H265 => Ok(kCMVideoCodecType_HEVC),
        VideoCodec::Jpeg => Err(error("the hardware encoder encodes H.264 or H.265")),
    }
}

/// Constants of macOS 11.3, looked up when used: H.264's low-latency rate
/// control, and the constrained profile it takes.
pub(super) const LOW_LATENCY: &std::ffi::CStr =
    c"kVTVideoEncoderSpecification_EnableLowLatencyRateControl";

pub(super) const CONSTRAINED_HIGH: &std::ffi::CStr =
    c"kVTProfileLevel_H264_ConstrainedHigh_AutoLevel";

/// Of macOS 12.0: the highest QP rate control may give a picture. Under low
/// latency VideoToolbox's own is lower, and a picture it cannot fit at that
/// QP is dropped: on an M6, fresh 1080p noise at 4 Mbit/s and 60 FPS lost
/// 169 of 180 H.264 pictures with its own and 90 with 51, and H.265 135 and
/// 90 (`video_toolbox_drops`). 51 is the top of the 8-bit H.264 and H.265
/// range.
pub(super) const MAX_QP: &std::ffi::CStr = c"kVTCompressionPropertyKey_MaxAllowedFrameQP";

pub(super) const MAX_QP_VALUE: i64 = 51;

/// The encoder specification: H.265 on hardware only; H.264 on hardware
/// where there is one; both with low-latency rate control when asked.
pub(super) fn specification(codec: VideoCodec, low_latency: bool) -> CFRetained<CFDictionary> {
    // SAFETY: VideoToolbox's static keys, alive for the process.
    unsafe {
        let hardware = match codec {
            VideoCodec::H265 => kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
            VideoCodec::H264 | VideoCodec::Jpeg => {
                kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder
            }
        };
        match low_latency.then(|| cf::symbol(LOW_LATENCY)).flatten() {
            Some(latency) => {
                cf::dictionary(&[(hardware, cf::boolean(true)), (latency, cf::boolean(true))])
            }
            None => cf::dictionary(&[(hardware, cf::boolean(true))]),
        }
    }
}

/// A session of `codec` at `width` x `height`, its output to `shared`.
pub(super) fn create(
    codec: VideoCodec,
    width: u32,
    height: u32,
    low_latency: bool,
    shared: *const Shared,
) -> Result<CFRetained<VTCompressionSession>> {
    let mut session = std::ptr::null_mut();
    // SAFETY: the dictionary lives through the call; `shared` outlives the
    // session, which is invalidated before it drops.
    let status = unsafe {
        VTCompressionSession::create(
            None,
            width as i32,
            height as i32,
            codec_type(codec)?,
            Some(&specification(codec, low_latency)),
            None,
            None,
            Some(output),
            shared.cast_mut().cast(),
            NonNull::from(&mut session),
        )
    };
    cf::check("creating the hardware video encoder", status)?;
    let session = NonNull::new(session).ok_or_else(|| error("VideoToolbox returned no session"))?;
    // SAFETY: a Create-rule result, released when this drops.
    Ok(unsafe { CFRetained::from_raw(session) })
}

pub(super) fn set(session: &VTCompressionSession, key: &CFString, value: &CFType) -> Result<()> {
    // SAFETY: a session property, a CF key and value.
    let status = unsafe { VTSessionSetProperty(session, key, Some(value)) };
    cf::check("configuring the hardware video encoder", status)
}

/// A session's property, as `T`.
pub(super) fn get<T: objc2_core_foundation::ConcreteType>(
    session: &VTCompressionSession,
    key: &CFString,
) -> Option<CFRetained<T>> {
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `value` receives a retained CF value.
    let status = unsafe {
        VTSessionCopyProperty(
            session,
            key,
            None,
            (&mut value as *mut *const CFType).cast(),
        )
    };
    let value = NonNull::new(value.cast_mut()).filter(|_| status == 0)?;
    // SAFETY: a Copy-rule result.
    unsafe { CFRetained::from_raw(value) }.downcast::<T>().ok()
}

/// The data-rate cap: half again the mean, over a second.
pub(super) fn data_rate_limits(bitrate: u32) -> CFRetained<CFArray> {
    let bytes = cf::number(i64::from(bitrate) / 8 * 3 / 2);
    let seconds = cf::float(1.0);
    let values: [&CFType; 2] = [&bytes, &seconds];
    let array = CFArray::<CFType>::from_objects(&values);
    // SAFETY: an array of CF numbers is an opaque array.
    unsafe { CFRetained::cast_unchecked(array) }
}

/// Whether this Mac encodes `codec` on hardware: H.264 always (software
/// where a virtual Mac has no encoder), H.265 where a session can be made.
/// Asked once per process.
pub(crate) fn encodes(codec: VideoCodec) -> bool {
    static H265: OnceLock<bool> = OnceLock::new();
    match codec {
        VideoCodec::H264 => true,
        VideoCodec::Jpeg => false,
        VideoCodec::H265 => *H265.get_or_init(|| {
            match create(VideoCodec::H265, 1280, 720, false, std::ptr::null()) {
                Ok(session) => {
                    // SAFETY: never encoded on; invalidated once.
                    unsafe { session.invalidate() };
                    true
                }
                Err(_) => false,
            }
        }),
    }
}
