//! What the receipts show of the link: the standing queue over the newest,
//! the busy and used rates, and the values the trace reads.
use super::*;

/// The standing queue, and what the receipts it is judged on show.
#[derive(Clone, Copy, Debug)]
pub(super) struct Measure {
    pub(super) standing: Duration,
    /// The standing queue over the receipts before those.
    pub(super) before: Option<Duration>,
    pub(super) busy: Option<u64>,
    /// A receipt the standing queue is judged on was behind an IDR.
    pub(super) behind_idr: bool,
    /// The least delay of those receipts less each unit's transfer, which a
    /// rebase takes ...
    pub(super) least: Duration,
    /// ... and the newest receipt's, which lowers it.
    pub(super) newest: Duration,
}

/// One frame interval at `pace` fps; a second while nothing is paced.
pub(super) fn frame_interval(pace: u32) -> Duration {
    Duration::from_secs(1) / pace.max(1)
}

/// The least delay above `baseline` of `samples`, each less its
/// `allowance`.
pub(super) fn queue<'a>(
    samples: impl Iterator<Item = &'a Sample>,
    baseline: Duration,
    allowance: impl Fn(&Sample) -> Duration,
) -> Option<Duration> {
    samples
        .map(|sample| {
            sample
                .delay
                .saturating_sub(baseline)
                .saturating_sub(allowance(sample))
        })
        .min()
}

/// How long `bytes` take at `bps`.
pub(super) fn transfer(bytes: u64, bps: u64) -> Duration {
    let nanos = (u128::from(bytes) * 8_000_000_000)
        .checked_div(u128::from(bps))
        .unwrap_or(u128::MAX);
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

/// `bytes` over `span`, in bits per second.
pub(super) fn bits_per_second(bytes: u64, span: Duration) -> u64 {
    let bps = (u128::from(bytes) * 8_000_000_000)
        .checked_div(span.as_nanos())
        .unwrap_or(u128::MAX);
    u64::try_from(bps).unwrap_or(u64::MAX)
}

impl ReceiptRate {
    /// The values at `now` for the trace. Without a receipt in the last
    /// second only the counts are set.
    pub fn view(&self, now: Instant, base: Option<Duration>, pace: u32) -> ReceiptRateView {
        let counts = ReceiptRateView {
            cuts: self.cuts,
            episode: self.episode.is_some(),
            ..ReceiptRateView::default()
        };
        if !self.fresh(now) {
            return counts;
        }
        let measure = self
            .base(base)
            .and_then(|base| self.measure(base, frame_interval(pace)));
        ReceiptRateView {
            standing: measure.map(|measure| measure.standing),
            busy_bps: measure.and_then(|measure| measure.busy),
            used_bps: self.used_bps(),
            ..counts
        }
    }

    /// The standing queue and what it is judged on; `None` while the history
    /// is shorter than its window.
    pub(super) fn measure(&self, base: Duration, frame: Duration) -> Option<Measure> {
        let window = self.standing_window(frame)?;
        let baseline = self.baseline(base);
        let busy = self.busy_bps(baseline, frame);
        let allowance =
            |sample: &Sample| busy.map_or(frame, |busy| transfer(sample.bytes, busy).min(frame));
        let newest = || self.samples.iter().rev().take(window);
        let standing = queue(newest(), baseline, allowance)?;
        let before = (self.samples.len() >= 2 * window)
            .then(|| {
                queue(
                    self.samples.iter().rev().skip(window).take(window),
                    baseline,
                    allowance,
                )
            })
            .flatten();
        let excess = |sample: &Sample| sample.delay.saturating_sub(allowance(sample));
        Some(Measure {
            standing,
            before,
            busy,
            behind_idr: newest().any(|sample| sample.behind_idr),
            least: newest().map(excess).min()?,
            newest: self.samples.back().map(excess)?,
        })
    }

    /// How many of the newest receipts a standing queue is judged on; `None`
    /// while the history is shorter.
    pub(super) fn standing_window(&self, frame: Duration) -> Option<usize> {
        let span = (frame * STANDING_FRAMES).clamp(STANDING_SPAN_MIN, STANDING_SPAN_MAX);
        let newest = self.samples.back()?.at;
        self.samples
            .iter()
            .rev()
            .enumerate()
            .find(|(index, sample)| {
                index + 1 >= STANDING_RECEIPTS && newest.saturating_sub(sample.at) >= span
            })
            .map(|(index, _)| index + 1)
    }

    /// The median rate, lower of two, over the newest samples across which
    /// the link stayed busy.
    pub(super) fn busy_bps(&self, baseline: Duration, frame: Duration) -> Option<u64> {
        let compressed = frame / COMPRESSED_DIVISOR;
        let mut rates = [0u64; BUSY_SAMPLES];
        let mut found = 0;
        // Receipts compressed onto the newest of their group: its bytes, and
        // its delay and time, which end the sample.
        let mut group: Option<(u64, &Sample)> = None;
        for (later, earlier) in self
            .samples
            .iter()
            .rev()
            .zip(self.samples.iter().rev().skip(1))
        {
            let (bytes, end) = group.map_or((later.bytes, later), |(bytes, end)| {
                (bytes.saturating_add(later.bytes), end)
            });
            if later.at.saturating_sub(earlier.at) < compressed {
                group = Some((bytes, end));
                continue;
            }
            group = None;
            let gap = end.at.saturating_sub(earlier.at);
            if end.delay.saturating_sub(baseline) < gap {
                continue;
            }
            let Some(slot) = rates.get_mut(found) else {
                break;
            };
            *slot = bits_per_second(bytes, gap);
            found += 1;
        }
        if found < BUSY_SAMPLES_MIN {
            return None;
        }
        let rates = rates.get_mut(..found)?;
        rates.sort_unstable();
        rates.get((found - 1) / 2).copied()
    }

    /// Bits per second over the history, from its first receipt to its last.
    pub(super) fn used_bps(&self) -> Option<u64> {
        let first = self.samples.front()?.at;
        let span = self.samples.back()?.at.saturating_sub(first);
        if span < USED_SPAN_MIN {
            return None;
        }
        // The first receipt's bytes crossed before the span began.
        let bytes = self
            .samples
            .iter()
            .skip(1)
            .fold(0u64, |bytes, sample| bytes.saturating_add(sample.bytes));
        Some(bits_per_second(bytes, span))
    }
}
