//! Opening an encoder on a display: the duplication and its capture thread,
//! the video processor, and the Media Foundation encoder on the display's
//! adapter with its sample pool, sized and checked against the session's
//! limits.
use super::*;

/// The encoded size: the capture fitted inside these bounds, keeping its aspect
/// ratio and never upscaling (a session), or exactly this size.
#[derive(Clone, Copy)]
pub(super) enum OutputSize {
    Fit(u32, u32),
    Exact(u32, u32),
}

/// A DXGI device manager over `device`, which the encoder's own threads use.
pub(super) fn device_manager(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
) -> Result<IMFDXGIDeviceManager> {
    let protection: ID3D11Multithread = context.cast().map_err(error)?;
    unsafe {
        let _ = protection.SetMultithreadProtected(true);
    }
    let mut token = 0;
    let mut manager = None;
    unsafe {
        MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(error)?;
    }
    let manager = manager.ok_or_else(|| error("missing DXGI device manager"))?;
    unsafe {
        manager.ResetDevice(device, token).map_err(error)?;
    }
    Ok(manager)
}

impl Encoder {
    /// Scale on the D3D11 video processor before hardware encoding, to fit
    /// inside `max_width` × `max_height` without upscaling: a rotated
    /// display's picture is turned upright first, and a size one pixel over
    /// the even encoded size is cropped rather than scaled. The captured
    /// desktop stays on the GPU; no CPU readback. The capture thread wakes
    /// `waker` for each new picture it converts, and the encoder's events
    /// wake it where they can (`Statistics::events_pushed`, `drain_poll`;
    /// not with `EncoderOptions::poll_events`). A session takes the
    /// default `options`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the public constructor video_bench and the backend call; each is a plain value"
    )]
    pub fn new_with_size(
        display: &Display,
        codec: VideoCodec,
        fps: u32,
        bitrate: u32,
        max_width: u32,
        max_height: u32,
        waker: &Waker,
        options: EncoderOptions,
    ) -> Result<Self> {
        Self::build(
            display,
            codec,
            fps,
            bitrate,
            OutputSize::Fit(max_width, max_height),
            waker,
            options,
        )
    }

    /// Encode exactly `width` × `height` (rounded down to even), upscaling a
    /// smaller display: `video_bench` measures a resolution the display does
    /// not have. A session never upscales.
    #[expect(
        clippy::too_many_arguments,
        reason = "the public constructor video_bench calls; each is a plain value"
    )]
    pub fn new_exact(
        display: &Display,
        codec: VideoCodec,
        fps: u32,
        bitrate: u32,
        width: u32,
        height: u32,
        waker: &Waker,
        options: EncoderOptions,
    ) -> Result<Self> {
        Self::build(
            display,
            codec,
            fps,
            bitrate,
            OutputSize::Exact(width, height),
            waker,
            options,
        )
    }

    pub(super) fn build(
        display: &Display,
        kind: VideoCodec,
        fps: u32,
        bitrate: u32,
        size: OutputSize,
        waker: &Waker,
        options: EncoderOptions,
    ) -> Result<Self> {
        if kind == VideoCodec::Jpeg {
            return Err(error("the hardware encoder encodes H.264 or H.265"));
        }
        if !(1..=120).contains(&fps)
            || !(ENCODER_BITRATE_MIN..=ENCODER_BITRATE_MAX).contains(&bitrate)
        {
            return Err(error("video rate outside supported bounds"));
        }
        if options.quality_vs_speed > 100 {
            return Err(error("quality against speed outside 0..=100"));
        }
        let (OutputSize::Fit(max_width, max_height) | OutputSize::Exact(max_width, max_height)) =
            size;
        if !(2..=MAX_SIZE.0).contains(&max_width) || !(2..=MAX_SIZE.1).contains(&max_height) {
            return Err(error("video size outside supported bounds"));
        }
        let runtime = Runtime::new()?;
        let monitor = Monitor::enumerate()
            .map_err(error)?
            .into_iter()
            .find(|m| m.as_raw_hmonitor() as usize as u32 == display.id)
            .ok_or_else(|| {
                std::io::Error::from(BackendError::new(
                    FailureKind::DisplayLost,
                    "selected GPU output disappeared",
                ))
            })?;
        // FP16 first, which DXGI hands out only for a desktop composed in
        // it (Windows HDR on), as it is composed; BGRA8 otherwise, as
        // before. BGRA8 only where asked, or once the tone map failed alike
        // in this process (`tonemap::wanted`): DXGI then converts an HDR
        // desktop itself.
        let mut fp16 = !options.sdr_duplication && tonemap::wanted();
        let formats: &[DxgiDuplicationFormat] = if fp16 {
            &[DxgiDuplicationFormat::Rgba16F, DxgiDuplicationFormat::Bgra8]
        } else {
            &[DxgiDuplicationFormat::Bgra8]
        };
        let mut capture = DxgiDuplicationApi::new_options(monitor, formats).map_err(error)?;
        let output = unsafe { capture.output().GetDesc() }.ok();
        // The duplication's mode is in the format it hands pictures out in:
        // FP16 for an HDR desktop.
        let hdr =
            fp16 && capture.duplication_desc().ModeDesc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        // The SDR white level its pictures are tone mapped at, read at each
        // build, so that a change of the setting reaches the next encoder;
        // an SDR desktop reads none.
        let white = output
            .as_ref()
            .filter(|_| hdr)
            .and_then(|output| tonemap::sdr_white(&output.DeviceName));
        if hdr && white.is_none() {
            // Windows tells no level (to a process outside the console
            // session, say): rather than the tone map guess it, the
            // duplication is made again in BGRA8 only, which DXGI converts
            // as before.
            capture = capture
                .recreate_options(&[DxgiDuplicationFormat::Bgra8])
                .map_err(error)?;
            fp16 = false;
        }
        let desc = capture.duplication_desc();
        let rotation = display_rotation(desc.Rotation)?;
        // A turned display's mode is read upright, the size of its output's
        // desktop rectangle, and its pictures as scanned out, that size
        // turned back, as WebRTC's Desktop Duplication capturer requires;
        // the rectangle also tells a mode given the other way round
        // (`Rotation::scanned_out`), and the first frame's texture is
        // checked against the result.
        let mode = (desc.ModeDesc.Width, desc.ModeDesc.Height);
        let desktop = output
            .as_ref()
            .map(|output| {
                let rect = output.DesktopCoordinates;
                let span = |from: i32, to: i32| u32::try_from(to.saturating_sub(from)).unwrap_or(0);
                (span(rect.left, rect.right), span(rect.top, rect.bottom))
            })
            // None read: the mode is taken upright.
            .unwrap_or_default();
        let input = rotation.scanned_out(mode, desktop);
        if input.0 < 2 || input.1 < 2 || input.0 > MAX_SIZE.0 || input.1 > MAX_SIZE.1 {
            return Err(error("unsupported GPU capture dimensions"));
        }
        let upright = rotation.upright(input);
        let (width, height) = match size {
            OutputSize::Fit(..) => scaled_size(upright.0, upright.1, max_width, max_height),
            OutputSize::Exact(..) => ((max_width & !1).max(2), (max_height & !1).max(2)),
        };
        let (device, context) = (capture.device().clone(), capture.device_context().clone());
        // The video processor before the encoder: a GPU that cannot turn a
        // rotated display's picture fails the capture here, as one failed
        // on any rotated display before, without opening an encoder each
        // time it is retried. Its vendor is the adapter's, which the
        // encoder reads again for `EncoderOpened::vendor`.
        let vendor = unsafe {
            capture
                .dxgi_device()
                .GetAdapter()
                .and_then(|adapter| adapter.GetDesc())
                .map_err(error)?
                .VendorId
        };
        let quality = vp_quality(
            options.vp_usage,
            vendor,
            downscales(upright, (width, height)),
        );
        let converter = Converter::new(
            &device,
            &context,
            input,
            (width, height),
            rotation,
            fps,
            quality,
        )?;
        let manager = device_manager(&device, &context)?;
        let settings = EncoderSettings {
            kind,
            width,
            height,
            fps,
            bitrate,
            options,
        };
        // Before the encoder starts, so that its first unit has it too.
        let gpu_priority = options.gpu_priority.then(|| GpuPriority::hold(&device));
        let codec = Codec::new(
            &device,
            &manager,
            settings,
            (!options.poll_events).then_some(waker),
        )
        .map_err(|failure| codec_error(kind, failure))?;
        let opened = codec.opened.clone();
        let refine = refines(options.refinement, vendor, &codec.name);
        tracing::info!(
            target: "pb_mapper_desktop::session",
            event = "desktop_video_encoder_opened",
            encoder = %codec.name,
            codec = codec_name(kind),
            vendor = format_args!("{:#06x}", opened.vendor),
            width,
            height,
            fps,
            gop = codec.gop,
            rate_control = ?opened.rate_control,
            quality_vs_speed = ?opened.quality_vs_speed,
            scenario = ?opened.scenario,
            b_frames = ?opened.b_frames,
            cabac = ?opened.cabac,
            profile = opened.profile,
            sps_profile = ?opened.sps_profile,
            sps_reorder = %opened
                .sps_reorder
                .map_or_else(|| "unknown".to_owned(), |reorder| reorder.to_string()),
            sps = %Hex(&opened.sps),
            gpu_priority = options.gpu_priority,
            rotation = degrees(rotation),
            mode = format_args!("{}x{}", mode.0, mode.1),
            captured = format_args!("{}x{}", input.0, input.1),
            cropped = crop_only(upright, (width, height)) && upright != (width, height),
            vp_quality = quality,
            duplication = if fp16 { "fp16,bgra8" } else { "bgra8" },
            hdr,
            sdr_white_nits = ?white.map(tonemap::SdrWhite::nits),
            refine,
        );
        let mut allocator = std::ptr::null_mut();
        unsafe {
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut allocator)
                .map_err(error)?;
        }
        let allocator = unsafe { IMFVideoSampleAllocatorEx::from_raw(allocator) };
        let attributes = attributes()?;
        unsafe {
            attributes
                .SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)
                .map_err(error)?;
            allocator.SetDirectXManager(&manager).map_err(error)?;
            allocator
                .InitializeSampleAllocatorEx(
                    SAMPLES.0,
                    SAMPLES.1,
                    &attributes,
                    &media_type(&MFVideoFormat_NV12, width, height, fps)?,
                )
                .map_err(error)?;
        }
        // Last, once the device's multithread protection is on: from here
        // on the capture thread queues work on its context too.
        let shared = Arc::new(Shared::new(&context)?);
        let source = DxgiSource::new(capture, converter, input, white, shared.clone());
        let capture = PresentWaiter::spawn("pb-mapper-dxgi-capture", source, waker.clone())?;
        let now = Instant::now();
        let stats = Statistics {
            gop: codec.gop,
            events_pushed: codec.pushes(),
            direct_capture: true,
            sdr_white_nits: white.map(tonemap::SdrWhite::nits),
            vp_quality: quality,
            refine,
            opened,
            ..Statistics::default()
        };
        Ok(Self {
            capture,
            shared,
            codec,
            device,
            context,
            last: None,
            source: None,
            allocator,
            _manager: manager,
            starved: false,
            repeated: false,
            presented: None,
            last_pts_us: None,
            pending: VecDeque::with_capacity(MAX_IN_FLIGHT),
            // Paced at the nominal rate until the caller sets its pace.
            repeats: Repeats::new(refine, bitrate, fps, fps),
            read_qp: false,
            last_output: None,
            width,
            height,
            fps,
            bitrate,
            created: now,
            last_submit: None,
            waiting: None,
            force_keyframe: true,
            wait_independent_output: true,
            stats,
            _gpu_priority: gpu_priority,
            runtime,
        })
    }
}
