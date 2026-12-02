//! Collecting the encoder's output, each unit with its QP and timings, and
//! the stalls that end a session, blamed on the encoder or on capture.
use super::*;

/// The QP the encoder says it coded `sample` at
/// (`MFSampleExtension_VideoEncodeQP`), where it sets it: the low 16 bits,
/// the default QP of the layout `CODECAPI_AVEncVideoEncodeQP` gives. Read
/// otherwise, a value of 0 (no rate-controlled unit of a still picture's
/// repeat codes at it) or over 51 (the most an 8-bit H.264 or H.265 unit
/// takes) is none.
pub(super) fn sample_qp(sample: &IMFSample) -> Option<u32> {
    let value = unsafe { sample.GetUINT64(&MFSampleExtension_VideoEncodeQP) }.ok()?;
    let qp = u32::try_from(value & 0xffff).ok()?;
    (1..=51).contains(&qp).then_some(qp)
}

/// Why an encoder took no input in its first `FIRST_SUBMIT_WAIT`. It asked
/// for input, a sample was free, and capture had no desktop image to give
/// it: capture is stuck, and is retried. It never asked, or the last submit
/// found the sample pool `starved` (the encoder holds every sample): the
/// encoder is stuck, a codec error. The probe encodes no frame, so this is
/// where an H.265 encoder that never asks for input is turned off.
pub(super) fn unsubmitted(kind: VideoCodec, asked: bool, starved: bool) -> std::io::Error {
    if encoder_blamed(asked, starved) {
        codec_error(kind, error("hardware video encoder stalled"))
    } else {
        error("desktop capture delivered no image")
    }
}

/// Whether an encoder that took no input in its first `FIRST_SUBMIT_WAIT`
/// is itself stuck: it never `asked` for input, or holds the samples a
/// picture would go in (`starved`).
pub(super) fn encoder_blamed(asked: bool, starved: bool) -> bool {
    !asked || starved
}

impl Encoder {
    /// Complete previously submitted work even while network admission is
    /// closed. This never acquires a desktop texture or calls ProcessInput.
    /// A stuck pipeline fails, blamed on the encoder or on the capture.
    pub fn drain(&mut self) -> Result<Option<Encoded>> {
        self.check_thread()?;
        let ready = self
            .collect()
            .map_err(|failure| self.codec_failed(failure))?;
        if self.stats.submitted == 0 && self.created.elapsed() > FIRST_SUBMIT_WAIT {
            let (asked, starved) = (self.codec.input_requested(), self.starved);
            let failure = unsubmitted(self.codec.kind, asked, starved);
            if encoder_blamed(asked, starved) {
                self.codec.failed(&failure);
            }
            return Err(failure);
        }
        if self
            .pending
            .front()
            .is_some_and(|unit| unit.at.elapsed() > OUTPUT_WAIT)
            || self.idle_without_request()
        {
            return Err(self.codec_failed(error("hardware video encoder stalled")));
        }
        Ok(ready)
    }

    /// `failure`, the hardware encoder's own, as `codec_error` makes it.
    /// One of an H.264 encoder built in a High profile, before its first
    /// output, turns High off for the process (`Codec::failed`).
    pub(super) fn codec_failed(&self, failure: std::io::Error) -> std::io::Error {
        self.codec.failed(&failure);
        codec_error(self.codec.kind, failure)
    }

    /// An encoder that holds nothing asks for its next input at once. One
    /// that has not, `OUTPUT_WAIT` after it last took or gave a unit, never
    /// will: a `Submit::Waiting` that keeps the tick armed would ask it
    /// forever.
    pub(super) fn idle_without_request(&self) -> bool {
        self.pending.is_empty()
            && !self.codec.input_requested()
            && self
                .last_submit
                .max(self.last_output)
                .is_some_and(|at| at.elapsed() > OUTPUT_WAIT)
    }

    pub(super) fn collect(&mut self) -> Result<Option<Encoded>> {
        self.codec.events()?;
        let mut ready = None;
        if self.codec.outputs() > 0 {
            let sample = self.codec.output()?;
            if let Some(pickup) = self.codec.take_pickup()
                && let Some(bucket) = self.stats.pickup.get_mut(pickup_bucket(pickup))
            {
                *bucket += 1;
            }
            if let Some(sample) = sample {
                let InFlight {
                    pts_us,
                    at,
                    duplicate,
                    refined,
                } = self
                    .pending
                    .pop_front()
                    .ok_or_else(|| error("unsolicited video output"))?;
                if unsafe { sample.GetSampleTime().map_err(error)? } != (pts_us * 10) as i64 {
                    // Before the failure, so that the capture's retry
                    // builds H.264 in Baseline.
                    self.codec.reordered();
                    return Err(error(
                        "hardware encoder reordered input despite B-frames being off",
                    ));
                }
                let bytes = sample_bytes(&sample)?;
                let (bytes, keyframe) = self.codec.annex_b(bytes)?;
                if self.stats.opened.sps_reorder.is_none()
                    && let Some(reorder) = self.codec.sps_reorder()
                {
                    // An encoder whose media type carried no SPS writes
                    // its first in band: logged once, as the encoder's
                    // opening could not say it.
                    let opened = &mut self.stats.opened;
                    opened.sps_reorder = Some(reorder);
                    opened.sps_profile = self.codec.sps_profile();
                    opened.sps = self.codec.sps_written().to_vec();
                    tracing::info!(
                        target: "pb_mapper_desktop::session",
                        event = "desktop_video_encoder_sps",
                        encoder = %self.codec.name,
                        sps_profile = ?opened.sps_profile,
                        sps_reorder = %reorder,
                        sps = %Hex(&opened.sps),
                    );
                }
                let now = Instant::now();
                let previous = self.last_output.replace(now);
                // A genuinely late codec output is not a newly captured picture.
                if late(at, previous, now) {
                    self.wait_independent_output = true;
                    self.force_keyframe = true;
                } else if self.wait_independent_output && !keyframe {
                    // A fresh P-frame may still reference an expired output
                    // discarded above. Do not expose that broken GOP downstream.
                    self.force_keyframe = true;
                } else {
                    self.wait_independent_output = false;
                    self.stats.encoded += 1;
                    self.stats.unique_encoded += u64::from(!duplicate);
                    self.stats.bytes += bytes.len() as u64;
                    let encode_us = now.saturating_duration_since(at).as_micros();
                    self.stats.encode_time_us += encode_us as u64;
                    // Only a burst's repeats are judged by their QP: a
                    // session reads no other unit's.
                    let qp = (self.read_qp || (refined && !keyframe))
                        .then(|| sample_qp(&sample))
                        .flatten();
                    self.repeats
                        .output(pts_us, duplicate, keyframe, bytes.len(), qp);
                    ready = Some(Encoded {
                        codec: self.codec.kind,
                        bytes,
                        width: self.width,
                        height: self.height,
                        keyframe,
                        duplicate,
                        refined,
                        qp,
                        pts_us,
                        encode_us: u32::try_from(encode_us).unwrap_or(u32::MAX),
                        gop: self.stats.gop,
                    });
                }
                // Some hardware MFTs issue NeedInput only when ProcessOutput
                // releases their previous output. Refill in this same call
                // when that notification is already available; a watcher
                // wakes the caller for it otherwise.
                self.codec.events()?;
            }
        }
        Ok(ready)
    }

    /// Samples submitted and not yet output. The worker's submit gate counts
    /// them, so a slow encoder backs capture off instead of queueing it.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}
