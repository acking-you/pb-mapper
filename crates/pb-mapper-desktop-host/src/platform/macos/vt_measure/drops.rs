//! What VideoToolbox drops, and how soon a resubmitted last picture reaches the viewer.
use super::*;

/// What low-latency rate control drops, and how it codes what it keeps:
/// each codec at 1080p and 1440p, paced at 60 and 120 FPS at Balanced's
/// starting bits per frame scaled by the size, on scrolling text, the busy
/// pattern and fresh noise. Two windows a case: the 3 s from 3 s after the
/// session's IDR (steady state), and the 1.5 s after an IDR forced at 6 s.
/// Each prints the pictures handed over and VideoToolbox's `FrameDropped`
/// outputs, units a second, the largest unit that is not a keyframe, the
/// forced IDR's size, and PSNR from VideoToolbox's own luma error; before
/// without `MaxAllowedFrameQP`, after with it.
#[test]
#[ignore = "a measurement: about 3.5 minutes of encoding, in release mode"]
fn video_toolbox_drops() {
    for (width, height) in [(1920, 1080), (2560, 1440)] {
        for content in [Content::Noise, Content::Busy, Content::Text] {
            let painted = ring(width, height, content);
            for codec in [VideoCodec::H264, VideoCodec::H265] {
                for pace in [60, 120] {
                    for (arm, max_qp) in ARMS {
                        drops_case(codec, &painted, content, pace, arm, max_qp);
                    }
                }
            }
        }
    }
}

fn drops_case(
    codec: VideoCodec,
    painted: &Source,
    content: Content,
    pace: u32,
    arm: &str,
    max_qp: bool,
) {
    let (width, height) = (painted.width(), painted.height());
    let bitrate = (scaled(BALANCED_BPF, width, height) * f64::from(pace)) as u32;
    let label = format!(
        "codec={codec:?} size={width}x{height} content={content:?} pace={pace} bitrate={bitrate} arm={arm}"
    );
    let Some(mut rig) = Rig::new(
        codec,
        painted.clone(),
        pace,
        bitrate,
        host_options(max_qp),
        &label,
    ) else {
        return;
    };
    let start = Instant::now();
    let steady = start + Duration::from_secs(3);
    rig.run(pace, steady);
    let (submitted, dropped) = (rig.submitted, rig.dropped());
    let forced = steady + Duration::from_secs(3);
    rig.run(pace, forced);
    let (steady_submitted, steady_dropped) = (rig.submitted - submitted, rig.dropped() - dropped);
    let (submitted, dropped) = (rig.submitted, rig.dropped());
    rig.keyframe = true;
    let after = forced + Duration::from_millis(1500);
    rig.run(pace, after);
    let (idr_submitted, idr_dropped) = (rig.submitted - submitted, rig.dropped() - dropped);
    let paint = quantile(&mut rig.paints, 0.5);
    for (name, from, to, submitted, dropped) in [
        ("steady", steady, forced, steady_submitted, steady_dropped),
        ("after_idr", forced, after, idr_submitted, idr_dropped),
    ] {
        let window = rig.window(from, to);
        report(format_args!(
            "{label} window={name} submitted={submitted} dropped={dropped} units_per_s={:.1} mbps={:.2} largest_p_bits={} idr_bits={} psnr={:.2} paint_p50_us={}",
            window.per_second(window.units as f64),
            window.per_second(window.bits as f64) / 1e6,
            window.largest_p,
            window
                .keyframe_bits
                .map_or_else(|| "-".to_owned(), |bits| bits.to_string()),
            window.psnr,
            paint,
        ));
    }
}

/// How soon the last of a few new pictures reaches the viewer after an IDR
/// on a slow link, where low-latency rate control drops about every other
/// picture while it pays the IDR back. Each codec at 1080p, paced at 60 FPS,
/// at 1, 2 and 4 Mbit/s: a trial lets the screen stand still for 2 s (a
/// repeat every `LIVENESS_INTERVAL`), forces an IDR of the still picture as
/// a control grant does, hands over `k` new pictures of scrolling text, one
/// a tick, and stops. It prints, for each `k` from 1 to 12, the time from
/// the last new picture's submit to the first unit kept that carries it,
/// as `MacVideo` would send it, and which unit that was (the picture itself,
/// a resubmit or a liveness repeat); then a summary of each bitrate. Before
/// leaves a dropped picture to the liveness repeat; after resubmits it.
/// Both arms bound the QP.
#[test]
#[ignore = "a measurement: about 3 minutes of encoding, in release mode"]
fn video_toolbox_resubmit() {
    let painted = ring(1920, 1080, Content::Text);
    for codec in [VideoCodec::H264, VideoCodec::H265] {
        for bitrate in [1_000_000, 2_000_000, 4_000_000] {
            for (arm, resubmits) in ARMS {
                resubmit_case(codec, &painted, bitrate, arm, resubmits);
            }
        }
    }
}

fn resubmit_case(codec: VideoCodec, painted: &Source, bitrate: u32, arm: &str, resubmits: bool) {
    let label =
        format!("codec={codec:?} size=1920x1080 pace={RESUBMIT_PACE} bitrate={bitrate} arm={arm}");
    let Some(mut rig) = Rig::new(
        codec,
        painted.clone(),
        RESUBMIT_PACE,
        bitrate,
        host_options(true),
        &label,
    ) else {
        return;
    };
    // The session's own IDR and a second of motion before the first trial.
    rig.run(RESUBMIT_PACE, Instant::now() + Duration::from_secs(1));
    let mut trials = Vec::new();
    for k in 1..=12 {
        let mut host = Emulated::new(&rig, resubmits);
        host.still(&mut rig, Instant::now() + Duration::from_secs(2));
        rig.keyframe = true;
        let carried = host.trial(&mut rig, k);
        report(format_args!(
            "{label} k={k} delay_ms={} carried_by={} dropped_total={}",
            carried.map_or_else(
                || "none".to_owned(),
                |(delay, _)| format!("{:.1}", delay.as_secs_f64() * 1e3)
            ),
            carried.map_or("none", |(_, unit)| kind(unit)),
            rig.dropped(),
        ));
        trials.push(carried);
    }
    let delays: Vec<Duration> = trials
        .iter()
        .map(|carried| carried.map_or(RESUBMIT_WAIT, |(delay, _)| delay))
        .collect();
    let by = |unit| {
        trials
            .iter()
            .filter(|carried| carried.is_some_and(|(_, carrier)| carrier == unit))
            .count()
    };
    report(format_args!(
        "{label} summary trials={} under_250ms={} at_least_250ms_or_none={} by_picture={} by_resubmit={} by_repeat={} max_ms={:.1}",
        delays.len(),
        delays
            .iter()
            .filter(|delay| **delay < LIVENESS_INTERVAL)
            .count(),
        delays
            .iter()
            .filter(|delay| **delay >= LIVENESS_INTERVAL)
            .count(),
        by(Unit::Fresh),
        by(Unit::Resubmit),
        by(Unit::Repeat),
        delays
            .iter()
            .max()
            .copied()
            .unwrap_or_default()
            .as_secs_f64()
            * 1e3,
    ));
}
