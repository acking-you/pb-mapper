//! Thread C's demand below the session's single latest request. Stills
//! never vote on video pace, size, credit or codec. The room owns one
//! in-flight readback. A client that cannot drain its reply keeps only its
//! newest request. No worker or JPEG exists until a request arrives.
use super::{Backend, Clock, Engine, ViewerSlot, unavailable_reason};
use crate::{
    DesktopContext, DesktopKind, FailureKind, VideoCodec, VideoSize, failure_kind,
    outgoing::{FrameBytes, HostUnit},
    protocol::{MAX_VIEWERS, StateReason},
};
use std::{
    io,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const COALESCE: Duration = Duration::from_millis(12);
const INTERVAL: Duration = Duration::from_millis(250);
const POLL: Duration = Duration::from_millis(16);
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
struct Recipient {
    conn_id: u64,
    generation: u64,
    request: u64,
}

struct Batch {
    started: Instant,
    focus: Option<u64>,
    context: DesktopContext,
    recipients: [Option<Recipient>; MAX_VIEWERS],
}

#[derive(Default)]
pub(super) struct Stills {
    pub subscribed: bool,
    pub due: Option<Instant>,
    last: Option<Instant>,
    id: u64,
    active: Option<Batch>,
}

impl Stills {
    pub fn cancel(&mut self) {
        self.active = None;
        self.due = None;
    }
}

impl ViewerSlot {
    fn waiting(&self) -> Option<Recipient> {
        if !self.shared.stills || self.paused || self.shared.cancel.is_cancelled() {
            return None;
        }
        let request = self.shared.still_request.load(Ordering::Acquire);
        (request > self.still_served).then_some(Recipient {
            conn_id: self.conn_id,
            generation: self.state.record.generation,
            request,
        })
    }
}

impl<B: Backend, K: Clock> Engine<B, K> {
    pub(super) fn capture_stills(&mut self, now: Instant) {
        if self.stills.due.is_some_and(|due| due > now) {
            return;
        }
        if self.stills.active.is_none() {
            if !self
                .slots
                .iter()
                .flatten()
                .any(|slot| slot.waiting().is_some())
            {
                self.stills.due = None;
                return;
            }
            if self.stills.due.is_none() {
                let coalesced = now + COALESCE;
                self.stills.due = Some(
                    self.stills
                        .last
                        .map_or(coalesced, |at| coalesced.max(at + INTERVAL)),
                );
                return;
            }
            // A room of still subscribers alone has no video clock.
            if self.unavailable.is_some() && self.context_due > now {
                self.stills.due = Some(self.context_due);
                return;
            }
            if self.check_due(now) && !self.geometry(now) {
                self.stills.due = Some(self.context_due);
                return;
            }
            let Some(context) = self.context.clone() else {
                self.stills.due = None;
                return;
            };
            let recipients =
                std::array::from_fn(|i| self.slots[i].as_ref().and_then(ViewerSlot::waiting));
            self.stills.last = Some(now);
            self.stills.id = self.stills.id.wrapping_add(1).max(1);
            let focus = if context.desktop == DesktopKind::Ordinary {
                match self.backend.focus_marker(&context) {
                    Ok(marker) => marker,
                    Err(failure) => {
                        self.fail(failure, now);
                        return;
                    }
                }
            } else {
                None
            };
            self.stills.active = Some(Batch {
                started: now,
                focus,
                context,
                recipients,
            });
        }
        let Some(batch) = self.stills.active.take() else {
            return;
        };
        self.stills.due = None;
        if self.context.as_ref() != Some(&batch.context) || self.unavailable.is_some() {
            return;
        }
        let answer = if batch.context.desktop != DesktopKind::Ordinary {
            Err(crate::BackendError::new(
                FailureKind::SecureDesktop,
                "waiting for the ordinary desktop",
            )
            .into())
        } else if now.duration_since(batch.started) >= TIMEOUT {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "still capture timed out",
            ))
        } else {
            match self.backend.poll_still(self.stills.id, &batch.context) {
                Ok(None) => {
                    self.stills.active = Some(batch);
                    self.stills.due = Some(now + POLL);
                    return;
                }
                Ok(Some(jpeg)) => pb_mapper_desktop_still::bounded(jpeg).map(bytes::Bytes::from),
                Err(failure) => Err(failure),
            }
        };
        if answer.is_ok()
            && !matches!(self.backend.focus_marker(&batch.context), Ok(f) if f == batch.focus)
        {
            // A foreground change during a readback invalidates its
            // coordinates. Keep the bounded demand for a fresh still.
            for slot in self.slots.iter().flatten().filter(|s| s.shared.stills) {
                slot.shared
                    .interrupt(pb_mapper_desktop_access::PauseReason::Focus);
            }
            self.stills.due = Some(now + INTERVAL);
            return;
        }
        let ready = self.clock.now();
        let display = batch.context.display;
        for (idx, recipient) in batch.recipients.into_iter().enumerate() {
            let (Some(recipient), Some(slot)) = (recipient, self.slots[idx].as_mut()) else {
                continue;
            };
            if slot.conn_id != recipient.conn_id
                || slot.state.record.generation != recipient.generation
                || slot.paused
                || slot.shared.cancel.is_cancelled()
                || self.room.cancel.is_cancelled()
            {
                continue;
            }
            slot.still_served = recipient.request;
            let bytes = match &answer {
                Ok(bytes) => bytes.clone(),
                Err(failure) => {
                    let reason = if failure.kind() == io::ErrorKind::Unsupported
                        || failure_kind(failure) == Some(FailureKind::Unsupported)
                    {
                        StateReason::StillUnsupported
                    } else {
                        unavailable_reason(failure)
                    };
                    slot.still_error = Some((reason, failure.to_string()));
                    slot.streaming = false;
                    self.release_slot_control(idx);
                    continue;
                }
            };
            slot.still_error = None;
            if slot.still_focus.is_none_or(|(_, old)| old != batch.focus) {
                if slot.still_focus.is_some() && slot.state.record.controlling {
                    slot.shared
                        .interrupt(pb_mapper_desktop_access::PauseReason::Focus);
                    // This may be a control refresh for an older click.
                    // Invalidate that generation even outside timed sharing,
                    // then satisfy the same read in the new generation.
                    slot.still_served = recipient.request.saturating_sub(1);
                    self.release_slot_control(idx);
                    continue;
                }
                slot.still_focus = Some((recipient.request, batch.focus));
            }
            slot.streaming = true;
            self.streaming = true;
            let shared = slot.shared.clone();
            shared
                .auth
                .lock()
                .on_produced(recipient.request, batch.started);
            slot.state.record.video = Some(VideoSize {
                width: display.width,
                height: display.height,
            });
            slot.state.dropped_frames += shared.outgoing.clear() as u64;
            self.publish_slot(idx);
            shared.outgoing.push(HostUnit {
                generation: recipient.generation,
                frame_id: recipient.request,
                codec: VideoCodec::Jpeg,
                width: display.width,
                height: display.height,
                keyframe: true,
                duplicate: false,
                pts_us: 0,
                encode_us: 0,
                ready_at: ready,
                bytes: FrameBytes::Shared(bytes),
            });
        }
        if self
            .slots
            .iter()
            .flatten()
            .any(|slot| slot.waiting().is_some())
        {
            self.stills.due = Some((now + COALESCE).max(batch.started + INTERVAL));
        }
    }
}
