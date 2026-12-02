//! The submit thread: it hands VideoToolbox one picture at a time, applies
//! settings between them, and traces the encoder's load.
use super::*;

/// The submit thread: every call on the session, one at a time, until the
/// encoder goes; then it invalidates the session, after which no callback
/// runs. No lock is held across a call.
pub(super) fn serve(owned: SendSession, shared: &Shared) {
    let SendSession { session, keyframe } = owned;
    let mut load = Load::new(Instant::now());
    let mut state = shared.state.lock();
    loop {
        if state.stop {
            break;
        }
        #[cfg(test)]
        if state.held {
            shared.signal.wait(&mut state);
            continue;
        }
        let (rate, fps, job) = (state.rate.take(), state.fps.take(), state.job.take());
        if rate.is_none() && fps.is_none() && job.is_none() {
            shared.signal.wait(&mut state);
            continue;
        }
        if state.failure.is_some() {
            // The session is spent: nothing more is encoded, and `drain`
            // says so.
            if let Some(job) = job {
                state.forget(job.token);
            }
            if std::mem::take(&mut state.c_waiting) {
                MutexGuard::unlocked(&mut state, || shared.waker.wake());
            }
            continue;
        }
        state.in_call = true;
        let token = job.as_ref().map(|job| job.token);
        #[cfg(test)]
        if std::mem::take(&mut state.tear_down) {
            // SAFETY: on this thread, between calls; every later call fails
            // as on a session VideoToolbox tore down itself.
            unsafe { session.invalidate() };
        }
        let (refused, encoded) = MutexGuard::unlocked(&mut state, || {
            // Off the main thread, with no pool of its own: VideoToolbox may
            // autorelease.
            objc2::rc::autoreleasepool(|_| {
                #[cfg(test)]
                let capped = shared.capped;
                #[cfg(not(test))]
                let capped = true;
                if let Some(fps) = fps {
                    expect_fps(&session, fps);
                }
                let refused = rate.and_then(|bitrate| apply(&session, bitrate, capped).err());
                let encoded = job.filter(|_| refused.is_none()).map(|job| {
                    let started = Instant::now();
                    let status = encode_job(&session, &keyframe, &job);
                    (status, started.elapsed())
                });
                (refused, encoded)
            })
        });
        #[cfg(test)]
        if state.park {
            state.parked = true;
            while state.park && !state.stop {
                shared.signal.wait(&mut state);
            }
            state.parked = false;
        }
        state.in_call = false;
        let mut wake = std::mem::take(&mut state.c_waiting);
        let failure = match (refused, encoded) {
            (Some(refused), _) => Some(refused),
            (None, Some((status, _))) if status != 0 => {
                Some(cf::status("hardware video encoding", status))
            }
            (None, Some((_, took))) => {
                load.call(took);
                #[cfg(test)]
                state
                    .probe
                    .calls
                    .push(u32::try_from(took.as_micros()).unwrap_or(u32::MAX));
                None
            }
            (None, None) => None,
        };
        if let Some(failure) = failure {
            // The job never reached VideoToolbox, or VideoToolbox refused it:
            // no callback comes for it.
            if let Some(token) = token {
                state.forget(token);
            }
            state
                .failure
                .get_or_insert_with(|| Failure::Codec(failure.to_string()));
            wake = true;
        }
        if wake {
            MutexGuard::unlocked(&mut state, || shared.waker.wake());
        }
        let now = Instant::now();
        if load.due(now) {
            let gate = std::mem::take(&mut state.gate);
            MutexGuard::unlocked(&mut state, || load.roll(now, gate));
        }
    }
    // A picture never taken goes with the session.
    state.job = None;
    drop(state);
    // SAFETY: after the last call, and once outside a test's `tear_down`;
    // `shared` and the session stay alive until this thread returns.
    unsafe { session.invalidate() };
    let mut state = shared.state.lock();
    state.exited = true;
    shared.signal.notify_all();
}

/// Set the mean bitrate and, when `capped`, its cap, on the submit thread. A
/// session that refuses the cap still holds the mean.
pub(super) fn apply(session: &VTCompressionSession, bitrate: u32, capped: bool) -> Result<()> {
    // SAFETY: static keys.
    unsafe {
        set(
            session,
            kVTCompressionPropertyKey_AverageBitRate,
            &cf::number(i64::from(bitrate)),
        )?;
        if capped {
            let _ = set(
                session,
                kVTCompressionPropertyKey_DataRateLimits,
                &data_rate_limits(bitrate),
            );
        }
    }
    Ok(())
}

/// Set the expected frame rate, on the submit thread: a hint, so a session
/// that refuses it keeps the one it has, and says so in the debug log.
pub(super) fn expect_fps(session: &VTCompressionSession, fps: u32) {
    // SAFETY: a static key.
    let set = set(
        session,
        unsafe { kVTCompressionPropertyKey_ExpectedFrameRate },
        &cf::number(i64::from(fps)),
    );
    if let Err(refused) = set {
        tracing::debug!(
            target: "pb_mapper_desktop::session",
            event = "macos_encoder_fps_refused",
            fps,
            detail = %refused,
        );
    }
}

/// Encode `job`, on the submit thread: its status.
pub(super) fn encode_job(
    session: &VTCompressionSession,
    keyframe: &CFDictionary,
    job: &Job,
) -> i32 {
    let mut flags = VTEncodeInfoFlags(0);
    // SAFETY: an IOSurface-backed picture the session retains while it reads;
    // the token is an opaque number handed back to the callback.
    unsafe {
        session.encode_frame(
            &job.picture,
            CMTime::new(job.pts_us as i64, 1_000_000),
            kCMTimeInvalid,
            job.keyframe.then_some(keyframe),
            job.token as usize as *mut c_void,
            &mut flags,
        )
    }
}

/// Where `macos_encoder_load` goes: with thread C's pacing.
pub(super) const LOAD_TARGET: &str = "pb_mapper_desktop::feedback";

/// Encode calls timed per second.
pub(super) const LOAD_SAMPLES: usize = 256;

/// The submit thread's debug figures, `macos_encoder_load`, after the first
/// call a second or more after the last line: the window's length, how long
/// its encode calls took (p50, p99), which thread C waited out before it
/// had this thread, and the units it encoded; and, from thread C's ticks,
/// those skipped for units in flight (`gate_ticks`), the submits
/// that found this thread busy and left their tick armed
/// (`armed_refusals`), and the most units in flight at a hand-off. Nothing
/// allocated.
pub(super) struct Load {
    pub(super) started: Instant,
    pub(super) calls: [u32; LOAD_SAMPLES],
    pub(super) len: usize,
    pub(super) units: u32,
}

impl Load {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            started: now,
            calls: [0; LOAD_SAMPLES],
            len: 0,
            units: 0,
        }
    }

    /// An encode call that took `took`.
    pub(super) fn call(&mut self, took: Duration) {
        self.units += 1;
        if let Some(slot) = self.calls.get_mut(self.len) {
            *slot = u32::try_from(took.as_micros()).unwrap_or(u32::MAX);
            self.len += 1;
        }
    }

    pub(super) fn due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= Duration::from_secs(1)
    }

    /// Trace the second that ended at `now`, with what thread C counted, and
    /// start the next.
    pub(super) fn roll(&mut self, now: Instant, gate: GateCounts) {
        if tracing::enabled!(target: LOAD_TARGET, tracing::Level::DEBUG) {
            let calls = self.calls.get_mut(..self.len).unwrap_or_default();
            calls.sort_unstable();
            let at = |quantile: usize| {
                calls
                    .get((calls.len() * quantile / 100).min(calls.len().saturating_sub(1)))
                    .copied()
            };
            tracing::debug!(
                target: LOAD_TARGET,
                event = "macos_encoder_load",
                seconds = now.saturating_duration_since(self.started).as_secs_f64(),
                call_p50_us = at(50),
                call_p99_us = at(99),
                units = self.units,
                gate_ticks = gate.full,
                armed_refusals = gate.busy,
                peak_in_flight = gate.peak_in_flight,
            );
        }
        self.started = now;
        self.len = 0;
        self.units = 0;
    }
}

/// The keyframe flag of a VideoToolbox sample: it is a sync sample unless
/// it says it is not.
pub(super) fn sync(sample: &CMSampleBuffer) -> bool {
    // SAFETY: the encoder's sample, read only.
    let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else {
        return true;
    };
    // SAFETY: a sample's attachments are an array of dictionaries.
    let attachments = unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary>>(attachments) };
    let Some(first) = attachments.get(0) else {
        return true;
    };
    // SAFETY: a static key.
    let key = unsafe { kCMSampleAttachmentKey_NotSync };
    !cf::value::<objc2_core_foundation::CFBoolean>(&first, key).is_some_and(|not| not.as_bool())
}
