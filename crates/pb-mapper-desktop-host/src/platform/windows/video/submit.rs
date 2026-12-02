//! Submitting a picture: a fresh one the capture thread converted, or a
//! repeat of the last (liveness, a keyframe, a refinement), in a free sample
//! of the pool, once the encoder asked for input.
use super::*;

/// A free sample of `allocator`'s pool; `None` while the encoder holds
/// them all.
pub(super) fn allocate(allocator: &IMFVideoSampleAllocatorEx) -> Result<Option<Sample>> {
    match unsafe { allocator.AllocateSample() } {
        Ok(sample) => Sample::new(sample).map(Some),
        Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => Ok(None),
        Err(e) => Err(error(e)),
    }
}

/// A sample time in microseconds since `created` for a picture of `at`,
/// later than the `last` one.
pub(super) fn sample_time(at: Instant, created: Instant, last: Option<u64>) -> u64 {
    let pts_us =
        u64::try_from(at.saturating_duration_since(created).as_micros()).unwrap_or(u64::MAX);
    last.map_or(pts_us, |last| pts_us.max(last.saturating_add(1)))
}

impl Encoder {
    /// Submit at most one sample: the new picture the capture thread
    /// published, or the last one again; the caller paces, and this never
    /// waits. Call `drain` first, which collects the encoder's output and,
    /// when they are polled, its input requests. Submits nothing while the
    /// encoder has no room (`Full`: `MAX_IN_FLIGHT`, or no free sample,
    /// before anything is taken), before it asks for input (`Waiting`), or
    /// when nothing is worth sending yet (`Unchanged`): the capture thread
    /// is then armed, and wakes the caller for the next picture. A
    /// refinement repeat (`Refined`) leaves it armed too. A picture
    /// the capture thread published that waited (the caller skipped ticks
    /// or paused, or a repeat went first) goes only once the thread, armed
    /// again, found nothing newer behind it. A requested keyframe stays
    /// requested until a sample carries it. A failure the capture thread
    /// published (the desktop switched, say) fails this and every later
    /// submit.
    pub fn submit(&mut self, force_keyframe: bool) -> Result<Submit> {
        self.check_thread()?;
        self.presented = None;
        self.waiting = None;
        self.repeated = false;
        self.force_keyframe |= force_keyframe;
        self.capture.failed()?;
        if self.pending.len() >= MAX_IN_FLIGHT {
            // A full encoder spends the tick, for a caller that does not
            // stop at `pending_len` first as thread C does: the next present
            // waits in DXGI for the next arming.
            self.capture.disarm();
            return Ok(Submit::Full);
        }
        if !self.codec.wants_input() {
            self.waiting = Some(Instant::now());
            self.stats.waiting += 1;
            // The capture thread converts the next present meanwhile, for
            // the request to take at once.
            self.arm(false)?;
            return Ok(Submit::Waiting);
        }
        let (sample, fresh, refine) = match self.take()? {
            Taken::Picture(Picture { sample, fresh }) => (sample, Some(fresh), false),
            Taken::Repeat { sample, refine } => (sample, None, refine),
            Taken::Unchanged => return Ok(Submit::Unchanged),
            Taken::Full => return Ok(Submit::Full),
        };
        self.starved = false;
        self.repeated = fresh.is_none();
        let now = Instant::now();
        // A new picture's sample time is when the display presented it, so
        // durations follow the display's cadence rather than the ticks'; a
        // repeat's is now. Strictly increasing either way.
        let presented = fresh.as_ref().and_then(|fresh| fresh.at);
        let pts_us = sample_time(presented.unwrap_or(now), self.created, self.last_pts_us);
        // Variable frame rate: a sample lasts the real interval since the
        // previous one, while MF_MT_FRAME_RATE stays nominal. Pace changes
        // therefore never touch the media type or rebuild the encoder.
        let duration = self.last_pts_us.map_or(self.frame_period(), |last| {
            Duration::from_micros(pts_us - last).clamp(self.frame_period(), Duration::from_secs(1))
        });
        unsafe {
            sample
                .sample
                .SetSampleTime((pts_us * 10) as i64)
                .map_err(error)?;
            sample
                .sample
                .SetSampleDuration((duration.as_nanos() / 100) as i64)
                .map_err(error)?;
        }
        if self.force_keyframe {
            self.codec
                .property(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32))
                .map_err(|failure| self.codec_failed(failure))?;
        }
        unsafe {
            self.codec
                .transform
                .ProcessInput(self.codec.input_id, &sample.sample, 0)
                .map_err(|failure| self.codec_failed(error(failure)))?;
        }
        self.codec.input_taken();
        self.last = Some(sample);
        if let Some(source) = &mut self.source {
            source.unread = true;
        }
        // A new picture or a keyframe ends a refinement burst, and may need
        // one once it stands still; a refinement repeat counts towards its
        // burst; a liveness repeat ends the picture's claim to one.
        if fresh.is_some() || self.force_keyframe {
            self.repeats.fresh(now);
        } else if refine {
            self.repeats.refined(now, pts_us);
        } else {
            self.repeats.liveness();
        }
        self.force_keyframe = false;
        self.last_submit = Some(now);
        self.last_pts_us = Some(pts_us);
        self.pending.push_back(InFlight {
            pts_us,
            at: now,
            duplicate: fresh.is_none(),
            refined: refine,
        });
        if let Some(fresh) = fresh {
            self.stats.unique_captures += 1;
            self.presented = fresh.at.map(|at| Presented::new(at, fresh.presents));
            if let Some(presented) = self.presented {
                self.stats.coalesced_presents += u64::from(presented.presents.saturating_sub(1));
            }
        } else {
            self.stats.repeats += 1;
            self.stats.refined += u64::from(refine);
        }
        self.stats.submitted += 1;
        self.stats.max_in_flight = self.stats.max_in_flight.max(self.pending.len());
        Ok(if refine {
            Submit::Refined
        } else {
            Submit::Submitted
        })
    }

    /// What a submit with room sends: the picture the capture thread
    /// published, unless it waited, as of `present_waiter::FRESH_FOR`, when
    /// DXGI may hold a newer present behind it: that one is held back
    /// while the thread, armed again, looks past it, and goes once the look
    /// found nothing newer or `LOOK` passed, unless a newer picture goes in
    /// its place. Else, when a repeat is due and the thread found nothing
    /// newer, the last picture again, copied whole from its sample (the
    /// video processor does not run again, and the encoder never writes
    /// the samples it takes): a refinement repeat leaves the thread armed.
    /// Else nothing yet, with the thread armed, and asked for its look's
    /// answer when a repeat is due or a picture is held back.
    pub(super) fn take(&mut self) -> Result<Taken> {
        let now = Instant::now();
        if let Some(picture) = self.capture.next_picture(now, LOOK) {
            return Ok(Taken::Picture(picture));
        }
        let idle = self.idle();
        if idle.repeat_now(now)
            && let Some(last) = &self.last
        {
            let refine = idle.refines(now);
            let Some(sample) = allocate(&self.allocator)? else {
                // Backpressure, which spends the tick, a refinement's too.
                self.capture.disarm();
                self.starved = true;
                return Ok(Taken::Full);
            };
            if refine {
                // A refinement repeat leaves the thread armed, which wakes
                // the caller for a present at once, and asks it again, as
                // an arming would: a burst never outlasts its arming.
                self.capture.keep_armed();
            } else {
                // The tick is spent: a present after this waits in DXGI
                // for the next tick, which takes the newest.
                self.capture.disarm();
            }
            let context = &self.context;
            self.shared.work(&self.device, context, true, false, |_| {
                unsafe {
                    context.CopySubresourceRegion(
                        &sample.texture,
                        sample.subresource,
                        0,
                        0,
                        0,
                        &last.texture,
                        last.subresource,
                        None,
                    );
                }
                Ok(())
            })?;
            return Ok(Taken::Repeat { sample, refine });
        }
        Ok(match self.arm(idle.wants_answer(now))? {
            Arm::Armed => Taken::Unchanged,
            // No sample for the thread to look past a picture held back
            // with: that one goes as it is.
            Arm::Empty => self.capture.take_held().map_or(Taken::Full, Taken::Picture),
            // It published as it was armed: a picture, or the failure that
            // ended it.
            Arm::Published => {
                self.capture.failed()?;
                self.capture
                    .next_picture(Instant::now(), LOOK)
                    .map_or(Taken::Unchanged, Taken::Picture)
            }
        })
    }

    /// Arm the capture thread, handing it a free sample for its next
    /// picture when it has none; with `verdict`, it wakes the caller once
    /// its look finds nothing new.
    pub(super) fn arm(&mut self, verdict: bool) -> Result<Arm> {
        let allocator = &self.allocator;
        let armed = self.capture.arm(verdict, || allocate(allocator))?;
        match armed {
            Arm::Armed => self.starved = false,
            Arm::Empty => self.starved = true,
            Arm::Published => {}
        }
        Ok(armed)
    }

    pub(super) fn frame_period(&self) -> Duration {
        Duration::from_nanos(1_000_000_000 / u64::from(self.fps))
    }
}
