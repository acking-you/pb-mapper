//! The host's once-a-second feedback trace, and what the cases read in it.
use super::*;

/// One host stats interval, as `desktop_feedback_interval` traced it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Interval {
    pub(super) at: Instant,
    pub(super) feedback: bool,
    /// The delay controller's fps, before the viewer cap clamps the pace.
    pub(super) fps: u64,
    pub(super) pace_fps: u64,
    /// Bits per frame × pace.
    pub(super) bitrate: u64,
    pub(super) encoder_bitrate: u64,
    pub(super) viewer_cap: Option<u64>,
    /// Thread C's cap at its encoder's throughput, as the QoS last read it.
    pub(super) encoder_cap: Option<u64>,
    /// The encoder's median dwell over the host's last second.
    pub(super) encoder_dwell_ms: Option<u64>,
    /// What the host wrote in the interval, in bit/s.
    pub(super) sent_bitrate: u64,
    pub(super) window_clamped: bool,
    pub(super) unresponsive: bool,
    pub(super) timestamp_model: bool,
    pub(super) skipped_ticks: u64,
    /// IDRs the host produced since the session began.
    pub(super) keyframes: u64,
    /// Not an interval: the host's `desktop_rate_model_latched`.
    pub(super) latched: bool,
    pub(super) bpf: u64,
    pub(super) window_frames: u64,
    pub(super) window_bytes: u64,
    /// The controller's action, as `Adaptation`'s debug name.
    pub(super) adaptation: &'static str,
    pub(super) delay_ms: Option<u64>,
    pub(super) ack_queue_ms: u64,
    pub(super) rtt_ms: Option<u64>,
    /// The receipts' one-way queues, from a viewer that stamps arrival times.
    pub(super) forward_queue_ms: Option<u64>,
    pub(super) reverse_queue_ms: Option<u64>,
    /// The fps cap the receipts set from the delivery rate, if any.
    pub(super) rate_fps: Option<u64>,
    /// The receipts' standing queue.
    pub(super) standing_ms: Option<u64>,
    /// The receipts' rate cuts since the session began.
    pub(super) cuts: u64,
    /// What a rebase added to the probes' baseline, if anything.
    pub(super) rebase_ms: Option<u64>,
}

impl Interval {
    pub(super) fn new(at: Instant) -> Self {
        Self {
            at,
            feedback: false,
            fps: 0,
            pace_fps: 0,
            bitrate: 0,
            encoder_bitrate: 0,
            viewer_cap: None,
            encoder_cap: None,
            encoder_dwell_ms: None,
            sent_bitrate: 0,
            window_clamped: false,
            unresponsive: false,
            timestamp_model: false,
            skipped_ticks: 0,
            keyframes: 0,
            latched: false,
            bpf: 0,
            window_frames: 0,
            window_bytes: 0,
            adaptation: "",
            delay_ms: None,
            ack_queue_ms: 0,
            rtt_ms: None,
            forward_queue_ms: None,
            reverse_queue_ms: None,
            rate_fps: None,
            standing_ms: None,
            cuts: 0,
            rebase_ms: None,
        }
    }

    /// One line of what the host traced, `t_ms` after `from`, in `phase`.
    pub(super) fn print(&self, case: &str, from: Instant, phase: &str) {
        let millis = |value: Option<u64>| value.map_or_else(|| "-".to_owned(), |ms| ms.to_string());
        println!(
            "{case} t_ms={} phase={phase} pace_fps={} fps={} rate_fps={} bpf={} encoder_bitrate={} sent_bitrate={} clamped={} adaptation={} window_frames={} window_bytes={} rtt_ms={} delay_ms={} ack_queue_ms={} forward_queue_ms={} reverse_queue_ms={} standing_ms={} cuts={} rebase_ms={}",
            self.at.saturating_duration_since(from).as_millis(),
            self.pace_fps,
            self.fps,
            millis(self.rate_fps),
            self.bpf,
            self.encoder_bitrate,
            self.sent_bitrate,
            self.window_clamped,
            self.adaptation,
            self.window_frames,
            self.window_bytes,
            millis(self.rtt_ms),
            millis(self.delay_ms),
            self.ack_queue_ms,
            millis(self.forward_queue_ms),
            millis(self.reverse_queue_ms),
            millis(self.standing_ms),
            self.cuts,
            millis(self.rebase_ms),
        );
    }
}

impl tracing::field::Visit for Interval {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "event" {
            self.feedback = value == "desktop_feedback_interval";
            self.latched = value == "desktop_rate_model_latched";
        }
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        match field.name() {
            "fps" => self.fps = value,
            "pace_fps" => self.pace_fps = value,
            "bitrate" => self.bitrate = value,
            "encoder_bitrate" => self.encoder_bitrate = value,
            "sent_bitrate" => self.sent_bitrate = value,
            "viewer_cap" => self.viewer_cap = Some(value),
            "encoder_cap" => self.encoder_cap = Some(value),
            "encoder_dwell_ms" => self.encoder_dwell_ms = Some(value),
            "skipped_ticks" => self.skipped_ticks = value,
            "keyframes" => self.keyframes = value,
            "bpf" => self.bpf = value,
            "window_frames" => self.window_frames = value,
            "window_bytes" => self.window_bytes = value,
            "delay_ms" => self.delay_ms = Some(value),
            "ack_queue_ms" => self.ack_queue_ms = value,
            "rtt_ms" => self.rtt_ms = Some(value),
            "rate_fps" => self.rate_fps = Some(value),
            "standing_ms" => self.standing_ms = Some(value),
            "cuts" => self.cuts = value,
            "rebase_ms" => self.rebase_ms = Some(value),
            "forward_queue_ms" => self.forward_queue_ms = Some(value),
            "reverse_queue_ms" => self.reverse_queue_ms = Some(value),
            _ => {}
        }
    }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        match field.name() {
            "window_clamped" => self.window_clamped = value,
            "unresponsive" => self.unresponsive = value,
            _ => {}
        }
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "rate_model" => self.timestamp_model = format!("{value:?}") == "Timestamp",
            "action" => {
                let action = format!("{value:?}");
                self.adaptation = [
                    "Startup",
                    "Steady",
                    "Raising",
                    "LoweringFps",
                    "LoweringBitrate",
                    "Unresponsive",
                    "Paused",
                ]
                .into_iter()
                .find(|name| *name == action)
                .unwrap_or("?");
            }
            _ => {}
        }
    }
}

/// A change of thread C's cap at its encoder's throughput, as the host's
/// `desktop_encoder_cap` traced it.
#[derive(Clone, Debug, Default)]
pub(super) struct CapChange {
    pub(super) at: Option<Instant>,
    pub(super) event: bool,
    pub(super) action: String,
    pub(super) cap: Option<u64>,
    pub(super) asked_fps: u64,
    pub(super) full_ticks: u64,
    pub(super) units: u64,
    pub(super) dwell_before_us: Option<u64>,
    pub(super) dwell_after_us: Option<u64>,
}

impl CapChange {
    /// `action:cap` with the second's figures, `t_ms` after `from`.
    pub(super) fn line(&self, from: Instant) -> String {
        let ms = |us: Option<u64>| {
            us.map_or_else(|| "-".to_owned(), |us| format!("{:.1}", us as f64 / 1000.0))
        };
        format!(
            "t_ms={} {}:{} asked={} full_ticks={} units={} dwell_before_ms={} dwell_after_ms={}",
            self.at
                .map_or(0, |at| at.saturating_duration_since(from).as_millis()),
            self.action,
            self.cap
                .map_or_else(|| "-".to_owned(), |cap| cap.to_string()),
            self.asked_fps,
            self.full_ticks,
            self.units,
            ms(self.dwell_before_us),
            ms(self.dwell_after_us),
        )
    }
}

impl tracing::field::Visit for CapChange {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "event" => self.event = value == "desktop_encoder_cap",
            "action" => self.action = value.to_owned(),
            _ => {}
        }
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        match field.name() {
            "cap" => self.cap = Some(value),
            "asked_fps" => self.asked_fps = value,
            "full_ticks" => self.full_ticks = value,
            "units" => self.units = value,
            "dwell_before_us" => self.dwell_before_us = Some(value),
            "dwell_after_us" => self.dwell_after_us = Some(value),
            _ => {}
        }
    }
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

/// One accepted presentation, as the viewer's `desktop_frame_view` traced it,
/// in microseconds since its sink began.
#[derive(Clone, Copy, Debug)]
pub(super) struct View {
    pub(super) at: Instant,
    pub(super) view: bool,
    pub(super) received_us: u64,
    pub(super) handed_us: u64,
    pub(super) presented_us: u64,
}

impl View {
    pub(super) fn new(at: Instant) -> Self {
        Self {
            at,
            view: false,
            received_us: 0,
            handed_us: 0,
            presented_us: 0,
        }
    }
    /// From receipt to the hand-off: the wait in the sink.
    pub(super) fn sink_wait_us(&self) -> u64 {
        self.handed_us.saturating_sub(self.received_us)
    }
    /// From receipt to presentation.
    pub(super) fn presented_after_us(&self) -> u64 {
        self.presented_us.saturating_sub(self.received_us)
    }
}

impl tracing::field::Visit for View {
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        match field.name() {
            "received_us" => self.received_us = value,
            "handed_us" => self.handed_us = value,
            "presented_us" => self.presented_us = value,
            _ => {}
        }
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.view = format!("{value:?}") == "desktop_frame_view";
        }
    }
}

/// The host's feedback trace of one case, and the viewer's presentations
/// when the case asked for them.
#[derive(Clone, Default)]
pub(super) struct Trace {
    pub(super) intervals: Arc<Mutex<Vec<Interval>>>,
    /// When the host latched the timestamp rate model.
    pub(super) latched: Arc<Mutex<Option<Instant>>>,
    pub(super) views: Arc<Mutex<Vec<View>>>,
    /// Each change of the cap at the encoder's throughput.
    pub(super) caps: Arc<Mutex<Vec<CapChange>>>,
}

impl Trace {
    pub(super) fn last(&self) -> Interval {
        *self.intervals.lock().unwrap().last().unwrap()
    }
    /// The intervals traced in `from..to`.
    pub(super) fn between(&self, from: Instant, to: Instant) -> Vec<Interval> {
        let intervals = self.intervals.lock().unwrap();
        intervals
            .iter()
            .filter(|interval| (from..to).contains(&interval.at))
            .copied()
            .collect()
    }
    pub(super) fn latched(&self) -> Option<Instant> {
        *self.latched.lock().unwrap()
    }
    /// A per-frame budget is what the session starts from: nothing in its
    /// trace may latch the timestamp model.
    pub(super) fn assert_never_latched(&self) {
        assert_eq!(
            self.latched(),
            None,
            "a per-frame budget must never latch the timestamp model"
        );
    }
    /// The presentations traced in `from..to`.
    pub(super) fn views(&self, from: Instant, to: Instant) -> Vec<View> {
        let views = self.views.lock().unwrap();
        views
            .iter()
            .filter(|view| (from..to).contains(&view.at))
            .copied()
            .collect()
    }
}

impl<S: tracing::Subscriber> Layer<S> for Trace {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == FRAMES {
            let mut view = View::new(Instant::now());
            event.record(&mut view);
            if view.view {
                self.views.lock().unwrap().push(view);
            }
            return;
        }
        let mut interval = Interval::new(Instant::now());
        event.record(&mut interval);
        if interval.feedback {
            self.intervals.lock().unwrap().push(interval);
        } else if interval.latched {
            self.latched.lock().unwrap().get_or_insert(interval.at);
        } else {
            let mut change = CapChange {
                at: Some(interval.at),
                ..CapChange::default()
            };
            event.record(&mut change);
            if change.event {
                self.caps.lock().unwrap().push(change);
            }
        }
    }
}

/// How a case's rate model went from the instant that lowers its pace: its
/// first capture, or a link's limit.
pub(super) struct RateModelRun {
    /// From that instant until the host latched the timestamp model.
    pub(super) latched_after: Option<Duration>,
    /// From the start of the stretch at a pace of `LATCH_PACE` or below the
    /// latch came in: the pace the encoder was asked for, each change timed at
    /// the capture that first asked for it. A capture that waits for credit
    /// can keep the encoder from seeing a pace at all.
    pub(super) latched_in_stretch: Option<Duration>,
    /// The mean sent bitrate over the expected one in the trace intervals at a
    /// pace of `LATCH_PACE` or below: from that instant until the latch, or
    /// the end, and after the latch.
    pub(super) before: Option<f64>,
    pub(super) after: Option<f64>,
}

impl RateModelRun {
    pub(super) fn read(trace: &Trace, probe: &Probe, from: Instant, ended: Instant) -> Self {
        let latched = trace.latched();
        // Each stretch of the pace at `LATCH_PACE` or below, as `start..end`.
        let mut low: Vec<(Instant, Instant)> = Vec::new();
        let mut since = None;
        for (at, pace) in probe.paces.lock().unwrap().iter() {
            match (u64::from(*pace) <= LATCH_PACE, since) {
                (true, None) => since = Some(*at),
                (false, Some(start)) => {
                    low.push((start, *at));
                    since = None;
                }
                _ => {}
            }
        }
        low.extend(since.map(|start| (start, ended)));
        // The stretch the latch came in, if the encoder had been asked for
        // such a pace by then.
        let stretch = latched.and_then(|latched| {
            low.iter()
                .find(|(start, end)| (*start..=*end).contains(&latched))
                .map(|(start, _)| *start)
        });
        let ratio = |intervals: Vec<Interval>| {
            let ratios: Vec<f64> = intervals
                .iter()
                .filter(|interval| interval.pace_fps <= LATCH_PACE && interval.bitrate > 0)
                .map(|interval| interval.sent_bitrate as f64 / interval.bitrate as f64)
                .collect();
            (!ratios.is_empty()).then(|| ratios.iter().sum::<f64>() / ratios.len() as f64)
        };
        // An interval's figures cover the second before it.
        let second = protocol::STATS_INTERVAL;
        let until = latched.unwrap_or(ended);
        Self {
            latched_after: latched.map(|latched| latched.saturating_duration_since(from)),
            latched_in_stretch: latched
                .zip(stretch)
                .map(|(latched, start)| latched.saturating_duration_since(start)),
            before: ratio(trace.between(from + second, until)),
            after: latched.and_then(|latched| ratio(trace.between(latched + second, ended))),
        }
    }
}

impl std::fmt::Display for RateModelRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ratio =
            |ratio: Option<f64>| ratio.map_or_else(|| "-".to_owned(), |r| format!("{r:.2}"));
        let ms = |after: Option<Duration>| after.map(|after| after.as_millis());
        write!(
            f,
            "latched_after_ms={:?} latched_in_low_stretch_ms={:?} sent_over_expected_before={} sent_over_expected_after={}",
            ms(self.latched_after),
            ms(self.latched_in_stretch),
            ratio(self.before),
            ratio(self.after)
        )
    }
}

/// Run one case on its own runtime, every thread of which traces the host's
/// feedback into the case's `Trace`. The cases measure timing, so they never
/// share the machine with one another.
pub(super) fn traced<F: Future<Output = ()>>(case: impl FnOnce(Trace) -> F) {
    traced_with(false, case);
}

/// `traced`, with the viewer's presentations in the trace as well.
pub(super) fn traced_views<F: Future<Output = ()>>(case: impl FnOnce(Trace) -> F) {
    traced_with(true, case);
}

pub(super) fn traced_with<F: Future<Output = ()>>(views: bool, case: impl FnOnce(Trace) -> F) {
    static SERIAL: Mutex<()> = Mutex::new(());
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let trace = Trace::default();
    let mut targets = Targets::new().with_target(FEEDBACK, tracing::Level::DEBUG);
    if views {
        targets = targets.with_target(FRAMES, tracing::Level::TRACE);
    }
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::registry().with(trace.clone().with_filter(targets)),
    );
    let threads = dispatch.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        // The default lasts as long as the thread, and the runtime's threads
        // end with the runtime.
        .on_thread_start(move || std::mem::forget(tracing::dispatcher::set_default(&threads)))
        .build()
        .unwrap();
    tracing::dispatcher::with_default(&dispatch, || runtime.block_on(case(trace)));
}
