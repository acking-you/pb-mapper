//! A deterministic closed loop of one host session's QoS controller and
//! credit ledger, as `session.rs` wires them, around a simulated encoder, a
//! FIFO bottleneck and a viewer that receipts every unit and echoes every
//! probe. Time is virtual, so a case runs in milliseconds and the same every
//! time. The encoders: one that budgets per frame and follows a new bitrate
//! at once, one whose rate trails the bitrate it is given (a VBV), one that
//! budgets per second of presentation time, and a still picture. The link:
//! its rate, its delay each way, and stalls that hold both directions, each
//! scheduled over time.
//!
//! The slow-link suite (`slow_link.rs`) runs the real session over a relay
//! and TLS; this loop carries the controller's logic, and the cases the suite
//! cannot shape deterministically.

use super::*;
use crate::credit::CreditLedger;
use std::{cmp::Reverse, collections::BinaryHeap};

/// Virtual microseconds since the session began.
type Us = u64;

const MS: Us = 1_000;
const S: Us = 1_000_000;
/// A link with no limit carries this.
const UNLIMITED_BPS: u64 = 1_000_000_000;
/// The synthetic encoder's latency, as the slow-link suite's.
const ENCODE: Us = 8 * MS;
/// A probe's size on the wire.
const PROBE_BYTES: u64 = 64;
/// The viewer's clock: its arrival times are this far from the host's.
const VIEWER_OFFSET: Us = 7 * S;
/// Capture waits while this many units wait for credit, as thread C does.
const HANDOFF_WAITING: usize = 2;

/// How the encoder sizes each picture.
#[derive(Clone, Copy, Debug)]
pub(super) enum Encoder {
    /// `encoder_bps / nominal` a frame, at once; an IDR `idr` times that.
    PerFrame { idr: f64 },
    /// The same, at a rate that trails `encoder_bps` with this time
    /// constant, as a VBV does.
    Lagging { tau: Us, idr: f64 },
    /// `encoder_bps` over the time since the previous picture.
    PerSecond { idr: f64 },
    /// A still picture: a few hundred bytes a frame, whatever the bitrate.
    Still,
    /// Per frame, as `PerFrame`, but never below this many bytes: an encoder
    /// at the moving picture's content floor.
    Floor { bytes: u64 },
}

/// What the link does from an instant on.
#[derive(Clone, Copy, Debug)]
pub(super) enum Change {
    /// The bottleneck's rate toward the viewer, in bit/s; 0 is unlimited.
    Rate(u64),
    /// The delay each way, in ms.
    Delay { forward: Us, reverse: Us },
    /// Nothing crosses either way for this long, then all of it at once.
    Stall(Us),
    /// The picture changes: the encoder sizes it so from now on.
    Picture(Encoder),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Event {
    Capture,
    Encoded { idr: bool, bytes: u64 },
    UnitArrived { seq: u64, bytes: u64 },
    ProbeArrived { nonce: u64 },
    Receipt { seq: u64, at_us: u64 },
    Echo { nonce: u64, at_us: u64 },
    Tick,
    Wake,
}

/// A unit waiting for credit.
#[derive(Clone, Copy, Debug)]
struct Waiting {
    idr: bool,
    bytes: u64,
    ready: Us,
}

/// One second of the run, as the trace would show it at its end.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Second {
    pub pace: u32,
    pub pace_min: u32,
    pub bpf: f64,
    pub expected_bps: u64,
    pub encoder_bps: u32,
    pub rate_fps: Option<u32>,
    pub rebase: Option<Duration>,
    pub cuts: u64,
    /// Units the viewer read in the second.
    pub received: u32,
    /// The bits the viewer read in the second.
    pub received_bits: u64,
    /// The longest a unit read in the second waited at the bottleneck,
    /// stalls included.
    pub queue_max: Duration,
    pub clamped: bool,
}

pub(super) struct Sim {
    t0: Instant,
    now: Us,
    pub qos: Qos,
    credit: CreditLedger,
    one_way: bool,
    encoder: Encoder,
    nominal: u32,
    /// The lagging encoder's rate.
    lagged_bps: f64,
    last_capture: Option<Us>,
    idr_due: bool,
    idr_every: Option<Us>,
    next_idr: Us,
    handoff: VecDeque<Waiting>,
    blocked: bool,
    produced: ProducedSnapshot,
    events: BinaryHeap<Reverse<(Us, u64, Event)>>,
    serial: u64,
    /// When B-send is woken next, if it waits for credit or a probe.
    wake: Option<Us>,
    /// What the link does from when, in order.
    changes: Vec<(Us, Change)>,
    rate_bps: u64,
    forward: Us,
    reverse: Us,
    stalls: Vec<(Us, Us)>,
    /// When the bottleneck is free, and the last arrival each way.
    free: Us,
    last_forward: Us,
    last_reverse: Us,
    /// The units in flight on the bottleneck: when each entered it.
    entered: VecDeque<(u64, Us)>,
    pub seconds: Vec<Second>,
    current: Second,
}
impl Sim {
    /// A Balanced H.264 session at 1080p60 over a link `rtt_ms` long, with
    /// arrival times when `one_way`.
    pub fn new(encoder: Encoder, rtt_ms: Us, one_way: bool) -> Self {
        Self::with(
            encoder,
            rtt_ms,
            one_way,
            QualityPreset::Balanced,
            RateModel::Nominal,
        )
    }

    pub fn with(
        encoder: Encoder,
        rtt_ms: Us,
        one_way: bool,
        quality: QualityPreset,
        rate_model: RateModel,
    ) -> Self {
        Self::build(encoder, rtt_ms, one_way, quality, rate_model, None)
    }

    /// `new`, for a session a closed Balanced session's `bpf` at 1080p, just
    /// ended, starts from (`ClosingRate`).
    pub fn after_closing(encoder: Encoder, rtt_ms: Us, one_way: bool, bpf: f64) -> Self {
        let record = ClosingRate {
            preset: QualityPreset::Balanced,
            bpf,
            ended: Instant::now(),
            ended_unix_ms: pb_mapper_core::time::unix_millis(),
        };
        Self::build(
            encoder,
            rtt_ms,
            one_way,
            QualityPreset::Balanced,
            RateModel::Nominal,
            Some(record),
        )
    }

    fn build(
        encoder: Encoder,
        rtt_ms: Us,
        one_way: bool,
        quality: QualityPreset,
        rate_model: RateModel,
        previous: Option<ClosingRate>,
    ) -> Self {
        let t0 = Instant::now();
        let limits = VideoLimits {
            max_width: 1920,
            max_height: 1080,
            max_fps: 60,
        };
        let mut qos = Qos::new(
            limits,
            VideoCodec::H264,
            quality,
            false,
            rate_model,
            previous,
            t0,
        );
        if one_way {
            qos.use_one_way();
        }
        let mut sim = Self {
            t0,
            now: 0,
            qos,
            credit: CreditLedger::new(t0, one_way),
            one_way,
            encoder,
            nominal: limits.max_fps,
            lagged_bps: 0.0,
            last_capture: None,
            idr_due: true,
            idr_every: None,
            next_idr: 0,
            handoff: VecDeque::new(),
            blocked: false,
            produced: ProducedSnapshot::default(),
            events: BinaryHeap::new(),
            serial: 0,
            wake: None,
            changes: Vec::new(),
            rate_bps: UNLIMITED_BPS,
            forward: rtt_ms * MS / 2,
            reverse: rtt_ms * MS / 2,
            stalls: Vec::new(),
            free: 0,
            last_forward: 0,
            last_reverse: 0,
            entered: VecDeque::new(),
            seconds: Vec::new(),
            current: Second {
                pace_min: u32::MAX,
                ..Second::default()
            },
        };
        sim.lagged_bps = f64::from(sim.qos.targets(t0).encoder_bps);
        // The first probe goes out before anything is captured.
        sim.probe();
        sim.at(ENCODE, Event::Capture);
        sim.at(QOS_TICK.as_micros() as Us, Event::Tick);
        sim
    }

    /// An IDR every `every`, besides the first.
    pub fn idr_every(&mut self, every: Us) {
        self.idr_every = Some(every);
        self.next_idr = every;
    }

    /// `change` at `at_s` seconds in.
    pub fn change(&mut self, at: Us, change: Change) {
        self.changes.push((at, change));
        self.changes.sort_by_key(|(at, _)| *at);
    }

    fn instant(&self, at: Us) -> Instant {
        self.t0 + Duration::from_micros(at)
    }

    fn at(&mut self, at: Us, event: Event) {
        self.serial += 1;
        self.events.push(Reverse((at, self.serial, event)));
    }

    /// Wake B-send at `at`, unless it is woken sooner.
    fn wake_at(&mut self, at: Us) {
        if self.wake.is_none_or(|wake| at < wake) {
            self.wake = Some(at);
            self.at(at, Event::Wake);
        }
    }

    /// Run until `until` seconds in.
    pub fn run(&mut self, until_s: u64) {
        let until = until_s * S;
        while let Some(Reverse((at, serial, event))) = self.events.pop() {
            if at > until {
                self.events.push(Reverse((at, serial, event)));
                break;
            }
            // A wake a sooner one replaced is stale: the sooner one is due.
            if event == Event::Wake && self.wake == Some(at) {
                self.wake = None;
            }
            self.apply_changes(at);
            self.close_seconds(at);
            self.now = at;
            self.handle(event);
            self.send();
        }
        self.close_seconds(until);
        self.now = until;
    }

    fn apply_changes(&mut self, at: Us) {
        while let Some(&(when, change)) = self.changes.first()
            && when <= at
        {
            self.changes.remove(0);
            match change {
                Change::Rate(bps) => {
                    self.rate_bps = if bps == 0 { UNLIMITED_BPS } else { bps };
                }
                Change::Delay { forward, reverse } => {
                    self.forward = forward * MS;
                    self.reverse = reverse * MS;
                }
                Change::Stall(length) => self.stalls.push((when, when + length)),
                Change::Picture(encoder) => self.encoder = encoder,
            }
        }
    }

    /// Close every whole second up to `at`.
    fn close_seconds(&mut self, at: Us) {
        while at >= (self.seconds.len() as Us + 1) * S {
            let end = self.instant((self.seconds.len() as Us + 1) * S);
            let view = self.qos.view(end);
            let receipts = self.qos.receipt_view(end);
            let mut second = self.current;
            second.pace = view.pace_fps;
            second.bpf = self.qos.bpf;
            second.expected_bps = view.expected_bps;
            second.encoder_bps = view.encoder_bps;
            second.rate_fps = view.rate_fps;
            second.rebase = view.rebase;
            second.cuts = receipts.cuts;
            if second.pace_min == u32::MAX {
                second.pace_min = view.pace_fps;
            }
            self.seconds.push(second);
            self.current = Second {
                pace_min: u32::MAX,
                ..Second::default()
            };
        }
    }

    /// Where a stall holds what would cross at `at`: its end.
    fn stalled(&self, at: Us) -> Us {
        self.stalls
            .iter()
            .find(|(from, to)| (*from..*to).contains(&at))
            .map_or(at, |(_, to)| *to)
    }

    /// `bytes` enter the bottleneck now; when they reach the viewer.
    fn forward_arrival(&mut self, bytes: u64) -> Us {
        let start = self.stalled(self.now.max(self.free));
        let transfer = bytes * 8 * S / self.rate_bps.max(1);
        self.free = start + transfer;
        let arrival = self
            .stalled(self.free + self.forward)
            .max(self.last_forward);
        self.last_forward = arrival;
        arrival
    }

    /// A message the viewer writes now; when it reaches the host.
    fn reverse_arrival(&mut self, sent: Us) -> Us {
        let arrival = self.stalled(sent + self.reverse).max(self.last_reverse);
        self.last_reverse = arrival;
        arrival
    }

    fn viewer_us(at: Us) -> u64 {
        at + VIEWER_OFFSET
    }

    fn handle(&mut self, event: Event) {
        let now = self.instant(self.now);
        match event {
            Event::Capture => self.capture(),
            Event::Encoded { idr, bytes } => self.handoff.push_back(Waiting {
                idr,
                bytes,
                ready: self.now,
            }),
            Event::UnitArrived { seq, bytes } => {
                let entered = self
                    .entered
                    .iter()
                    .position(|(unit, _)| *unit == seq)
                    .and_then(|index| self.entered.remove(index));
                if let Some((_, entered)) = entered {
                    let queue =
                        Duration::from_micros(self.now.saturating_sub(entered + self.forward));
                    self.current.queue_max = self.current.queue_max.max(queue);
                }
                self.current.received += 1;
                self.current.received_bits += bytes * 8;
                let at_us = Self::viewer_us(self.now);
                let back = self.reverse_arrival(self.now);
                self.at(back, Event::Receipt { seq, at_us });
            }
            Event::ProbeArrived { nonce } => {
                let at_us = Self::viewer_us(self.now);
                let back = self.reverse_arrival(self.now);
                self.at(back, Event::Echo { nonce, at_us });
            }
            Event::Receipt { seq, at_us } => {
                // As `Session::handle` does for `Received`.
                let at_us = self.one_way.then_some(at_us);
                let Ok(receipt) = self.credit.on_receipt(seq, now, at_us) else {
                    panic!("a receipt ahead of what was sent");
                };
                let blocked = std::mem::take(&mut self.blocked);
                self.qos.on_receipt(receipt, blocked, now);
            }
            Event::Echo { nonce, at_us } => {
                // As `Session::handle` does for `ProbeEcho`.
                let (base, sent, floor_gap) = (
                    self.qos.base_rtt(),
                    self.qos.probe_sent_at(nonce),
                    self.qos.floor_gap(),
                );
                self.credit.set_floor_gap(floor_gap);
                let forward = sent
                    .filter(|_| self.one_way)
                    .and_then(|sent| self.credit.probe_queue(at_us, sent, now));
                let ack_queue = base.map(|base| self.credit.ack_queue(base, now));
                self.qos.on_probe_echo(nonce, now, forward, ack_queue);
            }
            Event::Tick => {
                let view = self.credit.view();
                self.qos.tick(now, &view, self.produced);
                self.at(self.now + QOS_TICK.as_micros() as Us, Event::Tick);
            }
            Event::Wake => {}
        }
        // As `Session::update_qos` does after every change.
        let (generation, rebase) = self.qos.rebase_state();
        self.credit.set_rebase(generation, rebase);
    }

    /// Thread C: one picture a period, unless units wait for credit.
    fn capture(&mut self) {
        let now = self.instant(self.now);
        let targets = self.qos.targets(now);
        let pace = targets.pace_fps.max(1);
        self.current.pace_min = self.current.pace_min.min(pace);
        self.at(self.now + S / Us::from(pace), Event::Capture);
        if self.handoff.len() >= HANDOFF_WAITING {
            return;
        }
        if self.idr_every.is_some_and(|_| self.now >= self.next_idr) {
            self.idr_due = true;
            self.next_idr += self.idr_every.unwrap_or(S);
        }
        let idr = std::mem::take(&mut self.idr_due);
        let encoder_bps = f64::from(targets.encoder_bps);
        let gap = self
            .last_capture
            .replace(self.now)
            .map_or(S / Us::from(self.nominal), |last| self.now - last)
            .min(S);
        let per_frame = |bps: f64| bps / f64::from(self.nominal) / 8.0;
        let (bytes, idr_factor) = match self.encoder {
            Encoder::PerFrame { idr } => (per_frame(encoder_bps), idr),
            Encoder::Lagging { tau, idr } => {
                let weight = 1.0 - (-(gap as f64) / tau as f64).exp();
                self.lagged_bps += (encoder_bps - self.lagged_bps) * weight;
                (per_frame(self.lagged_bps), idr)
            }
            Encoder::PerSecond { idr } => (encoder_bps * gap as f64 / S as f64 / 8.0, idr),
            Encoder::Still => (300.0, 1.0),
            Encoder::Floor { bytes } => (per_frame(encoder_bps).max(bytes as f64), 4.0),
        };
        let bytes = if idr { bytes * idr_factor } else { bytes }.max(256.0) as u64;
        let still = matches!(self.encoder, Encoder::Still);
        let produced = &mut self.produced;
        produced.frames += 1;
        produced.unique += u64::from(!still || idr);
        if idr {
            produced.keyframes += 1;
        } else {
            produced.non_idr_frames += 1;
            produced.non_idr_bytes += bytes;
        }
        self.at(self.now + ENCODE, Event::Encoded { idr, bytes });
    }

    fn probe(&mut self) {
        let now = self.instant(self.now);
        let Some(nonce) = self.qos.probe_due(now) else {
            return;
        };
        let tainted = self.credit.idr_inflight().is_some();
        self.qos.probe_sent(nonce, now, tainted);
        let arrival = self.forward_arrival(PROBE_BYTES);
        self.at(arrival, Event::ProbeArrived { nonce });
    }

    /// B-send: a probe if due, then every unit credit admits, as
    /// `Session::admissible` judges them.
    fn send(&mut self) {
        let now = self.instant(self.now);
        self.probe();
        if let Some(due) = self.qos.probe_due_at(now) {
            let due = due.saturating_duration_since(self.t0).as_micros() as Us;
            if due > self.now {
                self.wake_at(due);
            }
        }
        while let Some(head) = self.handoff.front().copied() {
            if !head.idr
                && self.credit.idr_inflight().is_none()
                && self.now.saturating_sub(head.ready)
                    > crate::outgoing::OUTGOING_MAX_AGE.as_micros() as Us
            {
                self.handoff.clear();
                self.idr_due = true;
                break;
            }
            let (pace, expected, base, clamp) = (
                self.qos.pace_fps(now),
                self.qos.expected_bps(now),
                self.qos.base_rtt(),
                self.qos.clamp_rate(now),
            );
            let window = self
                .credit
                .window(VideoCodec::H264, pace, expected, base, clamp, now);
            self.current.clamped |= window.clamped;
            let len = head.bytes as usize;
            if !self.credit.fits(len, head.idr, &window) {
                if window.clamped && self.credit.idr_inflight().is_none() {
                    self.blocked = true;
                }
                self.wake_at(self.now + 20 * MS);
                return;
            }
            self.handoff.pop_front();
            let seq = self.credit.book(len, head.idr, now);
            self.entered.push_back((seq, self.now));
            let arrival = self.forward_arrival(head.bytes);
            self.at(
                arrival,
                Event::UnitArrived {
                    seq,
                    bytes: head.bytes,
                },
            );
        }
    }

    /// Every second of the run, one a line, for `--nocapture`.
    pub fn dump(&self, case: &str) {
        for (index, second) in self.seconds.iter().enumerate() {
            println!(
                "{case} s={} pace={} pace_min={} rate_fps={:?} bpf={:.0} expected={} encoder={} cuts={} rebase={:?} received={} received_kbit={} queue_max_ms={} clamped={}",
                index + 1,
                second.pace,
                second.pace_min,
                second.rate_fps,
                second.bpf,
                second.expected_bps,
                second.encoder_bps,
                second.cuts,
                second.rebase,
                second.received,
                second.received_bits / 1000,
                second.queue_max.as_millis(),
                second.clamped,
            );
        }
    }

    /// The seconds `from..to` of the run.
    pub fn span(&self, from: u64, to: u64) -> &[Second] {
        let to = (to as usize).min(self.seconds.len());
        self.seconds.get(from as usize..to).unwrap_or(&[])
    }

    /// The first second at or after `from` that `found` accepts.
    pub fn first(&self, from: u64, found: impl Fn(&Second) -> bool) -> Option<u64> {
        self.seconds
            .iter()
            .enumerate()
            .skip(from as usize)
            .find(|(_, second)| found(second))
            .map(|(index, _)| index as u64)
    }
}

/// Balanced's start, maximum and floor at 1080p, in bits per frame.
const START: f64 = 66_667.0;
const MAX: f64 = 133_333.0;
const FLOOR: f64 = 16_667.0;
/// Balanced's start at 60 FPS.
const START_BPS: u64 = 4_000_000;

fn typical() -> Encoder {
    Encoder::PerFrame { idr: 4.0 }
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0), |(sum, count), value| (sum + value, count + 1));
    sum / f64::from(count.max(1))
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

mod encoders;
mod links;
