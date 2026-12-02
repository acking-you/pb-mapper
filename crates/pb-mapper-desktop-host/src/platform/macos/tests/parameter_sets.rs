//! Parameter sets: what Core Media takes, and padded frames cropped to their content.
use super::*;

/// Core Media takes every rewrite of `codec::sps`'s samples with its PPS
/// as a decoder's format, at the same dimensions as the encoder's own SPS:
/// what the Mac viewer builds its decoder from. The 4:4:4 sample is left
/// out, since its PPS is VideoToolbox's 4:2:0 one.
#[test]
fn core_media_takes_every_sps_rewrite() {
    use crate::codec::sps::{
        restrict_reorder,
        samples::{BUILT, hex, samples},
    };
    use objc2_core_media::{
        CMFormatDescription, CMVideoFormatDescriptionCreateFromH264ParameterSets,
        CMVideoFormatDescriptionGetDimensions,
    };

    let format = |sps: &[u8], pps: &[u8]| {
        let pointers = [NonNull::from(&sps[0]), NonNull::from(&pps[0])];
        let sizes = [sps.len(), pps.len()];
        let mut out: *const CMFormatDescription = std::ptr::null();
        // SAFETY: two parameter sets the arrays point to and size, which
        // outlive the call, and an out pointer to a local.
        let status = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                None,
                2,
                NonNull::from(&pointers[0]),
                NonNull::from(&sizes[0]),
                4,
                NonNull::from(&mut out),
            )
        };
        assert_eq!(status, 0);
        // SAFETY: a Create-rule result.
        let description = unsafe { CFRetained::from_raw(NonNull::new(out.cast_mut()).unwrap()) };
        // SAFETY: a video format description.
        let dimensions = unsafe { CMVideoFormatDescriptionGetDimensions(&description) };
        (dimensions.width, dimensions.height)
    };
    let mut rewrites = 0;
    for sample in samples().filter(|sample| sample.name != BUILT[2].name) {
        let (sps, pps) = (hex(sample.sps), hex(sample.pps));
        let (_, rewritten) = restrict_reorder(&sps);
        let Some(rewritten) = rewritten else {
            continue;
        };
        assert_eq!(
            format(&rewritten, &pps),
            format(&sps, &pps),
            "{}",
            sample.name
        );
        rewrites += 1;
    }
    assert_eq!(rewrites, 7);
}

/// A Core Media format of `codec` from `sets`, parameter sets with their
/// NAL headers (H.265's VPS, SPS and PPS), as the Mac viewer builds its
/// decoder's; the status Core Media refuses them with otherwise.
fn parameter_set_format(
    codec: VideoCodec,
    sets: &[&[u8]],
) -> std::result::Result<CFRetained<objc2_core_media::CMFormatDescription>, i32> {
    use objc2_core_media::{
        CMFormatDescription, CMVideoFormatDescriptionCreateFromH264ParameterSets,
        CMVideoFormatDescriptionCreateFromHEVCParameterSets,
    };
    let pointers: Vec<NonNull<u8>> = sets.iter().map(|set| NonNull::from(&set[0])).collect();
    let sizes: Vec<usize> = sets.iter().map(|set| set.len()).collect();
    let mut out: *const CMFormatDescription = std::ptr::null();
    // SAFETY: parameter sets the arrays point to and size, which outlive the
    // call, and an out pointer to a local.
    let status = unsafe {
        match codec {
            VideoCodec::H265 => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                None,
                sets.len(),
                NonNull::from(&pointers[0]),
                NonNull::from(&sizes[0]),
                4,
                None,
                NonNull::from(&mut out),
            ),
            VideoCodec::H264 | VideoCodec::Jpeg => {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    sets.len(),
                    NonNull::from(&pointers[0]),
                    NonNull::from(&sizes[0]),
                    4,
                    NonNull::from(&mut out),
                )
            }
        }
    };
    if status != 0 {
        return Err(status);
    }
    // SAFETY: a Create-rule result.
    Ok(unsafe { CFRetained::from_raw(NonNull::new(out.cast_mut()).unwrap()) })
}

/// The size a format says its pictures are.
fn dimensions(format: &objc2_core_media::CMFormatDescription) -> (u32, u32) {
    // SAFETY: a video format description.
    let dimensions = unsafe { objc2_core_media::CMVideoFormatDescriptionGetDimensions(format) };
    (dimensions.width as u32, dimensions.height as u32)
}

/// The NAL units of `unit`, Annex B behind four-byte start codes as the
/// encoder writes it.
fn nal_units(unit: &[u8]) -> Vec<&[u8]> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let mut rest = unit.strip_prefix(&START[..]).unwrap();
    let mut units = Vec::new();
    while let Some(at) = rest.windows(4).position(|code| code == START) {
        units.push(&rest[..at]);
        rest = &rest[at + 4..];
    }
    units.push(rest);
    units
}

/// Whether `nal`, a NAL unit of `codec`, is a parameter set a format takes:
/// H.264's SPS and PPS, H.265's VPS, SPS and PPS.
fn parameter_set(codec: VideoCodec, nal: &[u8]) -> bool {
    match codec {
        VideoCodec::H265 => matches!((nal[0] >> 1) & 0x3f, 32..=34),
        VideoCodec::H264 | VideoCodec::Jpeg => matches!(nal[0] & 0x1f, 7 | 8),
    }
}

/// Core Media reads each of `codec::sps`'s padded samples at the size
/// VideoToolbox coded, and its sets with the SPS cropped (`crop_sets`) at
/// the content's: what the Mac viewer builds its decoder from, and what
/// every decoder shows.
#[test]
fn core_media_shows_a_cropped_sps_at_its_content_size() {
    use crate::codec::sps::{
        crop_sets,
        samples::{PADDED, padded_sets},
    };
    for sample in &PADDED {
        let sets = padded_sets(sample);
        let sets: Vec<&[u8]> = sets.iter().map(Vec::as_slice).collect();
        let cropped = crop_sets(sample.codec, &sets, sample.content).unwrap();
        let cropped: Vec<&[u8]> = cropped.iter().map(Vec::as_slice).collect();
        for (sets, size) in [(&sets, sample.coded), (&cropped, sample.content)] {
            let format = parameter_set_format(sample.codec, sets)
                .unwrap_or_else(|status| panic!("{}: status {status}", sample.name));
            assert_eq!(dimensions(&format), size, "{}", sample.name);
        }
    }
}

/// A padded frame's stream draws the display into its content, the top
/// left of a picture of the coded size; a frame of its own size is filled
/// whole, as before, with no destination set.
#[test]
fn a_padded_capture_draws_into_the_top_left() {
    if !super::super::capture::available() {
        return;
    }
    assert!(super::super::capture::places());
    let padded = super::super::capture::configuration(Frame::padded(3024, 1964), true);
    let exact = super::super::capture::configuration(Frame::exact(2560, 1440), true);
    // SAFETY: the configurations are ours, read only.
    unsafe {
        assert_eq!(
            (padded.config.width(), padded.config.height()),
            (3024, 1968)
        );
        let rect = padded.config.destinationRect();
        assert_eq!(
            (
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height
            ),
            (0.0, 0.0, 3024.0, 1964.0)
        );
        assert_eq!((exact.config.width(), exact.config.height()), (2560, 1440));
        let rect = exact.config.destinationRect();
        assert_eq!((rect.size.width, rect.size.height), (0.0, 0.0));
    }
}

/// `picture`, NV12 of a padded frame: mid grey content with a white last
/// row and last column, black to the right of it and below, grey chroma.
fn mark(picture: &CVPixelBuffer, content: (usize, usize)) {
    let (width, height) = content;
    // SAFETY: locked around the writes.
    assert_eq!(
        unsafe { CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags(0)) },
        0
    );
    for plane in 0..2 {
        let stride = CVPixelBufferGetBytesPerRowOfPlane(picture, plane);
        let rows = CVPixelBufferGetHeightOfPlane(picture, plane);
        let base = CVPixelBufferGetBaseAddressOfPlane(picture, plane).cast::<u8>();
        // SAFETY: the locked plane's rows, `stride` bytes each.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, stride * rows) };
        for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
            if plane == 1 {
                row.fill(128);
                continue;
            }
            row.fill(16);
            if y < height {
                let level = if y + 1 == height { 235 } else { 128 };
                row[..width].fill(level);
                row[width - 1] = 235;
            }
        }
    }
    // SAFETY: locked above.
    unsafe { CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags(0)) };
}

/// `unit`, an Annex B keyframe of `codec` with its parameter sets in front,
/// decoded by VideoToolbox's decoder into NV12 at the size its format says,
/// as the Mac viewer decodes, from a format built from those sets.
fn decode(codec: VideoCodec, unit: &[u8]) -> CFRetained<CVPixelBuffer> {
    use objc2_core_media::{
        CMBlockBuffer, CMSampleBuffer, CMTime, kCMBlockBufferAssureMemoryNowFlag,
    };
    use objc2_core_video::{CVImageBuffer, kCVPixelBufferPixelFormatTypeKey};
    use objc2_video_toolbox::{
        VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
        VTDecompressionSession,
    };
    use std::{ffi::c_void, sync::Mutex};

    type Slot = Mutex<Option<CFRetained<CVPixelBuffer>>>;
    /// The decoder's callback: the picture into the slot `refcon` is.
    unsafe extern "C-unwind" fn decoded(
        refcon: *mut c_void,
        _: *mut c_void,
        status: i32,
        _: VTDecodeInfoFlags,
        image: *mut CVImageBuffer,
        _: CMTime,
        _: CMTime,
    ) {
        // SAFETY: the slot `decode` passed, alive through the decode.
        let slot = unsafe { &*refcon.cast::<Slot>() };
        if let Some(image) = NonNull::new(image).filter(|_| status == 0) {
            // SAFETY: the decoder's picture, valid during the call.
            *slot.lock().unwrap() = Some(unsafe { CFRetained::retain(image) });
        }
    }

    let nals = nal_units(unit);
    let sets: Vec<&[u8]> = nals
        .iter()
        .copied()
        .filter(|nal| parameter_set(codec, nal))
        .collect();
    let format = parameter_set_format(codec, &sets).unwrap();
    let mut data = Vec::new();
    for nal in nals.iter().filter(|nal| !parameter_set(codec, nal)) {
        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        data.extend_from_slice(nal);
    }
    let mut block = std::ptr::null_mut();
    // SAFETY: a block of `data.len()` bytes the call allocates now, and an
    // out pointer to a local.
    let status = unsafe {
        CMBlockBuffer::create_with_memory_block(
            None,
            std::ptr::null_mut(),
            data.len(),
            None,
            std::ptr::null(),
            0,
            data.len(),
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    let block = unsafe { CFRetained::from_raw(NonNull::new(block).unwrap()) };
    // SAFETY: `data` fills the block it was made for.
    let status = unsafe {
        CMBlockBuffer::replace_data_bytes(
            NonNull::new(data.as_mut_ptr().cast()).unwrap(),
            &block,
            0,
            data.len(),
        )
    };
    assert_eq!(status, 0);
    let mut sample = std::ptr::null_mut();
    let size = data.len();
    // SAFETY: one untimed sample of the block's bytes, in `format`.
    let status = unsafe {
        CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(&format),
            1,
            0,
            std::ptr::null(),
            1,
            &size,
            NonNull::from(&mut sample),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    let sample = unsafe { CFRetained::from_raw(NonNull::new(sample).unwrap()) };
    let nv12 = cf::number(i64::from(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange));
    // SAFETY: a static key.
    let attributes = cf::dictionary(&[(unsafe { kCVPixelBufferPixelFormatTypeKey }, &nv12)]);
    let slot: Slot = Mutex::new(None);
    let record = VTDecompressionOutputCallbackRecord {
        decompressionOutputCallback: Some(decoded),
        decompressionOutputRefCon: std::ptr::from_ref(&slot).cast_mut().cast(),
    };
    let mut session = std::ptr::null_mut();
    // SAFETY: the format and attributes outlive the call, the record names
    // a callback and the slot, which outlives the session, and an out
    // pointer to a local.
    let status = unsafe {
        VTDecompressionSession::create(
            None,
            &format,
            None,
            Some(&attributes),
            &record,
            NonNull::from(&mut session),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: a Create-rule result.
    let session = unsafe { CFRetained::from_raw(NonNull::new(session).unwrap()) };
    let mut info = VTDecodeInfoFlags(0);
    // SAFETY: a synchronous decode of the sample, its flags out to a local;
    // the session is invalidated before the slot goes.
    unsafe {
        assert_eq!(
            session.decode_frame(
                &sample,
                VTDecodeFrameFlags(0),
                std::ptr::null_mut(),
                &mut info
            ),
            0
        );
        assert_eq!(session.wait_for_asynchronous_frames(), 0);
        session.invalidate();
    }
    slot.into_inner()
        .unwrap()
        .expect("the decoder output the keyframe")
}

/// A padded frame decodes to its content alone, as every viewer's decoder
/// shows it: a 13-inch MacBook Air's 2940x1912, coded at 2944x1920 with
/// black to its right and below, grey with a white last row and column,
/// encoded by a padded session and decoded by VideoToolbox from the
/// parameter sets in front of the keyframe, comes out 2940x1912 with the
/// white row and column at its edges. H.265 runs where this Mac encodes
/// it.
#[test]
fn a_padded_frame_decodes_to_its_content() {
    let frame = Frame::padded(2940, 1912);
    assert_eq!(frame.coded, (2944, 1920));
    let content = (2940usize, 1912usize);
    let picture = surface(2944, 1920);
    mark(&picture, content);
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    for codec in [VideoCodec::H264, VideoCodec::H265] {
        if !super::super::encoder::encodes(codec) {
            report(format_args!(
                "{}: no {codec:?} encoder on this Mac",
                module_path!()
            ));
            continue;
        }
        let mut encoder = Encoder::new(codec, frame, 30, 20_000_000, &Waker(wake.clone())).unwrap();
        let unit = keyframe(&mut encoder, &picture, &waiter);
        assert_eq!((unit.format.width, unit.format.height), frame.content);
        let decoded = decode(codec, &unit.bytes);
        assert_eq!(
            (
                CVPixelBufferGetWidth(&decoded),
                CVPixelBufferGetHeight(&decoded)
            ),
            content,
            "{codec:?}"
        );
        // SAFETY: locked around the reads.
        assert_eq!(
            unsafe { CVPixelBufferLockBaseAddress(&decoded, CVPixelBufferLockFlags::ReadOnly) },
            0
        );
        let stride = CVPixelBufferGetBytesPerRowOfPlane(&decoded, 0);
        let base = CVPixelBufferGetBaseAddressOfPlane(&decoded, 0).cast::<u8>();
        // SAFETY: the locked luma plane's `content.1` rows, `stride` bytes
        // each.
        let luma = unsafe { std::slice::from_raw_parts(base, stride * content.1) };
        let row = |y: usize| &luma[y * stride..y * stride + content.0 - 1];
        let column = |x: usize| (0..content.1 - 1).map(move |y| luma[y * stride + x]);
        let mean = |values: &mut dyn Iterator<Item = u8>| {
            let (sum, count) = values.fold((0u64, 0u64), |(sum, count), value| {
                (sum + u64::from(value), count + 1)
            });
            sum / count
        };
        let (last_row, row_above) = (
            mean(&mut row(content.1 - 1).iter().copied()),
            mean(&mut row(content.1 - 2).iter().copied()),
        );
        let (last_column, column_before) = (
            mean(&mut column(content.0 - 1)),
            mean(&mut column(content.0 - 2)),
        );
        // SAFETY: locked above.
        unsafe { CVPixelBufferUnlockBaseAddress(&decoded, CVPixelBufferLockFlags::ReadOnly) };
        assert!(
            last_row >= 200 && last_column >= 200,
            "{codec:?}: last row {last_row}, last column {last_column}"
        );
        assert!(
            (100..=160).contains(&row_above) && (100..=160).contains(&column_before),
            "{codec:?}: row above {row_above}, column before {column_before}"
        );
    }
}

/// A padded session reads its SPS's crop at its first keyframe and not for
/// the units after it, which carry no parameter sets; a later keyframe
/// reads it again only for a format VideoToolbox made anew (which this
/// test reports): never more crops than formats.
#[test]
fn a_padded_session_crops_its_parameter_sets_once_per_format() {
    use super::super::encoder::CropReads;
    let once = CropReads {
        crops: 1,
        formats: 1,
    };
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let frame = Frame::padded(640, 360);
    let picture = surface(640, 368);
    mark(&picture, (640, 360));
    let mut encoder =
        Encoder::new(VideoCodec::H264, frame, 30, 2_000_000, &Waker(wake.clone())).unwrap();
    keyframe(&mut encoder, &picture, &waiter);
    assert_eq!(encoder.crop_reads(), once);
    for _ in 0..3 {
        encoder.encode(&picture, false, Unit::Repeat).unwrap();
        // Out, kept or not, and drained.
        wait_for(&waiter, Duration::from_secs(3), || {
            while let Some(unit) = encoder.drain().unwrap() {
                assert!(
                    unit.format.keyframe
                        || !nal_units(&unit.bytes)
                            .into_iter()
                            .any(|nal| parameter_set(VideoCodec::H264, nal)),
                    "a P-frame carried parameter sets"
                );
            }
            encoder.pending() == 0
        });
    }
    assert_eq!(encoder.crop_reads(), once);
    keyframe(&mut encoder, &picture, &waiter);
    let reads = encoder.crop_reads();
    assert_eq!(
        reads.crops, reads.formats,
        "cropped again for a kept format"
    );
    assert!((1..=2).contains(&reads.formats), "{reads:?}");
    report(format_args!(
        "{}: a second keyframe came with {} format",
        module_path!(),
        if reads.formats == 1 {
            "the same"
        } else {
            "a new"
        }
    ));
}

/// What a padded session sends a viewer is what a session at the content's
/// own size sent before: VideoToolbox's own parameter sets at that size,
/// byte for byte, the crop at the right and at the bottom with every other
/// bit, for a size padded at the bottom (1920x1080), at the right (a
/// 14-inch MacBook Pro's 3024x1964 fitted to 1440p, 2216x1440) and at both
/// (a 13-inch MacBook Air's 2940x1912), in each configuration a session
/// takes: H.264 with low-latency rate control and without, and H.265 with
/// it, where this Mac makes them. A session that says it encodes in
/// software (a virtual Mac's H.264 may, as on a CI runner) is reported and
/// not compared: `codec::sps`'s tests pin the crop whatever wrote the SPS,
/// and these bytes are the hardware encoder's.
#[test]
fn a_padded_session_sends_the_parameter_sets_of_its_content_size() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    for (width, height) in [(1920, 1080), (2216, 1440), (2940, 1912)] {
        let content = (width as usize, height as usize);
        let (exact, padded) = (Frame::exact(width, height), Frame::padded(width, height));
        let exact_picture = surface(content.0, content.1);
        mark(&exact_picture, content);
        let padded_picture = surface(padded.coded.0 as usize, padded.coded.1 as usize);
        mark(&padded_picture, content);
        for (codec, low_latency) in [
            (VideoCodec::H264, true),
            (VideoCodec::H264, false),
            (VideoCodec::H265, true),
        ] {
            if !super::super::encoder::encodes(codec) {
                continue;
            }
            let label = format!("{codec:?} low latency {low_latency} at {width}x{height}");
            let built = |frame: Frame| {
                Encoder::with_low_latency(
                    codec,
                    frame,
                    30,
                    8_000_000,
                    &Waker(wake.clone()),
                    low_latency,
                )
            };
            let sets = |mut encoder: Encoder, picture: &CVPixelBuffer| {
                let unit = keyframe(&mut encoder, picture, &waiter);
                nal_units(&unit.bytes)
                    .into_iter()
                    .filter(|nal| parameter_set(codec, nal))
                    .map(<[u8]>::to_vec)
                    .collect::<Vec<_>>()
            };
            // A session `Encoder::new` would not make here, such as one
            // with low-latency rate control where it is refused.
            let own = match built(exact) {
                Ok(encoder) if encoder.software() => {
                    report(format_args!("{label}: a software encoder, not compared"));
                    continue;
                }
                Ok(encoder) => sets(encoder, &exact_picture),
                Err(failure) => {
                    report(format_args!("{label}: refused, {failure}"));
                    continue;
                }
            };
            let cropped = sets(built(padded).unwrap(), &padded_picture);
            assert!(!own.is_empty(), "{label}");
            assert_eq!(cropped, own, "{label}");
        }
    }
}

/// A padded session whose SPS will not crop to its content fails as a
/// capture, not as its codec, so that thread C retries it instead of
/// turning H.265 off, and turns padding off for the process, so that the
/// retry codes the content's own size.
#[test]
fn an_sps_that_will_not_crop_fails_the_capture_and_turns_padding_off() {
    use crate::{FailureKind, failure_kind};
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    // An odd number of rows to crop, which no 4:2:0 SPS can say.
    let frame = Frame {
        coded: (640, 368),
        content: (640, 361),
    };
    let codec = if super::super::encoder::encodes(VideoCodec::H265) {
        VideoCodec::H265
    } else {
        VideoCodec::H264
    };
    let picture = surface(640, 368);
    mark(&picture, (640, 361));
    let mut encoder = Encoder::new(codec, frame, 30, 2_000_000, &Waker(wake.clone())).unwrap();
    let failure = 'failed: {
        for _ in 0..4 {
            encoder.encode(&picture, true, Unit::Fresh).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let idle = encoder.pending() == 0;
                match encoder.drain() {
                    Err(failure) => break 'failed failure,
                    Ok(Some(_)) => panic!("{codec:?}: a unit went out uncropped"),
                    Ok(None) if idle => break,
                    Ok(None) => {
                        assert!(Instant::now() < deadline, "no output for the keyframe");
                        waiter
                            .wait(deadline.min(Instant::now() + Duration::from_millis(10)))
                            .unwrap();
                    }
                }
            }
        }
        panic!("{codec:?}: no keyframe in four submits");
    };
    assert_eq!(
        failure_kind(&failure),
        Some(FailureKind::CaptureFailed),
        "{codec:?}: {failure}"
    );
    assert!(!super::super::encoder::pads());
}

/// The parameter sets VideoToolbox writes in front of a keyframe at the
/// coded sizes a Mac host pads 1920x1080, 3024x1964 and 3340x2160 to, in
/// the three configurations a session takes: H.264 with low-latency rate
/// control (Constrained High asked for), H.264 without it (High), and H.265
/// with it (Main). `codec::sps`'s `PADDED` samples are this output, from
/// the M6 Mac of docs/benchmarks/2026-11-24-mac-vt-padded-capture:
/// `cargo test -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// video_toolbox_parameter_sets`.
#[test]
#[ignore = "a recording: prints the parameter sets codec::sps's padded samples are"]
fn video_toolbox_parameter_sets() {
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    for (codec, low_latency) in [
        (VideoCodec::H264, true),
        (VideoCodec::H264, false),
        (VideoCodec::H265, true),
    ] {
        for (width, height) in [(1920, 1088), (3024, 1968), (3344, 2160)] {
            let label = format!("codec={codec:?} low_latency={low_latency} size={width}x{height}");
            let built = Encoder::with_low_latency(
                codec,
                Frame::exact(width, height),
                60,
                20_000_000,
                &Waker(wake.clone()),
                low_latency,
            );
            let mut encoder = match built {
                Ok(encoder) => encoder,
                Err(failure) => {
                    report(format_args!("{label} refused: {failure}"));
                    continue;
                }
            };
            let picture = surface(width as usize, height as usize);
            paint(&picture, 0);
            let unit = keyframe(&mut encoder, &picture, &waiter);
            let sets: Vec<String> = nal_units(&unit.bytes)
                .into_iter()
                .filter(|nal| parameter_set(codec, nal))
                .map(hex)
                .collect();
            report(format_args!("{label} sets={}", sets.join(" ")));
        }
    }
}
