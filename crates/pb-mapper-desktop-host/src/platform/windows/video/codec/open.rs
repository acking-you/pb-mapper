//! Opening the adapter's hardware encoder: the first activation that takes
//! the pipeline's media types, its rate control and GOP, High or Baseline,
//! and what it reads back.
use super::*;

pub(crate) fn attributes() -> Result<IMFAttributes> {
    let mut attributes = None;
    unsafe {
        MFCreateAttributes(&mut attributes, 4).map_err(error)?;
    }
    attributes.ok_or_else(|| error("missing media attributes"))
}

pub(crate) fn media_type(
    subtype: &GUID,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<IMFMediaType> {
    let media_type = unsafe { MFCreateMediaType().map_err(error)? };
    unsafe {
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(error)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(error)?;
        media_type
            .SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(width) << 32) | u64::from(height),
            )
            .map_err(error)?;
        media_type
            .SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)
            .map_err(error)?;
        media_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
            .map_err(error)?;
        media_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(error)?;
        media_type
            .SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)
            .map_err(error)?;
        media_type
            .SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)
            .map_err(error)?;
        media_type
            .SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
            .map_err(error)?;
    }
    Ok(media_type)
}

pub(super) fn subtype(kind: VideoCodec) -> GUID {
    match kind {
        VideoCodec::H265 => MFVideoFormat_HEVC,
        VideoCodec::H264 | VideoCodec::Jpeg => MFVideoFormat_H264,
    }
}

pub(super) fn activation_name(activation: &IMFActivate) -> String {
    let mut raw = PWSTR::null();
    let mut len = 0;
    if unsafe { activation.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut raw, &mut len) }
        .is_err()
    {
        return "hardware encoder".into();
    }
    let name = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(raw.0, len as usize)) };
    unsafe {
        CoTaskMemFree(Some(raw.0.cast()));
    }
    name
}

impl Codec {
    /// The first hardware encoder of `settings.kind` on `device`'s adapter
    /// that takes this pipeline's settings. There is no software fallback.
    /// Given a `waker`, an encoder that can be shut down wakes it with its
    /// events (`Codec::pushes`).
    pub(crate) fn new(
        device: &ID3D11Device,
        manager: &IMFDXGIDeviceManager,
        settings: EncoderSettings,
        waker: Option<&Waker>,
    ) -> Result<Self> {
        let kind = settings.kind;
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype(kind),
        };
        let attrs = attributes()?;
        let dxgi: IDXGIDevice = device.cast().map_err(error)?;
        let adapter = unsafe { dxgi.GetAdapter().map_err(error)?.GetDesc().map_err(error)? };
        let luid = luid_value(adapter.AdapterLuid);
        unsafe {
            attrs
                .SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid.to_le_bytes())
                .map_err(error)?;
        }
        let mut raw = std::ptr::null_mut();
        let mut count = 0;
        unsafe {
            MFTEnum2(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &attrs,
                &mut raw,
                &mut count,
            )
            .map_err(error)?;
        }
        let candidates = if raw.is_null() {
            vec![]
        } else {
            let array = unsafe { std::slice::from_raw_parts_mut(raw, count as usize) };
            let candidates = array
                .iter_mut()
                .filter_map(Option::take)
                .collect::<Vec<_>>();
            unsafe {
                CoTaskMemFree(Some(raw.cast()));
            }
            candidates
        };
        let mut failures = vec![];
        for activation in candidates {
            let name = activation_name(&activation);
            let mut activated = Self::activate(&activation, name.clone(), manager, settings, waker);
            if let Err(Refused {
                failure,
                in_high: true,
            }) = &activated
            {
                // High is off for the process, as a reordered output turns
                // it off, and this encoder is activated again, a new
                // instance once the last is shut down, in Baseline.
                turn_high_off(&H264_HIGH_FAILED, &name, failure);
                failures.push(format!("{name} in High: {failure}"));
                // SAFETY: a COM call on an activation this loop holds;
                // the encoder it made was shut down as it dropped.
                unsafe {
                    let _ = activation.ShutdownObject();
                }
                activated = Self::activate(&activation, name.clone(), manager, settings, waker);
            }
            match activated {
                Ok(mut codec) => {
                    codec.opened.vendor = adapter.VendorId;
                    return Ok(codec);
                }
                Err(Refused { failure, .. }) => {
                    unsafe {
                        let _ = activation.ShutdownObject();
                    }
                    failures.push(format!("{name}: {failure}"));
                }
            }
        }
        Err(error(format!(
            "No compatible hardware {} encoder on the capture GPU{}",
            codec_name(kind),
            if failures.is_empty() {
                String::new()
            } else {
                format!(": {}", failures.join("; "))
            }
        )))
    }

    pub(super) fn activate(
        activation: &IMFActivate,
        name: String,
        manager: &IMFDXGIDeviceManager,
        settings: EncoderSettings,
        waker: Option<&Waker>,
    ) -> std::result::Result<Self, Refused> {
        let EncoderSettings {
            kind,
            width,
            height,
            fps,
            bitrate,
            options:
                EncoderOptions {
                    h264_profile,
                    quality_vs_speed,
                    display_remoting,
                    // The device's and process's, which `Encoder` holds.
                    gpu_priority: _,
                    // The video processor's, which `Converter` takes.
                    vp_usage: _,
                    // Whether a watcher is asked for, which `Codec::new`
                    // is told.
                    poll_events: _,
                    // The duplication's, which `Encoder` makes.
                    sdr_duplication: _,
                    // When the last picture is submitted again, which
                    // `Encoder` decides.
                    refinement: _,
                },
        } = settings;
        let transform: IMFTransform = unsafe {
            activation
                .ActivateObject()
                .map_err(|e| error(format!("activate: {e}")))?
        };
        let attrs = unsafe { transform.GetAttributes().map_err(error)? };
        unsafe {
            attrs
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(error)?;
            attrs.SetUINT32(&MF_LOW_LATENCY, 1).map_err(error)?;
            if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err(error("hardware encoder does not accept D3D11 surfaces").into());
            }
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(|e| error(format!("D3D11 manager: {e}")))?;
        }
        let events = transform.cast().map_err(error)?;
        let api = transform.cast().map_err(error)?;
        let mut codec = Self {
            kind,
            transform,
            events,
            counts: Arc::new(Events::new()),
            watcher: None,
            announced: 0,
            collected: 0,
            pickup: None,
            api,
            name,
            input_id: 0,
            output_id: 0,
            parameter_sets: ParameterSets::new(kind),
            nal_units: Vec::new(),
            gop: 0,
            high: false,
            opened: EncoderOpened::default(),
        };
        let mut input_ids = [0];
        let mut output_ids = [0];
        if unsafe {
            codec
                .transform
                .GetStreamIDs(&mut input_ids, &mut output_ids)
        }
        .is_ok()
        {
            codec.input_id = input_ids[0];
            codec.output_id = output_ids[0];
        }
        codec.property(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true))?;
        // B-frames would reorder output. H.264's Baseline profile forbids them
        // even on drivers that reject this optional property. H.265's Main
        // profile and H.264's High allow them: an encoder that implements the
        // property must turn them off and read back 0, or it is not used for
        // H.265 and builds H.264 in Baseline. One that does not (NVIDIA's HEVC
        // MFT answers E_NOTIMPL) has only the low-latency mode, which is
        // required above, and every output's check against reordering in
        // `collect`.
        let b_frames = codec.b_frames();
        if kind == VideoCodec::H265 && b_frames == BFrames::On {
            return Err(error("B-frames could not be turned off").into());
        }
        let _ = codec.property(
            &CODECAPI_AVEncCommonRateControlMode,
            &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
        );
        let _ = codec.property(
            &CODECAPI_AVEncCommonQualityVsSpeed,
            &VARIANT::from(quality_vs_speed),
        );
        if display_remoting {
            let _ = codec.property(
                &CODECAPI_AVScenarioInfo,
                &VARIANT::from(eAVScenarioInfo_DisplayRemoting.0 as u32),
            );
        }
        // Before the media types: once streaming starts, the NVIDIA MFT still
        // accepts a GOP SetValue but keeps its default of one IDR per fps frames.
        codec.gop = codec.set_infinite_gop();
        let profiles: Vec<i32> = match kind {
            VideoCodec::H265 => vec![eAVEncH265VProfile_Main_420_8.0],
            VideoCodec::H264 | VideoCodec::Jpeg => pick_h264_profile(
                h264_profile,
                H264_HIGH_FAILED.load(Ordering::Acquire),
                b_frames,
            )
            .iter()
            .map(|profile| profile.0)
            .collect(),
        };
        // The first profile whose output type, and then the NV12 input type,
        // the encoder takes. CABAC, which a High profile has and Baseline
        // does not, is asked for before a High type and taken back before
        // Baseline follows one.
        let input = media_type(&MFVideoFormat_NV12, width, height, fps)?;
        let mut cabac = false;
        let mut refused = None;
        let mut profile = None;
        for candidate in profiles {
            let high = kind == VideoCodec::H264 && candidate != eAVEncH264VProfile_Base.0;
            if high || cabac {
                let _ = codec.property(&CODECAPI_AVEncH264CABACEnable, &VARIANT::from(high));
                cabac = high;
            }
            let output = media_type(&subtype(kind), width, height, fps)?;
            unsafe {
                output
                    .SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
                    .map_err(error)?;
                output
                    .SetUINT32(&MF_MT_MPEG2_PROFILE, candidate as u32)
                    .map_err(error)?;
            }
            // SAFETY: COM calls on interfaces this codec holds; a refused
            // type sets nothing, and the next output type replaces one the
            // input type was refused with.
            let set = unsafe {
                codec
                    .transform
                    .SetOutputType(codec.output_id, &output, 0)
                    .map_err(|e| error(format!("output media type: {e}")))
                    .and_then(|()| {
                        codec
                            .transform
                            .SetInputType(codec.input_id, &input, 0)
                            .map_err(|e| error(format!("input media type: {e}")))
                    })
            };
            match set {
                Ok(()) => {
                    profile = Some(candidate);
                    codec.high = high;
                    break;
                }
                Err(failure) => refused = Some(failure),
            }
        }
        let Some(profile) = profile else {
            return Err(refused
                .unwrap_or_else(|| error("no output profile to try"))
                .into());
        };
        if let Err(failure) = codec.start(b_frames) {
            return Err(Refused {
                failure,
                in_high: codec.high,
            });
        }
        codec.opened = codec.read_back(profile, b_frames);
        // Its first input requests wait in its queue meanwhile. Only an
        // encoder that something waits on says how its events come: the
        // H.265 probe's, which nothing waits on, would read as polled.
        if let Some(waker) = waker {
            codec.watch(waker);
            tracing::debug!(
                target: "pb_mapper_desktop::session",
                event = "windows_encoder_events",
                encoder = %codec.name,
                pushed = codec.pushes(),
            );
        }
        Ok(codec)
    }
}
