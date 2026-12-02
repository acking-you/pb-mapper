//! VideoToolbox's output callback: a sample buffer to an access unit with
//! its parameter sets, cropped to the content of a padded frame.
use super::*;

/// A unit's luma mean squared error, where its session measures it.
#[cfg(test)]
pub(super) fn luma_error(sample: &CMSampleBuffer) -> Option<f64> {
    let metrics = cf::symbol(c"kVTSampleAttachmentKey_QualityMetrics")?;
    let luma = cf::symbol(c"kVTSampleAttachmentQualityMetricsKey_LumaMeanSquaredError")?;
    // SAFETY: the encoder's sample, read only.
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    // SAFETY: a sample's attachments are an array of dictionaries.
    let attachments = unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary>>(attachments) };
    let first = attachments.get(0)?;
    cf::value::<CFDictionary>(&first, metrics)
        .and_then(|metrics| cf::value::<CFNumber>(&metrics, luma))
        .and_then(|error| error.as_f64())
}

/// The most parameter sets read from a format: H.265's VPS, SPS and PPS,
/// and the few SEI units an encoder may add.
pub(super) const MAX_PARAMETER_SETS: usize = 8;

/// A format description's NAL length size and, when `include_sets` is
/// set, up to `MAX_PARAMETER_SETS` parameter sets in order. They borrow
/// from `format` without allocating.
pub(super) fn format_sets(
    codec: VideoCodec,
    format: &CMFormatDescription,
    include_sets: bool,
) -> Result<([&[u8]; MAX_PARAMETER_SETS], usize, usize)> {
    let read = |index: usize,
                pointer: *mut *const u8,
                size: *mut usize,
                count: *mut usize,
                length: *mut c_int| {
        // SAFETY: every out pointer is to a local or null; the format is the
        // sample's own.
        unsafe {
            match codec {
                VideoCodec::H265 => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    format, index, pointer, size, count, length,
                ),
                VideoCodec::H264 | VideoCodec::Jpeg => {
                    CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        format, index, pointer, size, count, length,
                    )
                }
            }
        }
    };
    let (mut count, mut length) = (0usize, 0 as c_int);
    cf::check(
        "reading the encoder's parameter sets",
        read(
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut count,
            &mut length,
        ),
    )?;
    let mut sets: [&[u8]; MAX_PARAMETER_SETS] = [&[]; MAX_PARAMETER_SETS];
    let count = if include_sets {
        count.min(MAX_PARAMETER_SETS)
    } else {
        0
    };
    for (index, slot) in sets.iter_mut().enumerate().take(count) {
        let (mut pointer, mut size): (*const u8, usize) = (std::ptr::null(), 0);
        cf::check(
            "reading a parameter set",
            read(
                index,
                &mut pointer,
                &mut size,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ),
        )?;
        if pointer.is_null() || size == 0 || size > 64 * 1024 {
            return Err(error("invalid parameter set"));
        }
        // SAFETY: VideoToolbox's pointer into the format's own storage,
        // `size` bytes, alive while `format` is.
        *slot = unsafe { std::slice::from_raw_parts(pointer, size) };
    }
    Ok((sets, count, usize::try_from(length).unwrap_or(0)))
}

/// A sample's bytes: the block buffer's own when contiguous, else copied
/// into `scratch`.
pub(super) fn bytes<'a>(sample: &'a CMSampleBuffer, scratch: &'a mut Vec<u8>) -> Result<&'a [u8]> {
    // SAFETY: the encoder's sample, read only.
    let block =
        unsafe { sample.data_buffer() }.ok_or_else(|| error("encoded sample has no data"))?;
    let (mut here, mut total, mut pointer) = (0usize, 0usize, std::ptr::null_mut());
    // SAFETY: out pointers to locals.
    let status = unsafe { block.data_pointer(0, &mut here, &mut total, &mut pointer) };
    cf::check("reading an encoded sample", status)?;
    if total > crate::codec::annexb::MAX_ACCESS_UNIT {
        return Err(error("access unit exceeds video limit"));
    }
    if here == total && !pointer.is_null() {
        // SAFETY: `total` contiguous bytes the block holds; the sample, and
        // its block, outlive the borrow.
        return Ok(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), total) });
    }
    scratch.clear();
    scratch.resize(total, 0);
    let destination =
        NonNull::new(scratch.as_mut_ptr().cast()).ok_or_else(|| error("no buffer"))?;
    // SAFETY: `scratch` holds `total` bytes.
    let status = unsafe { block.copy_data_bytes(0, total, destination) };
    cf::check("copying an encoded sample", status)?;
    Ok(scratch)
}

/// The callback of every session, on VideoToolbox's thread.
pub(super) unsafe extern "C-unwind" fn output(
    refcon: *mut c_void,
    token: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: the session's refcon is its `Shared`, alive until the session
    // is invalidated; null only for the probe, which encodes nothing.
    let Some(shared) = (unsafe { refcon.cast::<Shared>().as_ref() }) else {
        return;
    };
    // SAFETY: null or the sample, valid during the call.
    let sample = unsafe { sample.as_ref() };
    if receive(shared, token as usize as u64, status, flags, sample) {
        shared.waker.wake();
    }
}

/// One output, into the queue. Whether thread C has something to do.
pub(super) fn receive(
    shared: &Shared,
    token: u64,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: Option<&CMSampleBuffer>,
) -> bool {
    let now = Instant::now();
    let mut state = shared.state.lock();
    if state.failure.is_some() {
        return false;
    }
    let Some(pending) = state.pending.pop_front() else {
        state.failure = Some(Failure::Codec("unsolicited video output".into()));
        return true;
    };
    if pending.token != token {
        state.failure = Some(Failure::Codec(
            "the hardware encoder reordered its output".into(),
        ));
        return true;
    }
    if status != 0 {
        state.failure = Some(Failure::Codec(format!(
            "hardware video encoding failed (OSStatus {status})"
        )));
        return true;
    }
    let previous = state.last_output.replace(now);
    let Some(sample) = sample.filter(|_| !flags.contains(VTEncodeInfoFlags::FrameDropped)) else {
        // Dropped: what follows still decodes; a keyframe asked for is
        // asked for again, and the newest picture is sent again unless a
        // later unit in flight replaces it (the mailbox's unit is pending
        // too).
        state.dropped += 1;
        let last = state.pending.is_empty();
        let resubmit = state.resubmit.dropped(pending.picture, last);
        let keyframe = pending.keyframe && !std::mem::replace(&mut state.keyframe_due, true);
        return keyframe || resubmit;
    };
    let keyframe = sync(sample);
    if late(pending.at, previous, now) {
        state.wait_independent = true;
        return !std::mem::replace(&mut state.keyframe_due, true);
    }
    if state.wait_independent && !keyframe {
        // A picture after a discarded one may refer to it.
        return !std::mem::replace(&mut state.keyframe_due, true);
    }
    match convert(shared, &mut state, sample, keyframe) {
        Ok(bytes) => {
            state.wait_independent = false;
            let duplicate = state.resubmit.kept(pending.picture);
            #[cfg(test)]
            if shared.quality
                && let Some(error) = luma_error(sample)
            {
                state.probe.quality.push_back((pending.pts_us, error));
            }
            let encode_us = now.saturating_duration_since(pending.at).as_micros();
            state.ready.push_back(EncodedFrame {
                format: VideoFormat {
                    codec: shared.codec,
                    width: shared.frame.content.0,
                    height: shared.frame.content.1,
                    keyframe,
                    pts_us: pending.pts_us,
                    duplicate,
                    encode_us: u32::try_from(encode_us).unwrap_or(u32::MAX),
                    gop: shared.gop,
                },
                bytes,
            });
        }
        Err(failure) => {
            if matches!(failure, Failure::Crop) {
                UNPADDED.store(true, Ordering::Release);
            }
            state.failure = Some(failure);
        }
    }
    true
}

/// `sample`, a unit VideoToolbox kept, as Annex B: a keyframe's parameter
/// sets in front, a padded frame's SPS cropped (`cropped_sets`).
pub(super) fn convert(
    shared: &Shared,
    state: &mut State,
    sample: &CMSampleBuffer,
    keyframe: bool,
) -> std::result::Result<Vec<u8>, Failure> {
    let codec = |failure: std::io::Error| Failure::Codec(failure.to_string());
    // SAFETY: the sample's format, retained for the borrow below.
    let format = unsafe { sample.format_description() }
        .ok_or_else(|| codec(error("encoded sample has no format")))?;
    let (mut sets, mut count, length) =
        format_sets(shared.codec, &format, keyframe).map_err(codec)?;
    if keyframe && shared.frame.cropped() {
        let cropped = cropped_sets(&mut state.cropped, shared, &format, &sets[..count])
            .ok_or(Failure::Crop)?;
        count = cropped.len().min(MAX_PARAMETER_SETS);
        for (slot, set) in sets.iter_mut().zip(cropped) {
            *slot = set.as_slice();
        }
    }
    let mut out = Vec::new();
    let bytes = bytes(sample, &mut state.sample).map_err(codec)?;
    annex_b(shared.codec, bytes, length, &sets[..count], &mut out).map_err(codec)?;
    Ok(out)
}

/// A padded frame's parameter sets as they go out, the SPS among `sets`
/// cropped to its content: read when `format` is not the one they were last
/// read for, and kept with it. `None` where the SPS will not crop.
pub(super) fn cropped_sets<'a>(
    kept: &'a mut Option<Cropped>,
    shared: &Shared,
    format: &CFRetained<CMFormatDescription>,
    sets: &[&[u8]],
) -> Option<&'a [Vec<u8>]> {
    let read = kept
        .as_ref()
        .is_some_and(|kept| std::ptr::eq::<CMFormatDescription>(&*kept.format, &**format));
    if !read {
        // Whether the format is new, decided apart from `read`, so that a
        // cache that crops again for the format it kept counts more crops
        // than formats.
        #[cfg(test)]
        let reads = {
            let before = kept
                .as_ref()
                .map_or(CropReads::default(), |kept| kept.reads);
            let kept_format = kept.as_ref().map(|kept| &*kept.format);
            let new_format = !kept_format.is_some_and(|kept| std::ptr::addr_eq(kept, &**format));
            CropReads {
                crops: before.crops + 1,
                formats: before.formats + usize::from(new_format),
            }
        };
        *kept = None;
        let cropped = crop_sets(shared.codec, sets, shared.frame.content)?;
        *kept = Some(Cropped {
            format: format.clone(),
            sets: cropped,
            #[cfg(test)]
            reads,
        });
    }
    kept.as_ref().map(|kept| kept.sets.as_slice())
}
