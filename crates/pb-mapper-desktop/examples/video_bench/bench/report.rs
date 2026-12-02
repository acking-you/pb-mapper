//! The report of a run: each step's line, as the docs at the top describe it.
use super::*;

/// The run's totals and, with `--pace`, the rate model each step fits.
pub(super) fn report(
    tally: &Tally,
    stats: &Statistics,
    rates: &Rates,
    limits: &Limits,
    elapsed: f64,
) -> Result {
    let Tally {
        keyframes,
        forced,
        max_keyframe,
        max_unit,
        ..
    } = tally;
    println!("max_keyframe_bytes={max_keyframe} max_access_unit_bytes={max_unit}");
    if !limits.backend {
        let units = stats.encoded.max(1) as f64;
        let (allocations, bytes) = tally.encoder_allocations;
        println!(
            "case=encoder units={} allocs_per_unit={:.3} alloc_bytes_per_unit={:.0} calls_us_per_unit={:.1} calls_kcycles_per_unit={:.1} submits={} submit_p50_us={:.1} submit_mean_us={:.1} drain_p50_us={:.1} drain_mean_us={:.1} submit_p50_kcycles={:.1} submit_mean_kcycles={:.1} drain_p50_kcycles={:.1} drain_mean_kcycles={:.1}",
            stats.encoded,
            allocations as f64 / units,
            bytes as f64 / units,
            tally.encoder_us / units,
            tally.encoder_kcycles / units,
            tally.submit_us.len(),
            median(&tally.submit_us),
            mean(&tally.submit_us),
            median(&tally.drain_us),
            mean(&tally.drain_us),
            median(&tally.submit_kcycles),
            mean(&tally.submit_kcycles),
            median(&tally.drain_kcycles),
            mean(&tally.drain_kcycles),
        );
        println!(
            "capture={} sdr_white_nits={} vp_quality={} repeats={} repeat_p50_us={:.1} repeat_mean_us={:.1} refine={} refined={} acquires={} acquires_per_s={:.1}",
            if stats.tone_mapped {
                "tone_mapped"
            } else if stats.direct_capture {
                "direct"
            } else {
                "copied"
            },
            or_none(stats.sdr_white_nits),
            stats.vp_quality,
            stats.repeats,
            median(&tally.repeat_us),
            mean(&tally.repeat_us),
            stats.refine,
            stats.refined,
            stats.acquires,
            stats.acquires as f64 / elapsed,
        );
        if limits.gpu_time {
            let spans = |repeat: bool| -> Vec<f64> {
                tally
                    .gpu
                    .iter()
                    .filter(|span| span.repeat == repeat)
                    .map(|span| span.micros)
                    .collect()
            };
            let (converted, repeated) = (spans(false), spans(true));
            let tone_mapped: Vec<f64> = tally.gpu.iter().filter_map(|span| span.tone_map).collect();
            println!(
                "gpu_time convert_spans={} convert_p50_us={:.1} convert_p95_us={:.1} convert_mean_us={:.1} repeat_spans={} repeat_p50_us={:.1} repeat_mean_us={:.1} tone_map_spans={} tone_map_p50_us={:.1} tone_map_p95_us={:.1} tone_map_mean_us={:.1}",
                converted.len(),
                quantile(&converted, 50),
                quantile(&converted, 95),
                mean(&converted),
                repeated.len(),
                quantile(&repeated, 50),
                mean(&repeated),
                tone_mapped.len(),
                quantile(&tone_mapped, 50),
                quantile(&tone_mapped, 95),
                mean(&tone_mapped),
            );
        }
        if limits.greys {
            let (width, height) = tally.size.ok_or("--greys: no access unit came out")?;
            let luma = band_luma(&tally.source, width as usize, height as usize)
                .ok_or("--greys: no picture was read back")?;
            let expected: Vec<f64> = GREYS
                .iter()
                .map(|&level| 16.0 + 219.0 * f64::from(level) / 255.0)
                .collect();
            let max_error = luma
                .iter()
                .zip(&expected)
                .map(|(luma, expected)| (luma - expected).abs())
                .fold(0.0, f64::max);
            let list = |values: &[f64]| {
                values
                    .iter()
                    .map(|value| format!("{value:.1}"))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            println!(
                "greys levels={} luma={} expected={} max_error={max_error:.1}",
                GREYS.map(|level| level.to_string()).join(","),
                list(&luma),
                list(&expected),
            );
        }
        println!(
            "encoder_events={} waiting={} waiting_per_s={:.1} have_output_to_collect_us={} have_output_to_collect_p50_us={}",
            if stats.events_pushed {
                "pushed"
            } else {
                "polled"
            },
            stats.waiting,
            stats.waiting as f64 / elapsed,
            pickup_buckets(&stats.pickup),
            pickup_median(&stats.pickup),
        );
        let opened = &stats.opened;
        println!(
            "encoder_opened vendor={:#06x} profile={} sps_profile={} sps_reorder={} cabac={} b_frames={} rate_control={} quality_vs_speed={} scenario={} encoder_sps={}",
            opened.vendor,
            opened.profile,
            or_none(opened.sps_profile),
            or_none(opened.sps_reorder),
            or_none(opened.cabac),
            or_none(opened.b_frames),
            or_none(opened.rate_control),
            or_none(opened.quality_vs_speed),
            or_none(opened.scenario),
            if opened.sps.is_empty() {
                "none".to_owned()
            } else {
                opened
                    .sps
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect()
            },
        );
    }
    if limits.backend {
        println!(
            "seconds={elapsed:.3} keyframes={keyframes} forced={forced} gop={} encoded={} encoded_fps={:.2} unique_encoded_fps={:.2} bitrate_mbps={:.2} polls={} mean_context_ms={:.3} mean_capture_video_ms={:.3} (includes initial encoder startup)",
            stats.gop,
            stats.encoded,
            stats.encoded as f64 / elapsed,
            stats.unique_encoded as f64 / elapsed,
            stats.bytes as f64 * 8.0 / elapsed / 1_000_000.0,
            tally.calls,
            tally.context_us as f64 / tally.calls.max(1) as f64 / 1000.0,
            tally.capture_us as f64 / tally.calls.max(1) as f64 / 1000.0
        );
    } else {
        println!(
            "seconds={elapsed:.3} keyframes={keyframes} forced={forced} gop={} unique_captures={} unique_capture_fps={:.2} encoded={} encoded_fps={:.2} unique_encoded_fps={:.2} bitrate_mbps={:.2} mean_encode_ms={:.3} max_in_flight={}",
            stats.gop,
            stats.unique_captures,
            stats.unique_captures as f64 / elapsed,
            stats.encoded,
            stats.encoded as f64 / elapsed,
            stats.unique_encoded as f64 / elapsed,
            stats.bytes as f64 * 8.0 / elapsed / 1_000_000.0,
            stats.encode_time_us as f64 / stats.encoded.max(1) as f64 / 1000.0,
            stats.max_in_flight
        );
    }
    println!(
        "capture_calls={} capture_calls_per_s={:.1} polls={} polls_per_s={:.1} loop_wakes={} loop_wakes_per_s={:.1} woken_per_s={:.1}",
        tally.captures,
        tally.captures as f64 / elapsed,
        tally.polls,
        tally.polls as f64 / elapsed,
        tally.wakes,
        tally.wakes as f64 / elapsed,
        tally.woken as f64 / elapsed,
    );
    println!(
        "pacing={} dated_submits={} of {} present_to_submit_p50_ms={:.3} present_to_submit_p95_ms={:.3} coalesced_presents={} coalesced_presents_per_s={:.2}",
        if limits.grid { "grid" } else { "anchored" },
        tally.present_waits.len(),
        tally.submits,
        quantile(&tally.present_waits, 50),
        quantile(&tally.present_waits, 95),
        tally.coalesced,
        tally.coalesced as f64 / elapsed,
    );
    println!(
        "after_still_dated={} after_still_present_to_submit_p50_ms={:.3} after_still_present_to_submit_p95_ms={:.3} after_still_present_to_submit_max_ms={:.3}",
        tally.after_still_waits.len(),
        quantile(&tally.after_still_waits, 50),
        quantile(&tally.after_still_waits, 95),
        quantile(&tally.after_still_waits, 100),
    );
    println!(
        "dwell_p50_ms={:.3} dwell_p95_ms={:.3} present_to_output_samples={} present_to_output_p50_ms={:.3} present_to_output_p95_ms={:.3}",
        quantile(&tally.dwell_ms, 50),
        quantile(&tally.dwell_ms, 95),
        tally.present_to_output.len(),
        quantile(&tally.present_to_output, 50),
        quantile(&tally.present_to_output, 95),
    );
    if let Some(first) = tally.first_unit {
        println!("first_access_unit_ms={:.1}", first.as_secs_f64() * 1e3);
    }
    if let Some(frozen) = tally.frozen {
        println!(
            "still seconds={:.3} units={} bytes={} refined={} last_refined_ms={}",
            frozen.elapsed().as_secs_f64(),
            tally.still_units,
            tally.still_bytes,
            tally.still_refined,
            or_none(
                tally
                    .last_refined
                    .map(|since| format!("{:.1}", since.as_secs_f64() * 1e3))
            ),
        );
    }
    if let Some(first) = stats.first_acquire {
        println!(
            "first_acquire_last_present_time={} first_acquire_accumulated_frames={} first_acquire_resource={}",
            first.last_present_time, first.accumulated_frames, first.resource
        );
    }
    if let Some(paces) = &rates.paces {
        // `Nominal` encoders budget each frame from the nominal rate, so their
        // bitrate falls with the pace; `Timestamp` encoders hold the target.
        let window = (Duration::from_secs(rates.seconds) - SETTLE).as_secs_f64();
        let sweep: Vec<(u32, f64)> = paces
            .iter()
            .zip(&tally.measured)
            .map(|(&pace, &bytes)| (pace, bytes as f64 * 8.0 / window))
            .collect();
        let fit = crate::rate_fit::Fit::new(limits.bitrate, rates.fps, &sweep);
        for step in &fit.steps {
            println!(
                "pace={} produced_mbps={:.3} nominal_expected_mbps={:.3} nominal_ratio={:.3} timestamp_ratio={:.3}",
                step.pace,
                step.produced_bps / 1e6,
                step.nominal_bps / 1e6,
                step.nominal,
                step.timestamp
            );
        }
        println!(
            "rate_model={} within_25_percent={} gop={}",
            fit.model(),
            fit.within,
            stats.gop
        );
        if !fit.within {
            return Err("produced bitrate is not within 25% of the rate model".into());
        }
    }
    Ok(())
}
