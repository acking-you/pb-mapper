//! The galaxy view's per-frame geometry, exported for `dart:ffi`. The geometry
//! itself lives in `pb-mapper-galaxy`; this is only the pointer boundary.

use std::slice;

/// Larger buffers than these are refused as malformed.
const MAX_SCENE: u32 = 1 << 22;
const MAX_OUT: u32 = 1 << 24;

/// Computes one galaxy frame through [`pb_mapper_galaxy::compute`] (the
/// buffer layouts are in [`pb_mapper_galaxy`]'s crate docs).
///
/// Returns the number of values written to `out`; when `capacity` is too
/// small, minus the number needed (and `out` holds nothing usable); -1 for a
/// null pointer, an oversized buffer, a `frame_len` other than
/// [`pb_mapper_galaxy::FRAME_FIELDS`], or a malformed scene or frame.
///
/// A leaf call, unlike the JSON-envelope exports: it allocates nothing the
/// caller must free, takes no lock, makes no callback, and catches any panic
/// (reported as -1), so the UI can call it once per frame on its own thread.
///
/// # Safety
///
/// `scene`, `frame` and `out` must be valid and aligned for `scene_len`,
/// `frame_len` and `capacity` elements for the duration of the call, and
/// `out` must not overlap the other two. `out` may be null only when
/// `capacity` is 0. The caller keeps ownership of all three.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pb_mapper_galaxy_frame_v1(
    scene: *const f64,
    scene_len: u32,
    frame: *const f64,
    frame_len: u32,
    out: *mut f32,
    capacity: u32,
) -> i64 {
    if scene.is_null() || frame.is_null() || scene_len > MAX_SCENE || capacity > MAX_OUT {
        return -1;
    }
    // A frame has one length, and `compute` refuses any other; refusing it
    // here means no slice is ever built over a length the pointer may not back.
    if frame_len as usize != pb_mapper_galaxy::FRAME_FIELDS {
        return -1;
    }
    if out.is_null() && capacity > 0 {
        return -1;
    }
    // SAFETY: both pointers are non-null, both lengths are bounded, and the
    // caller guarantees each is valid and aligned for its length for the
    // duration of the call.
    let (scene, frame) = unsafe {
        (
            slice::from_raw_parts(scene, scene_len as usize),
            slice::from_raw_parts(frame, frame_len as usize),
        )
    };
    let out: &mut [f32] = if capacity == 0 {
        &mut []
    } else {
        // SAFETY: as above; `out` is non-null, writable for `capacity`
        // elements, and overlaps neither input.
        unsafe { slice::from_raw_parts_mut(out, capacity as usize) }
    };
    pb_mapper_galaxy::compute(scene, frame, out)
}
