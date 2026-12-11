//! What runs on a Mac without a person: the encoder. Capture and injection
//! need the owner's Screen Recording and Accessibility grants, which no CI
//! runner has; the manual checklist covers them.
#![cfg(target_os = "macos")]

use super::{encoder::Encoder, frame::Frame};
use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use pb_mapper_desktop_codec::{
    annexb::{AccessUnit, ParameterSets},
    resubmit::Unit,
    sps::SpsReorder,
};
use pb_mapper_desktop_platform::{
    Waker,
    wait::{Waiter, Wake},
};
use pb_mapper_desktop_proto::VideoCodec;
use std::{
    io::Write,
    ptr::NonNull,
    time::{Duration, Instant},
};

fn picture(width: usize, height: usize) -> CFRetained<CVPixelBuffer> {
    let mut out = std::ptr::null_mut();
    // SAFETY: `out` is a local the call fills.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            None,
            NonNull::from(&mut out),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) }
}

mod encoder;
