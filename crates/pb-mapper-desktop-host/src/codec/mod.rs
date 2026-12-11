//! Neutral encoder rules shared by every hardware encoder: when a pipeline's
//! output is late, and the capture thread of a push source. The bitstream
//! itself is `pb-mapper-desktop-codec`'s, re-exported here.
#[cfg(windows)]
pub(crate) use pb_mapper_desktop_codec::sps;
pub(crate) use pb_mapper_desktop_codec::{annexb, pipeline, refine};
// The capture thread a push source's pictures come from: the Windows host's.
pub(crate) mod present_waiter;

const _: () = assert!(
    crate::oop::ipc::MAX_FRAME >= annexb::MAX_ACCESS_UNIT,
    "the helper pipe carries a whole access unit"
);

// The platforms' too, the seam's; here at the path it had.
#[cfg(windows)]
pub(crate) use pb_mapper_desktop_platform::codec_error;
