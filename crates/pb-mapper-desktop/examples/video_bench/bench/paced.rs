//! The paced loop: a step's captures, submits and drains at thread C's pace,
//! and the tally of what they did.
use super::*;

/// The files the access units are written to: raw Annex B, and the
/// length-prefixed clip; and the NV12 pictures the encoder was given.
pub(super) struct Sinks {
    pub(super) output: Option<File>,
    pub(super) dump: Option<BufWriter<File>>,
    pub(super) source: Option<BufWriter<File>>,
}

/// What makes the access units: the encoder alone, or the whole SDK
/// backend around it.
#[expect(
    clippy::large_enum_variant,
    reason = "one per run, built once and held in place"
)]
pub(super) enum Coder {
    Encoder(Encoder),
    Backend(NativeBackend),
}

impl Coder {
    pub(super) fn name(&self) -> &str {
        match self {
            Self::Encoder(encoder) => encoder.name(),
            Self::Backend(_) => "full SDK backend",
        }
    }

    /// The encoder holds a submitted capture it has not output yet.
    pub(super) fn in_flight(&self) -> bool {
        match self {
            Self::Encoder(encoder) => {
                let stats = encoder.statistics();
                stats.submitted > stats.encoded
            }
            Self::Backend(_) => false,
        }
    }

    /// Units submitted and not yet collected.
    pub(super) fn pending(&self) -> usize {
        match self {
            Self::Encoder(encoder) => encoder.pending_len(),
            Self::Backend(backend) => backend.pending_video(),
        }
    }

    /// How soon the loop drains again while units are pending, if
    /// nothing wakes it first: `None` while each output wakes it.
    pub(super) fn drain_poll(&self) -> Option<Duration> {
        match self {
            Self::Encoder(encoder) => encoder.drain_poll(),
            Self::Backend(backend) => backend.drain_poll(),
        }
    }

    /// When the loop needs the encoder again if nothing wakes it first;
    /// `None`: at its next tick.
    pub(super) fn idle_until(&self) -> Option<Instant> {
        match self {
            Self::Encoder(encoder) => encoder.idle_until(None),
            Self::Backend(backend) => backend.capture_idle_until(None),
        }
    }

    /// How often an armed tick is asked again, for a capture that
    /// cannot wake the loop: never for the encoder, whose capture
    /// thread does.
    pub(super) fn capture_poll(&self) -> Option<Duration> {
        match self {
            Self::Encoder(_) => None,
            Self::Backend(backend) => backend.capture_poll(),
        }
    }
}

/// What the run counted, access unit by access unit.
#[derive(Default)]
pub(super) struct Tally {
    /// The bytes each step produced once it settled.
    pub(super) measured: Vec<u64>,
    pub(super) written: u64,
    /// 1 once a keyframe was asked for, at `pending_idr`, until it came.
    pub(super) forced: u32,
    pub(super) pending_idr: Option<Instant>,
    pub(super) keyframes: u32,
    pub(super) max_keyframe: usize,
    pub(super) max_unit: usize,
    /// The backend's figures, counted here; an encoder keeps its own.
    pub(super) backend_stats: Statistics,
    pub(super) context_us: u128,
    pub(super) capture_us: u128,
    pub(super) calls: u64,
    /// Capture calls (a submit, or the backend's `capture_video`), and
    /// those of them that left the tick armed, having found nothing new
    /// or an encoder that had not asked for input yet: the polls a still
    /// or slowly changing desktop, or a serial encoder, costs.
    pub(super) captures: u64,
    pub(super) polls: u64,
    /// The loop's waits, as thread C's, and those an encoder event
    /// ended.
    pub(super) wakes: u64,
    pub(super) woken: u64,
    /// Submits that spent their tick, and from each dated picture's
    /// present to the submit that took it, in milliseconds.
    pub(super) submits: u64,
    pub(super) present_waits: Vec<f64>,
    /// The same wait for the dated pictures presented at least
    /// `HOT_WINDOW` after the dated picture before (the first after a
    /// still spell), and the last dated present.
    pub(super) after_still_waits: Vec<f64>,
    pub(super) last_present: Option<Instant>,
    /// The presents the dated pictures covered beyond one each.
    pub(super) coalesced: u64,
    /// From the start of the paced loop to the first access unit.
    pub(super) first_unit: Option<Duration>,
    /// What the encoder's own calls allocated, and bytes asked for.
    pub(super) encoder_allocations: (u64, u64),
    /// Every encoder call, an empty drain or a submit that took nothing
    /// included: microseconds, and thousands of cycles this thread ran.
    pub(super) encoder_us: f64,
    pub(super) encoder_kcycles: f64,
    /// Each submit that converted a capture, and each drain that returned
    /// a unit: microseconds, and thousands of cycles this thread ran;
    /// and each submit that repeated the last picture, in microseconds.
    pub(super) submit_us: Vec<f64>,
    pub(super) repeat_us: Vec<f64>,
    pub(super) drain_us: Vec<f64>,
    pub(super) submit_kcycles: Vec<f64>,
    pub(super) drain_kcycles: Vec<f64>,
    /// `--gpu-time`'s spans, as the GPU finished them.
    pub(super) gpu: Vec<GpuSpan>,
    /// `--dump-source`'s NV12 pictures written, and the buffer each is
    /// read back into, which `--greys` reads the last of.
    pub(super) sources: u64,
    pub(super) source: Vec<u8>,
    /// The encoded size, as the units give it.
    pub(super) size: Option<(u32, u32)>,
    /// Each unit's dwell in the encoder, submit to output, in
    /// milliseconds (`Encoded::encode_us`).
    pub(super) dwell_ms: Vec<f64>,
    /// When the display presented each unit in the encoder, in order
    /// (`None`: undated), and from each dated present to the drain that
    /// collected its unit, in milliseconds. Driving the encoder only.
    pub(super) in_encoder: std::collections::VecDeque<Option<Instant>>,
    pub(super) present_to_output: Vec<f64>,
    /// The pause probe stalled the encoder, and its next unit must be a
    /// keyframe.
    pub(super) paused: bool,
    pub(super) awaiting_recovery: bool,
    pub(super) first_reported: bool,
    /// `--freeze`: when the page froze, and what was collected since:
    /// units, bytes, refinement repeats among them, and when the last
    /// one came after the freeze.
    pub(super) frozen: Option<Instant>,
    pub(super) still_units: u64,
    pub(super) still_bytes: u64,
    pub(super) still_refined: u64,
    pub(super) last_refined: Option<Duration>,
}

impl Tally {
    /// Count what an encoder call allocated since `before`, and the
    /// time and cycles it took.
    pub(super) fn encoder_calls(&mut self, before: (u64, u64), took: Duration, ran: u64) {
        let after = crate::counting::now();
        self.encoder_allocations.0 += after.0 - before.0;
        self.encoder_allocations.1 += after.1 - before.1;
        self.encoder_us += took.as_secs_f64() * 1e6;
        self.encoder_kcycles += ran as f64 / 1e3;
    }

    /// One access unit of `step`: the recovery check, the statistics, the
    /// files, and the first unit's line.
    pub(super) fn record(
        &mut self,
        frame: &Encoded,
        step: usize,
        step_start: Instant,
        sinks: &mut Sinks,
        pause_ms: u64,
    ) -> Result {
        if self.awaiting_recovery {
            if !frame.keyframe {
                return Err("expired GPU output leaked dependent video".into());
            }
            println!("pause_recovery_keyframe=true pause_ms={pause_ms}");
            self.awaiting_recovery = false;
        }
        self.dwell_ms.push(f64::from(frame.encode_us) / 1e3);
        self.size = Some((frame.width, frame.height));
        self.backend_stats.encoded += 1;
        self.backend_stats.unique_encoded += u64::from(!frame.duplicate);
        self.backend_stats.bytes += frame.bytes.len() as u64;
        self.backend_stats.gop = frame.gop;
        if step_start.elapsed() >= SETTLE {
            self.measured[step] += frame.bytes.len() as u64;
        }
        self.max_unit = self.max_unit.max(frame.bytes.len());
        if frame.keyframe {
            self.keyframes += 1;
            self.max_keyframe = self.max_keyframe.max(frame.bytes.len());
            if let Some(request) = self.pending_idr.take() {
                println!(
                    "forced_keyframe_ms={:.3}",
                    request.elapsed().as_secs_f64() * 1000.0
                );
            }
        }
        if let Some(frozen) = self.frozen {
            // Its index in `--output`, as `written` counts it below.
            let since = frozen.elapsed();
            println!(
                "still_unit unit={} ms={:.1} bytes={} duplicate={} keyframe={} refined={} qp={}",
                self.written,
                since.as_secs_f64() * 1e3,
                frame.bytes.len(),
                frame.duplicate,
                frame.keyframe,
                frame.refined,
                or_none(frame.qp),
            );
            self.still_units += 1;
            self.still_bytes += frame.bytes.len() as u64;
            if frame.refined {
                self.still_refined += 1;
                self.last_refined = Some(since);
            }
        }
        if let Some(file) = &mut sinks.output {
            file.write_all(&frame.bytes)?;
        }
        if let Some(file) = &mut sinks.dump {
            file.write_all(&u32::try_from(frame.bytes.len())?.to_be_bytes())?;
            file.write_all(&frame.bytes)?;
        }
        if !self.first_reported {
            println!(
                "first_access_unit={} keyframe={} size={}x{}",
                frame.bytes.len(),
                frame.keyframe,
                frame.width,
                frame.height
            );
            self.first_reported = true;
        }
        self.written += 1;
        Ok(())
    }
}

/// What the paced loop runs with.
pub(super) struct Run<'a> {
    pub(super) rates: &'a Rates,
    pub(super) limits: &'a Limits,
    pub(super) steps: &'a [u32],
    /// What the encoder's event watcher wakes.
    pub(super) wake: &'a EncoderWake,
    pub(super) start: Instant,
    /// `--freeze`: how long before the end the scrolling page freezes,
    /// and what freezes it.
    pub(super) freeze: Option<(Duration, &'a AtomicBool)>,
}

/// Each step runs the run's seconds at its pace, as the host's capture
/// worker paces: a submission on each tick, every ready unit drained in
/// between, until `--frames` units are out. A tick whose capture found
/// nothing new stays armed, as thread C keeps it: the encoder's capture
/// thread wakes the loop for the next picture, and the encoder names
/// when it needs the loop otherwise (`idle_until`); a pulled capture is
/// asked again every `DRAIN_POLL` within `HOT_WINDOW` of the last new
/// picture or while the encoder holds units, and once a period
/// otherwise. A tick whose submit waits for the encoder's input request
/// is asked again as the request wakes the loop, or at the encoder's
/// `idle_until`.
pub(super) fn paced(
    run: &Run<'_>,
    coder: &mut Coder,
    sinks: &mut Sinks,
    tally: &mut Tally,
) -> Result {
    let Run {
        rates,
        limits,
        steps,
        wake,
        start,
        freeze,
    } = *run;
    let mut current_bitrate = limits.bitrate;
    let mut pacer = Pacer::new(rates.fps, start);
    for (step, &pace) in steps.iter().enumerate() {
        let step_start = Instant::now();
        pacer.set_pace(pace, step_start);
        // An armed tick's next poll, for a pulled capture, and until when
        // polls come at its poll interval.
        let mut poll_due: Option<Instant> = None;
        let mut hot_until = step_start;
        while step_start.elapsed() < Duration::from_secs(rates.seconds)
            && limits.frames.is_none_or(|frames| tally.written < frames)
        {
            if limits.pause_ms != 0
                && !tally.paused
                && start.elapsed() > Duration::from_secs(1)
                && coder.in_flight()
            {
                // Deliberately expire an outstanding GPU output, as a long
                // stall can do. The next exported frame must be independent.
                std::thread::sleep(Duration::from_millis(limits.pause_ms));
                tally.paused = true;
                tally.awaiting_recovery = true;
            }
            if rates.paces.is_none() && start.elapsed() > Duration::from_secs(2) {
                current_bitrate = limits.bitrate.min(12_000_000);
            }
            if let Some((before_end, frozen)) = freeze
                && tally.frozen.is_none()
                && step_start.elapsed() + before_end >= Duration::from_secs(rates.seconds)
            {
                frozen.store(true, Ordering::Release);
                tally.frozen = Some(Instant::now());
                println!("frozen_after_units={}", tally.written);
            }
            let rate = VideoRate {
                bitrate: current_bitrate,
                pace_fps: pace,
            };
            let now = Instant::now();
            let tick = pacer.due(now)
                && poll_due.is_none_or(|due| now >= due)
                && coder.idle_until().is_none_or(|until| now >= until);
            let force = tick && tally.forced == 0 && start.elapsed() > Duration::from_millis(1500);
            if force {
                tally.forced = 1;
                tally.pending_idr = Some(now);
            }
            let mut ready = Vec::new();
            // Whether the tick's capture spent it, and when the display
            // presented the picture it submitted.
            let (spent, presented) = match coder {
                Coder::Encoder(encoder) => {
                    encoder.set_rate(rate)?;
                    loop {
                        let (before, at, ran) =
                            (crate::counting::now(), Instant::now(), thread_cycles());
                        let frame = encoder.drain()?;
                        let (took, ran) = (at.elapsed(), thread_cycles() - ran);
                        tally.encoder_calls(before, took, ran);
                        let Some(frame) = frame else {
                            break;
                        };
                        tally.drain_us.push(took.as_secs_f64() * 1e6);
                        tally.drain_kcycles.push(ran as f64 / 1e3);
                        // Units come out in the order they went in.
                        if let Some(Some(presented)) = tally.in_encoder.pop_front() {
                            let waited = Instant::now().saturating_duration_since(presented);
                            tally.present_to_output.push(waited.as_secs_f64() * 1e3);
                        }
                        ready.push(frame);
                    }
                    if tick {
                        let (before, at, ran) =
                            (crate::counting::now(), Instant::now(), thread_cycles());
                        let outcome = encoder.submit(force)?;
                        let (took, ran) = (at.elapsed(), thread_cycles() - ran);
                        tally.encoder_calls(before, took, ran);
                        // A refinement repeat is a sample too, which
                        // leaves the tick armed.
                        if outcome.submitted() {
                            if encoder.repeated() {
                                tally.repeat_us.push(took.as_secs_f64() * 1e6);
                            } else {
                                tally.submit_us.push(took.as_secs_f64() * 1e6);
                                tally.submit_kcycles.push(ran as f64 / 1e3);
                            }
                            tally
                                .in_encoder
                                .push_back(encoder.presented().map(|presented| presented.at));
                            // After the timed call: the read-back waits
                            // for the GPU.
                            if (sinks.source.is_some() || limits.greys)
                                && encoder.source_nv12(&mut tally.source)?
                                && let Some(file) = &mut sinks.source
                            {
                                file.write_all(&tally.source)?;
                                tally.sources += 1;
                            }
                        }
                        // Untimed: what the GPU has finished so far.
                        encoder.gpu_times(&mut tally.gpu);
                        (outcome.spends_tick(), encoder.presented())
                    } else {
                        (false, None)
                    }
                }
                Coder::Backend(backend) => {
                    let before = Instant::now();
                    let context = backend.context()?;
                    tally.context_us += before.elapsed().as_micros();
                    let before = Instant::now();
                    let frame = if tick {
                        backend.capture_video(&context, rates.codec, force, rate)?
                    } else {
                        backend.drain_video(&context, Duration::ZERO)?
                    };
                    tally.capture_us += before.elapsed().as_micros();
                    tally.calls += 1;
                    ready.extend(frame.map(|frame| Encoded {
                        codec: frame.format.codec,
                        bytes: frame.bytes,
                        width: frame.format.width,
                        height: frame.format.height,
                        keyframe: frame.format.keyframe,
                        duplicate: frame.format.duplicate,
                        // The backend says neither.
                        refined: false,
                        qp: None,
                        pts_us: frame.format.pts_us,
                        encode_us: frame.format.encode_us,
                        gop: frame.format.gop,
                    }));
                    let spent = tick && backend.submitted_video();
                    (spent, backend.submitted_picture().filter(|_| spent))
                }
            };
            // As thread C: a new picture this round collected makes the
            // desktop active before an armed tick's next poll is chosen.
            for frame in ready {
                if !frame.duplicate {
                    hot_until = Instant::now() + HOT_WINDOW;
                }
                if tally.first_unit.is_none() {
                    tally.first_unit = Some(start.elapsed());
                }
                tally.record(&frame, step, step_start, sinks, limits.pause_ms)?;
            }
            if tick {
                tally.captures += 1;
                if spent {
                    tally.submits += 1;
                    if let Some(presented) = presented {
                        let waited = now.saturating_duration_since(presented.at);
                        tally.present_waits.push(waited.as_secs_f64() * 1e3);
                        tally.coalesced += u64::from(presented.presents.saturating_sub(1));
                        let after_still = tally.last_present.is_none_or(|last| {
                            presented.at.saturating_duration_since(last) >= HOT_WINDOW
                        });
                        if after_still {
                            tally.after_still_waits.push(waited.as_secs_f64() * 1e3);
                        }
                        tally.last_present = Some(presented.at);
                    }
                    // As thread C: a dated picture anchors the next tick,
                    // unless the grid is the arm measured.
                    pacer.consume(
                        now,
                        presented
                            .filter(|_| !limits.grid)
                            .map(|presented| (presented.at, presented.presents)),
                    );
                    poll_due = None;
                } else {
                    tally.polls += 1;
                    let done = Instant::now();
                    // As thread C: a source that names when it needs the
                    // loop, or wakes it, is not polled.
                    poll_due = coder
                        .idle_until()
                        .is_none()
                        .then(|| coder.capture_poll())
                        .flatten()
                        .map(|poll| {
                            if done < hot_until || coder.pending() > 0 {
                                done + poll
                            } else {
                                done + poll.max(pacer.period())
                            }
                        });
                }
            }
            // Wait as thread C waits: for the next tick or armed poll, a
            // polled encoder's next drain while it holds units, at most a
            // context check, or the encoder's wake.
            let now = Instant::now();
            let earliest = pacer.earliest();
            let mut next = poll_due.map_or(earliest, |due| due.max(earliest));
            if let Some(until) = coder.idle_until() {
                next = next.max(until);
            }
            if coder.pending() > 0
                && let Some(drain) = coder.drain_poll()
            {
                let drain = if limits.backend { limits.poll } else { drain };
                next = next.min(now + drain);
            }
            let woken = wake.wait(next.min(now + CONTEXT_CHECK_INTERVAL))?;
            tally.wakes += 1;
            tally.woken += u64::from(woken);
        }
    }
    Ok(())
}
