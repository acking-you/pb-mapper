//! The arithmetic the tally and the report share: medians, quantiles and
//! means, the pickup histogram's median, a thread's cycles and a band's luma.
use super::*;

/// The cycles this thread has run, counted only while it runs, so a
/// preemption does not count.
pub(super) fn thread_cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0;
    // SAFETY: the current thread's pseudo-handle is always valid, and
    // `cycles` outlives the call.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
    cycles
}

pub(super) fn median(samples: &[f64]) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied().unwrap_or(0.0)
}

/// The `percent` quantile of `samples`, 0 without any.
pub(super) fn quantile(samples: &[f64], percent: usize) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let at = (sorted.len() * percent / 100).min(sorted.len().saturating_sub(1));
    sorted.get(at).copied().unwrap_or(0.0)
}

pub(super) fn mean(samples: &[f64]) -> f64 {
    samples.iter().sum::<f64>() / samples.len().max(1) as f64
}

/// The pickup histogram as `le100:n,le250:n,…,gt8000:n`.
pub(super) fn pickup_buckets(counts: &[u64]) -> String {
    let last = PICKUP_BOUNDS_US.last().copied().unwrap_or(0);
    counts
        .iter()
        .enumerate()
        .map(|(bucket, count)| match PICKUP_BOUNDS_US.get(bucket) {
            Some(bound) => format!("le{bound}:{count}"),
            None => format!("gt{last}:{count}"),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The bucket that holds the median pickup, as its bound (`le…`), or
/// `none` without one.
pub(super) fn pickup_median(counts: &[u64]) -> String {
    let total: u64 = counts.iter().sum();
    let mut seen = 0;
    for (bucket, count) in counts.iter().enumerate() {
        seen += count;
        if total > 0 && seen * 2 >= total {
            return match PICKUP_BOUNDS_US.get(bucket) {
                Some(bound) => format!("le{bound}"),
                None => format!("gt{}", PICKUP_BOUNDS_US.last().copied().unwrap_or(0)),
            };
        }
    }
    "none".into()
}

/// The mean luma of each of `--greys`' bands in the NV12 picture `nv12`
/// of `width` × `height`, left to right: over the middle half of the
/// band's columns and of the rows, away from the edges a scaling
/// blurs. None for a picture shorter than its size says.
pub(super) fn band_luma(nv12: &[u8], width: usize, height: usize) -> Option<Vec<f64>> {
    let luma = nv12.get(..width * height)?;
    let bands = GREYS.len();
    (0..bands)
        .map(|band| {
            let (left, right) = (width * band / bands, width * (band + 1) / bands);
            let margin = (right - left) / 4;
            let (sum, count) = (height / 4..height * 3 / 4)
                .filter_map(|row| {
                    luma.get(row * width + left + margin..row * width + right - margin)
                })
                .flatten()
                .fold((0u64, 0u64), |(sum, count), &value| {
                    (sum + u64::from(value), count + 1)
                });
            (count > 0).then(|| sum as f64 / count as f64)
        })
        .collect()
}
