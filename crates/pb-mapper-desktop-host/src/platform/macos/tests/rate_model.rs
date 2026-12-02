//! Measurements of how VideoToolbox budgets the bitrate (ignored by default).
use super::*;

/// VideoToolbox's rate model on this Mac, which `video_bench --pace`
/// measures for Media Foundation: does the encoder budget each frame as its
/// share of the bitrate at the nominal rate (`nominal`), or per second of
/// presentation time (`timestamp`)? Each codec runs at 1080p, 1440p and 4K,
/// with low-latency rate control and without, at a nominal 60 FPS and
/// 4 Mbit/s, paced as thread C paces at 60, 30, 15 and 5 FPS for `STEP`
/// each, on IOSurface pictures covered in fresh grain: a fine quantizer
/// spends a lot on it, a coarse one nothing, so the encoder's budget rather
/// than the content should set each step's bitrate. It prints each step's
/// pictures submitted and units out (an encoder may drop pictures to hold
/// its rate), its dwell, its bitrate once settled against both models, the
/// fit, and the largest unit after a `PAUSE` without pictures; each
/// encoder's `macos_encoder_opened` line says whether it took the data-rate
/// cap; and a summary line a case. A case that fits neither model within
/// 25% is a finding, not a failure: what it informs reads every case.
///
/// Minutes of one Mac's hardware: run it in release mode on a quiet
/// machine, one test at a time:
/// `cargo test --release -p pb-mapper-desktop-host --lib -- --ignored --nocapture
/// --test-threads=1 video_toolbox_rate_model`.
#[test]
#[ignore = "a measurement: about 2.5 minutes of H.264 encoding, in release mode"]
fn video_toolbox_rate_model_h264() {
    rate_model_sweeps(VideoCodec::H264);
}

/// `video_toolbox_rate_model_h264` for H.265, on the hardware encoder.
#[test]
#[ignore = "a measurement: about 2.5 minutes of H.265 encoding, in release mode"]
fn video_toolbox_rate_model_h265() {
    rate_model_sweeps(VideoCodec::H265);
}

/// The measurement's nominal rate and bitrate: `video_bench`'s defaults.
const NOMINAL_FPS: u32 = 60;

const BITRATE: u32 = 4_000_000;

const PACES: [u32; 4] = [60, 30, 15, 5];

/// How long each pace runs; its bitrate counts after `SETTLE`.
const STEP: Duration = Duration::from_secs(6);

const SETTLE: Duration = Duration::from_secs(2);

/// How long pictures stop after the sweep before three more come.
const PAUSE: Duration = Duration::from_secs(1);

const SIZES: [(u32, u32); 3] = [(1920, 1080), (2560, 1440), (3840, 2160)];

/// Every size, with low-latency rate control and without, then a summary.
fn rate_model_sweeps(codec: VideoCodec) {
    if !super::super::encoder::encodes(codec) {
        report(format_args!(
            "skipped: this Mac does not encode {codec:?} on hardware"
        ));
        return;
    }
    let mut cases = Vec::new();
    for (width, height) in SIZES {
        for low_latency in [true, false] {
            let fit = rate_model_sweep(codec, width, height, low_latency);
            cases.push((width, height, low_latency, fit));
        }
    }
    for (width, height, low_latency, fit) in cases {
        let (model, within) = fit
            .as_ref()
            .map_or(("refused", false), |fit| (fit.model(), fit.within));
        report(format_args!(
            "summary codec={codec:?} size={width}x{height} low_latency={low_latency} rate_model={model} within_25_percent={within}"
        ));
    }
}

/// One encoder's sweep and pause, or `None` where VideoToolbox refused it.
fn rate_model_sweep(codec: VideoCodec, width: u32, height: u32, low_latency: bool) -> Option<Fit> {
    report(format_args!(
        "case codec={codec:?} size={width}x{height} low_latency={low_latency} nominal_fps={NOMINAL_FPS} bitrate={BITRATE}"
    ));
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    // The encoder's own line, with whether it took the data-rate cap.
    let opened = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .finish();
    let built = tracing::subscriber::with_default(opened, || {
        Encoder::with_low_latency(
            codec,
            Frame::exact(width, height),
            NOMINAL_FPS,
            BITRATE,
            &Waker(wake.clone()),
            low_latency,
        )
    });
    let encoder = match built {
        Ok(encoder) => encoder,
        Err(failure) => {
            report(format_args!("refused: {failure}"));
            return None;
        }
    };
    let (width, height) = (width as usize, height as usize);
    let mut pacer = Pacer {
        encoder,
        waiter,
        ring: [(); RING].map(|()| surface(width, height)),
        frame: 0,
        skipped: 0,
        force: false,
    };
    let mut sweep = Vec::new();
    for pace in PACES {
        let start = Instant::now();
        pacer.run(Some(pace), start + SETTLE, |_| {});
        let (submitted, skipped) = (pacer.frame, pacer.skipped);
        let (mut bytes, mut keyframes, mut dwell) = (0u64, 0u32, Vec::new());
        pacer.run(Some(pace), start + STEP, |unit| {
            bytes += unit.bytes.len() as u64;
            keyframes += u32::from(unit.format.keyframe);
            dwell.push(unit.format.encode_us);
        });
        dwell.sort_unstable();
        let percentile = |share: f64| {
            let index = ((dwell.len() as f64 * share) as usize).min(dwell.len().saturating_sub(1));
            dwell.get(index).map_or(0.0, |us| f64::from(*us) / 1000.0)
        };
        report(format_args!(
            "pace={pace} submitted={} units={} keyframes={keyframes} skipped_ticks={} bits_per_unit={:.0} dwell_p50_ms={:.2} dwell_p95_ms={:.2}",
            pacer.frame - submitted,
            dwell.len(),
            pacer.skipped - skipped,
            bytes as f64 * 8.0 / dwell.len().max(1) as f64,
            percentile(0.5),
            percentile(0.95),
        ));
        sweep.push((pace, bytes as f64 * 8.0 / (STEP - SETTLE).as_secs_f64()));
    }
    let fit = Fit::new(BITRATE, NOMINAL_FPS, &sweep);
    for step in &fit.steps {
        report(format_args!(
            "pace={} produced_mbps={:.3} nominal_expected_mbps={:.3} nominal_ratio={:.3} timestamp_ratio={:.3}",
            step.pace,
            step.produced_bps / 1e6,
            step.nominal_bps / 1e6,
            step.nominal,
            step.timestamp,
        ));
    }
    report(format_args!(
        "rate_model={} within_25_percent={}",
        fit.model(),
        fit.within
    ));
    // A timestamp encoder may spend a pause's budget on the picture after it,
    // which DataRateLimits bounds only over its second.
    pacer.run(None, Instant::now() + PAUSE, |_| {});
    let mut largest = 0;
    let mut after_pause = |unit: &crate::EncodedFrame| {
        if !unit.format.keyframe {
            largest = largest.max(unit.bytes.len());
        }
    };
    let resumed = Instant::now();
    pacer.run(
        Some(NOMINAL_FPS),
        resumed + Duration::from_millis(40),
        &mut after_pause,
    );
    pacer.run(None, resumed + Duration::from_millis(500), &mut after_pause);
    let budget = BITRATE / NOMINAL_FPS;
    report(format_args!(
        "after_pause largest_unit_bits={} frame_budget_bits={budget} ratio={:.2}",
        largest * 8,
        (largest * 8) as f64 / f64::from(budget),
    ));
    Some(fit)
}

/// `video_toolbox_rate_model_h264` with the bitrate following the pace, as
/// a session's QoS sets it under each rate model: each codec at 1080p, 1440p
/// and 4K, with low-latency rate control and without, at a nominal 60 FPS,
/// with Balanced's starting bits per frame scaled by the size to the power
/// 0.75. After a step at 60, each model runs its sweep at 30, 15, 10 and
/// 5 FPS: `nominal` keeps the bitrate at bits per frame × 60, `timestamp`
/// sets bits per frame × the pace live. Each step prints what it produced a
/// second against bits per frame × the pace (the spend QoS intends), counting
/// the pictures VideoToolbox dropped, and per picture and per unit out.
/// After its sweep each model forces an IDR at 10 and at 5 FPS, and prints
/// its size and PSNR and the pictures dropped over the next 2 s. A summary line a case says whether the timestamp model's error
/// was the smaller at every pace and within 25% at each. Run it as
/// `video_toolbox_rate_model_h264` is.
#[test]
#[ignore = "a measurement: about 5.5 minutes of H.264 encoding, in release mode"]
fn video_toolbox_rate_model_follow_h264() {
    follow_sweeps(VideoCodec::H264);
}

/// `video_toolbox_rate_model_follow_h264` for H.265, on the hardware
/// encoder.
#[test]
#[ignore = "a measurement: about 5.5 minutes of H.265 encoding, in release mode"]
fn video_toolbox_rate_model_follow_h265() {
    follow_sweeps(VideoCodec::H265);
}

/// The paces each model sweeps after the step at the nominal rate.
const FOLLOW_PACES: [u32; 4] = [30, 15, 10, 5];

/// Balanced's starting bits per frame at 1080p.
const FOLLOW_BPF: f64 = 66_667.0;

/// One step of a follow-pace sweep.
struct Followed {
    pace: u32,
    submitted: u64,
    units: usize,
    dropped: u64,
    /// Bits a second against bits per frame × the pace.
    error: f64,
    per_picture: f64,
    per_unit: f64,
}

fn follow_sweeps(codec: VideoCodec) {
    if !super::super::encoder::encodes(codec) {
        report(format_args!(
            "skipped: this Mac does not encode {codec:?} on hardware"
        ));
        return;
    }
    let mut summaries = Vec::new();
    for (width, height) in SIZES {
        for low_latency in [true, false] {
            if let Some(summary) = follow_sweep(codec, width, height, low_latency) {
                summaries.push(summary);
            }
        }
    }
    for summary in summaries {
        report(format_args!("{summary}"));
    }
}

/// One encoder's follow-pace sweep under both models, and its summary line.
fn follow_sweep(codec: VideoCodec, width: u32, height: u32, low_latency: bool) -> Option<String> {
    let scale = (f64::from(width) * f64::from(height) / (1920.0 * 1080.0))
        .powf(0.75)
        .clamp(0.4, 3.0);
    let bpf = FOLLOW_BPF * scale;
    let label = format!("codec={codec:?} size={width}x{height} low_latency={low_latency}");
    report(format_args!(
        "follow {label} nominal_fps={NOMINAL_FPS} bits_per_frame={bpf:.0}"
    ));
    let wake = Wake::new();
    let waiter = Waiter::new(&wake).unwrap();
    let options = Options {
        low_latency,
        capped: true,
        quality: true,
        max_qp: true,
    };
    let at_nominal = (bpf * f64::from(NOMINAL_FPS)) as u32;
    let encoder = match Encoder::tuned(
        codec,
        Frame::exact(width, height),
        NOMINAL_FPS,
        at_nominal,
        &Waker(wake.clone()),
        options,
    ) {
        Ok(encoder) => encoder,
        Err(failure) => {
            report(format_args!("follow {label} refused: {failure}"));
            return None;
        }
    };
    let (w, h) = (width as usize, height as usize);
    let mut pacer = Pacer {
        encoder,
        waiter,
        ring: [(); RING].map(|()| surface(w, h)),
        frame: 0,
        skipped: 0,
        force: false,
    };
    let step = |pacer: &mut Pacer, pace: u32| {
        let start = Instant::now();
        pacer.run(Some(pace), start + SETTLE, |_| {});
        let (submitted, dropped) = (pacer.frame, pacer.encoder.dropped());
        let (mut bits, mut units) = (0u64, 0usize);
        pacer.run(Some(pace), start + STEP, |unit| {
            bits += unit.bytes.len() as u64 * 8;
            units += 1;
        });
        let submitted = pacer.frame - submitted;
        let produced = bits as f64 / (STEP - SETTLE).as_secs_f64();
        Followed {
            pace,
            submitted,
            units,
            dropped: pacer.encoder.dropped() - dropped,
            error: produced / (bpf * f64::from(pace)),
            per_picture: bits as f64 / submitted.max(1) as f64 / bpf,
            per_unit: bits as f64 / units.max(1) as f64 / bpf,
        }
    };
    let print = |model: &str, step: &Followed| {
        report(format_args!(
            "follow {label} model={model} pace={} submitted={} units={} dropped={} produced_over_target={:.2} bits_per_picture_over_bpf={:.2} bits_per_unit_over_bpf={:.2}",
            step.pace,
            step.submitted,
            step.units,
            step.dropped,
            step.error,
            step.per_picture,
            step.per_unit,
        ));
    };
    let first = step(&mut pacer, NOMINAL_FPS);
    print("both", &first);
    let mut errors = Vec::new();
    for model in ["nominal", "timestamp"] {
        pacer.encoder.set_bitrate(at_nominal);
        pacer.run(Some(NOMINAL_FPS), Instant::now() + SETTLE, |_| {});
        let mut steps = Vec::new();
        for pace in FOLLOW_PACES {
            if model == "timestamp" {
                pacer.encoder.set_bitrate((bpf * f64::from(pace)) as u32);
            }
            let followed = step(&mut pacer, pace);
            print(model, &followed);
            steps.push(followed);
        }
        errors.push(steps);
        // After the sweep, so that no IDR's payback falls in a step.
        for pace in [10, 5] {
            let bitrate = if model == "timestamp" {
                bpf * f64::from(pace)
            } else {
                bpf * f64::from(NOMINAL_FPS)
            };
            pacer.encoder.set_bitrate(bitrate as u32);
            pacer.run(Some(pace), Instant::now() + SETTLE, |_| {});
            forced_idr(
                &mut pacer,
                pace,
                bpf,
                &format!("follow {label} model={model}"),
            );
        }
    }
    let (nominal, timestamp) = (&errors[0], &errors[1]);
    let smaller = nominal
        .iter()
        .zip(timestamp)
        .all(|(nominal, timestamp)| timestamp.error.ln().abs() < nominal.error.ln().abs());
    let within: Vec<String> = timestamp
        .iter()
        .map(|step| format!("{}:{}", step.pace, (0.75..=1.25).contains(&step.error)))
        .collect();
    Some(format!(
        "follow_summary {label} timestamp_error_smaller_everywhere={smaller} timestamp_within_25_percent=[{}]",
        within.join(" ")
    ))
}

/// How long after a forced IDR its payback is watched.
const AFTER_IDR: Duration = Duration::from_secs(2);

/// Force an IDR at `pace` and print its size against the bits per frame,
/// its PSNR, and the pictures handed over and dropped over `AFTER_IDR`.
fn forced_idr(pacer: &mut Pacer, pace: u32, bpf: f64, label: &str) {
    pacer.encoder.probe(|probe| probe.quality.clear());
    pacer.force = true;
    let mut idr = None;
    let (submitted, dropped) = (pacer.frame, pacer.encoder.dropped());
    pacer.run(Some(pace), Instant::now() + AFTER_IDR, |unit| {
        if unit.format.keyframe && idr.is_none() {
            idr = Some((unit.format.pts_us, unit.bytes.len() as u64 * 8));
        }
    });
    let (submitted, dropped) = (pacer.frame - submitted, pacer.encoder.dropped() - dropped);
    let Some((pts, bits)) = idr else {
        report(format_args!(
            "{label} pace={pace} forced_idr=none submitted={submitted} dropped={dropped}"
        ));
        return;
    };
    let error = pacer.encoder.probe(|probe| {
        probe
            .quality
            .iter()
            .find(|(at, _)| *at == pts)
            .map(|(_, error)| *error)
    });
    report(format_args!(
        "{label} pace={pace} forced_idr_bits={bits} idr_over_bpf={:.1} idr_psnr={:.2} submitted={submitted} dropped={dropped}",
        bits as f64 / bpf,
        error.map_or(f64::NAN, |error| 10.0 * (255.0 * 255.0 / error).log10()),
    ));
}
