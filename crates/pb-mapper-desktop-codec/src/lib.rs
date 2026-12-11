//! H.264 and H.265 as pb-mapper's desktop encoders produce them, and the
//! rules every hardware encoder shares, independent of the platform: Annex B
//! access units and their parameter sets (`annexb`), the length-prefixed
//! samples of VideoToolbox (`avcc`), sequence parameter sets read and written
//! back (`sps`), sending a dropped picture again (`resubmit`), refining a
//! still desktop (`refine`), and how a captured picture becomes the encoded
//! one (`scale`). Pure: no I/O, tested on every platform.

pub mod annexb;
pub mod avcc;
pub mod pipeline;
// Which rate model a pace sweep fits: measurement support for the macOS
// encoder's measurement and video_bench.
#[doc(hidden)]
pub mod rate_fit;
pub mod refine;
pub mod resubmit;
pub mod scale;
// Its own crate; here at the path it always had.
pub use pb_mapper_desktop_sps as sps;

use std::io;

pub(crate) type Result<T> = io::Result<T>;
/// A failure as `ErrorKind::Other`: a message this crate writes, or an
/// error value, which stays the cause; either way its text is the failure's.
pub(crate) fn error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}
