//! Neutral encoder rules shared by every hardware encoder: when a pipeline's
//! output is late, and the capture thread of a push source. The bitstream
//! itself is `pb-mapper-desktop-codec`'s, re-exported here.
#[cfg(all(test, target_os = "macos"))]
pub(crate) use pb_mapper_desktop_codec::rate_fit;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use pb_mapper_desktop_codec::sps;
pub(crate) use pb_mapper_desktop_codec::{annexb, pipeline, refine};
// VideoToolbox's samples, and sending a dropped picture again.
#[cfg(target_os = "macos")]
pub(crate) use pb_mapper_desktop_codec::{avcc, resubmit};
// The capture thread a push source's pictures come from: the Windows host's,
// tested everywhere.
pub(crate) mod present_waiter;

const _: () = assert!(
    crate::oop::ipc::MAX_FRAME >= annexb::MAX_ACCESS_UNIT,
    "the helper pipe carries a whole access unit"
);

/// An error of the hardware codec itself, rather than of the capture or the
/// scaler around it. An H.265 one is `EncoderFailed`: thread C then ends the
/// session, and this host offers H.265 no more. Its kind crosses the
/// helper pipe as it is.
pub(crate) fn codec_error(kind: crate::VideoCodec, failure: std::io::Error) -> std::io::Error {
    if kind == crate::VideoCodec::H265 {
        crate::BackendError::new(
            crate::FailureKind::EncoderFailed { codec: kind },
            failure.to_string(),
        )
        .into()
    } else {
        failure
    }
}
