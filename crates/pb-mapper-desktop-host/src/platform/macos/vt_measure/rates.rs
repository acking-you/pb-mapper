//! What VideoToolbox sustains at 120 FPS, and how it answers a bitrate cut.
use super::*;

/// What VideoToolbox sustains at a nominal 120 FPS at a Mac's own sizes, on
/// the settings a Mac host encodes with (presentation times from the wall
/// clock, the submit thread, two units in flight), each codec: low latency
/// with the QP bound and without (`ll_default_qp`, as before it), and
/// standard rate control with the data-rate cap (`std_capped`) and without
/// it at the target and, for H.265, at 0.85 and 0.75 of it (`std_1.00`,
/// `std_0.85`, `std_0.75`), on scrolling text and the busy pattern. The
/// target is Smooth's starting bits per frame scaled by the size, times the
/// pace under the `timestamp` rate model, times the nominal rate under
/// `nominal`; pace 120 is both. Each case runs 1 s and is measured over the
/// next 2 s (`early`) and the 3 s after (`late`), since standard rate
/// control settles slowly: pictures handed over and units out a second,
/// refusals a second (ticks skipped for two units in flight and submits
/// that found the submit thread busy, `macos_encoder_load`'s `gate_ticks`
/// and `armed_refusals`), VideoToolbox's drops, the dwell (p50, p95), the encode call on the submit
/// thread (p50), what it produced against the target, PSNR, and how long
/// painting a picture took the pacing thread (p50).
#[test]
#[ignore = "a measurement: about 25 minutes of encoding, in release mode"]
fn video_toolbox_120() {
    for (width, height) in [(2560, 1440), (2560, 1664), (3024, 1964), (3840, 2160)] {
        for content in [Content::Text, Content::Busy] {
            let painted = ring(width, height, content);
            for codec in [VideoCodec::H265, VideoCodec::H264] {
                for (pace, model) in [(120, "both"), (60, "timestamp"), (60, "nominal")] {
                    for mode in modes(codec) {
                        case_120(codec, &painted, content, pace, model, mode);
                    }
                }
            }
        }
    }
}

/// A rate-control arm of `video_toolbox_120`: low latency or not, capped or
/// not, and the share of the target the session is set to.
#[derive(Clone, Copy)]
struct Mode {
    name: &'static str,
    low_latency: bool,
    capped: bool,
    /// The share of the target the session is set to.
    factor: f64,
    max_qp: bool,
}

/// H.265's arms; H.264 gains nothing from standard rate control, so only
/// its baseline arms run.
fn modes(codec: VideoCodec) -> Vec<Mode> {
    let mode = |name, low_latency, capped, factor| Mode {
        name,
        low_latency,
        capped,
        factor,
        max_qp: true,
    };
    let mut modes = vec![
        Mode {
            max_qp: false,
            ..mode("ll_default_qp", true, true, 1.0)
        },
        mode("ll", true, true, 1.0),
        mode("std_capped", false, true, 1.0),
        mode("std_1.00", false, false, 1.0),
    ];
    if codec == VideoCodec::H265 {
        modes.push(mode("std_0.85", false, false, 0.85));
        modes.push(mode("std_0.75", false, false, 0.75));
    }
    modes
}

/// `video_toolbox_120`'s nominal rate.
const NOMINAL_120: u32 = 120;

/// When a 120 FPS case's early window starts, its late one, and its end.
const WARM_120: Duration = Duration::from_secs(1);

const EARLY_120: Duration = Duration::from_secs(3);

const LATE_120: Duration = Duration::from_secs(6);

fn case_120(
    codec: VideoCodec,
    painted: &Source,
    content: Content,
    pace: u32,
    model: &str,
    mode: Mode,
) {
    let (width, height) = (painted.width(), painted.height());
    let bpf = scaled(SMOOTH_BPF, width, height);
    let target = bpf * f64::from(pace);
    let budget = if model == "nominal" {
        bpf * f64::from(NOMINAL_120)
    } else {
        target
    };
    let bitrate = (budget * mode.factor) as u32;
    let label = format!(
        "codec={codec:?} size={width}x{height} content={content:?} pace={pace} model={model} mode={}",
        mode.name
    );
    let options = Options {
        low_latency: mode.low_latency,
        capped: mode.capped,
        quality: true,
        max_qp: mode.max_qp,
    };
    let Some(mut rig) = Rig::new(
        codec,
        painted.clone(),
        NOMINAL_120,
        bitrate,
        options,
        &label,
    ) else {
        return;
    };
    let start = Instant::now();
    rig.run(pace, start + WARM_120);
    for (name, from, to) in [
        ("early", start + WARM_120, start + EARLY_120),
        ("late", start + EARLY_120, start + LATE_120),
    ] {
        let (submitted, dropped) = (rig.submitted, rig.dropped());
        let refused = rig.skipped + rig.armed;
        rig.encoder.probe(|probe| probe.calls.clear());
        rig.run(pace, to);
        let mut calls = rig.encoder.probe(|probe| std::mem::take(&mut probe.calls));
        let window = rig.window(from, to);
        report(format_args!(
            "{label} bitrate={bitrate} window={name} submitted_per_s={:.1} units_per_s={:.1} refused_per_s={:.1} dropped={} dwell_p50_ms={:.2} dwell_p95_ms={:.2} call_p50_ms={:.2} produced_over_target={:.2} psnr={:.2} paint_p50_us={}",
            window.per_second((rig.submitted - submitted) as f64),
            window.per_second(window.units as f64),
            window.per_second((rig.skipped + rig.armed - refused) as f64),
            rig.dropped() - dropped,
            window.dwell_p50_ms,
            window.dwell_p95_ms,
            f64::from(quantile(&mut calls, 0.5)) / 1000.0,
            window.per_second(window.bits as f64) / target,
            window.psnr,
            quantile(&mut rig.paints, 0.5),
        ));
    }
}

/// How low-latency rate control answers a bitrate cut and its return: each
/// codec at 1080p on the busy pattern, paced at a nominal 60 FPS, set to
/// 8 Mbit/s, cut to 2 at picture 60 and raised to 8 again at picture 180,
/// until picture 300. It prints, after each change, how many pictures came
/// before one was within 1.2 times the new budget, VideoToolbox's drops, the
/// smallest and largest unit, and the first 20 units' sizes against the new
/// budget (`-` for a dropped picture).
#[test]
#[ignore = "a measurement: about 15 seconds of encoding, in release mode"]
fn video_toolbox_rate_step() {
    let painted = ring(1920, 1080, Content::Busy);
    for codec in [VideoCodec::H264, VideoCodec::H265] {
        for (arm, max_qp) in ARMS {
            rate_step_case(codec, &painted, arm, max_qp);
        }
    }
}

fn rate_step_case(codec: VideoCodec, painted: &Source, arm: &str, max_qp: bool) {
    const PACE: u32 = 60;
    const STEPS: [(usize, u32); 3] = [(0, 8_000_000), (60, 2_000_000), (180, 8_000_000)];
    const END: usize = 300;
    let label = format!("codec={codec:?} size=1920x1080 content=Busy pace={PACE} arm={arm}");
    let Some(mut rig) = Rig::new(
        codec,
        painted.clone(),
        PACE,
        STEPS[0].1,
        host_options(max_qp),
        &label,
    ) else {
        return;
    };
    let mut drops_at = vec![0u64; END + 1];
    let mut pacer = Pacer::new(PACE, Instant::now());
    while (rig.submitted as usize) < END {
        rig.collect();
        let now = Instant::now();
        if pacer.due(now) && !rig.encoder.waiting() {
            rig.keyframe |= rig.encoder.keyframe_due();
            match rig.encoder.admit(VT_IN_FLIGHT) {
                Admit::Full => {
                    rig.skipped += 1;
                    pacer.consume(now, None);
                }
                Admit::Busy => rig.armed += 1,
                Admit::Free => {
                    let frame = rig.submitted as usize;
                    if let Some((_, bitrate)) = STEPS.iter().find(|(at, _)| *at == frame) {
                        rig.encoder.set_bitrate(*bitrate);
                    }
                    drops_at[frame] = rig.dropped();
                    let index = rig.next;
                    rig.next += 1;
                    rig.hand(index, Unit::Fresh);
                    pacer.consume(now, None);
                }
            }
        }
        let wait = if rig.encoder.waiting() {
            now + LATE_OUTPUT
        } else {
            pacer.earliest()
        };
        rig.waiter.wait(wait).unwrap();
    }
    let settle = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle {
        rig.collect();
        rig.waiter.wait(settle).unwrap();
    }
    drops_at[END] = rig.dropped();
    // Each picture's unit size, by its presentation time; none for a drop.
    let sizes: Vec<Option<u64>> = rig
        .sent
        .iter()
        .map(|(pts, _, _)| {
            rig.out
                .iter()
                .find(|out| out.pts == *pts)
                .map(|out| out.bits)
        })
        .collect();
    let spans = [
        (STEPS[0].0, STEPS[0].1, STEPS[1].0),
        (STEPS[1].0, STEPS[1].1, STEPS[2].0),
        (STEPS[2].0, STEPS[2].1, END),
    ];
    for (from, bitrate, to) in spans {
        let budget = f64::from(bitrate) / f64::from(PACE);
        let kept: Vec<u64> = sizes[from..to].iter().flatten().copied().collect();
        let within = sizes[from..to]
            .iter()
            .position(|size| size.is_some_and(|bits| bits as f64 <= 1.2 * budget));
        let first: Vec<String> = sizes[from..(from + 20).min(to)]
            .iter()
            .map(|size| {
                size.map_or_else(
                    || "-".to_owned(),
                    |bits| format!("{:.2}", bits as f64 / budget),
                )
            })
            .collect();
        report(format_args!(
            "{label} from_picture={from} bitrate={bitrate} budget_bits={budget:.0} pictures_until_within_1.2={} dropped={} smallest_over_budget={:.2} largest_over_budget={:.2} mean_over_budget={:.2} first_20=[{}]",
            within.map_or_else(|| "never".to_owned(), |at| at.to_string()),
            drops_at[to] - drops_at[from],
            kept.iter().min().map_or(0.0, |bits| *bits as f64 / budget),
            kept.iter().max().map_or(0.0, |bits| *bits as f64 / budget),
            kept.iter().sum::<u64>() as f64 / kept.len().max(1) as f64 / budget,
            first.join(" "),
        ));
    }
}
