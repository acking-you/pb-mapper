//! The out-of-process backend's client: a [`Backend`] whose calls cross a
//! transport to a worker that serves its own backend (`server::work`).
//! Windows connects it over the helper's named pipe; any platform with a
//! privileged agent can connect it over its own transport.
//!
//! One I/O thread owns the transport and the runtime that drives it
//! ([`Link`]): it writes each call's request, and reads whatever the worker
//! writes, in order: the call's answer, which goes back to the waiting call,
//! and the pushes between answers. A pushed unit or failure waits in a
//! queue that thread C drains without crossing the pipe, a fresh picture
//! for an armed tick is a flag, and a pushed pointer replaces the last
//! one; each wakes thread C, the pointer when it changed what thread C
//! would read (`Backend::cursor_changed`). What depends on the order of
//! answers and pushes (the queue, the pointer, the units the worker's
//! encoder holds) is kept by the I/O thread as each arrives, so that an
//! answer thread C reads late never undoes a push that came after it.
mod link;
mod push_stats;

use self::{link::*, push_stats::*};
use super::{
    Transport, ipc,
    proto::{
        AdapterKey, PENDING_MAX, PRESENT_AGE_MAX, Record, Request, Response, ShapeHeader, inside,
        presented_at,
    },
};
use crate::{
    Backend, BackendCaps, BackendError, CursorPosition, Description, DesktopContext, EncodedFrame,
    FailureKind, Input, Presented, Result, VideoCodec, VideoLimits, Waker,
    codec::pipeline::LIVENESS_INTERVAL,
    error,
    modes::{Mode, ModeList},
    worker::ENCODER_DEPTH,
};
use parking_lot::Mutex;
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{Arc, mpsc},
    time::{Duration, Instant, SystemTime},
};
use tokio_util::sync::CancellationToken;

/// The most units and failures the worker may have pushed that thread C has
/// not taken yet: thread C submits only while the worker's encoder and this
/// queue hold fewer than `ENCODER_DEPTH` together, so a worker that pushes
/// more is broken, and its link is dropped.
const QUEUED_MAX: usize = ENCODER_DEPTH + 2;

/// The most adapters whose H.265 answers this process keeps.
const H265_ANSWERS_KEPT: usize = 8;

/// What workers' probes answered `Request::H265` in this process, by the GPU
/// and driver each probed, oldest first. A worker is a fresh process, whose
/// probe activates an encoder cold; the host outlives it, so a later worker
/// on the same GPU and driver is not asked again. A probe's no is kept as
/// its yes is, as the in-process backend keeps its probe's; a no the worker
/// gave without a probe names no GPU, and is not kept. An H.265 encoder that
/// then fails on that GPU drops its answer (`H265Answers::forget`).
struct H265Answers(Vec<(AdapterKey, bool)>);
impl H265Answers {
    const fn new() -> Self {
        Self(Vec::new())
    }
    fn get(&self, adapter: &AdapterKey) -> Option<bool> {
        self.0
            .iter()
            .find(|(kept, _)| kept == adapter)
            .map(|&(_, h265)| h265)
    }
    /// Keep `h265` for `adapter`, in place of its last answer; when this
    /// process already keeps [`H265_ANSWERS_KEPT`] others, drop the oldest.
    fn put(&mut self, adapter: AdapterKey, h265: bool) {
        self.forget(&adapter);
        if self.0.len() >= H265_ANSWERS_KEPT {
            self.0.remove(0);
        }
        self.0.push((adapter, h265));
    }
    fn forget(&mut self, adapter: &AdapterKey) {
        self.0.retain(|(kept, _)| kept != adapter);
    }
}
static H265_ANSWERS: Mutex<H265Answers> = Mutex::new(H265Answers::new());

pub(crate) struct RemoteBackend {
    link: Link,
    /// What the worker's backend can do, as its `Start` answer said; what
    /// the connector expects of its worker until then.
    caps: BackendCaps,
    context: Option<DesktopContext>,
    /// Whether the last capture handed the worker's source its tick, as its
    /// answer said (`submitted_video`).
    submitted: bool,
    /// When the answer to the last capture that left the tick armed came,
    /// and whether that capture asked for a keyframe, which the worker's
    /// encoder then keeps; `None` once a capture spent the tick.
    armed: Option<(Instant, bool)>,
    /// The keyframe the capture under way asked for.
    keyframe: bool,
    /// When the display presented the picture the last capture submitted,
    /// as its answer dated it.
    presented: Option<Presented>,
    /// From the `Start` response: the interactive session's values, which
    /// differ from this process's when it is the SYSTEM service in session 0.
    double_click: Option<crate::DoubleClickGuard>,
    /// The GPU and driver under which this session's H.265 answer is kept
    /// for the process, which an H.265 encoder that fails here drops.
    adapter: Option<AdapterKey>,
    /// This client changed the worker's display mode and has not asked it
    /// back since: a session's end asks only then.
    changed_mode: bool,
    /// The worker streams (`Request::Stream`): thread C bound this backend
    /// and is not paused.
    streaming: bool,
    sequence: u64,
    failed: bool,
    /// Thread C asked for the pointer's shape, so the worker reads it.
    shapes: bool,
    /// The newest shape's number this client fetched: a newer one the worker
    /// reports is fetched once.
    fetched_shape: u64,
}
impl RemoteBackend {
    /// Start the worker on `display_id`, found again by `display_device`
    /// when that id went stale, over `pipe`, which `runtime` drives on the
    /// backend's I/O thread. `caps` is what the connector expects of the
    /// worker, which its `Start` answer replaces.
    pub(crate) fn start<T: Transport>(
        runtime: tokio::runtime::Runtime,
        pipe: T,
        display_id: u32,
        display_device: Option<String>,
        caps: BackendCaps,
    ) -> Result<Self> {
        let mut backend = Self::new(runtime, pipe, caps)?;
        backend.call(Request::Start {
            display_id,
            display_device,
        })?;
        Ok(backend)
    }
    fn new<T: Transport>(
        runtime: tokio::runtime::Runtime,
        pipe: T,
        caps: BackendCaps,
    ) -> Result<Self> {
        Ok(Self {
            link: Link::start(runtime, pipe)?,
            caps,
            context: None,
            submitted: true,
            armed: None,
            keyframe: false,
            presented: None,
            double_click: None,
            adapter: None,
            changed_mode: false,
            streaming: false,
            sequence: 0,
            failed: false,
            shapes: false,
            fetched_shape: 0,
        })
    }

    /// One request and its answer. A lost or stalled pipe, or a worker that
    /// breaks the protocol, fails the call and every later one with
    /// `NotConnected`, which ends the session: a reinstalled or crashed
    /// helper never leaves a viewer waiting. The desktop the helper last
    /// reported stays until an answer reports another: Release, Close,
    /// Stream and RestoreDisplayMode report none; and an error, of the kind
    /// the worker said, answers the request, not the desktop. The engine's
    /// own context checks notice a desktop change.
    fn call(&mut self, request: Request) -> Result<Answer> {
        if self.failed {
            return Err(disconnected("helper disconnected; restart desktop sharing"));
        }
        let bound = request.timeout();
        let owed = Owed {
            reports_context: request.reports_context(),
            observes_cursor: request.observes_cursor(),
            input: matches!(request, Request::Input { .. }),
            capture: match &request {
                Request::Video { expected, .. } => Some(expected.generation),
                _ => None,
            },
            configures_video: matches!(request, Request::ConfigureVideo { .. }),
        };
        let (reply, answer) = mpsc::sync_channel(1);
        if self
            .link
            .calls
            .try_send(Call {
                request,
                owed,
                reply,
            })
            .is_err()
        {
            return Err(self.fail("helper link ended"));
        }
        match answer.recv_timeout(bound) {
            Ok(delivered) => self.absorb(owed, delivered),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(self.fail(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "helper call timed out",
            ))),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(self.fail("helper link ended")),
        }
    }

    /// Keep what the answer `delivered` says of the worker that the I/O
    /// thread did not keep already, and hand the caller the rest.
    fn absorb(&mut self, owed: Owed, delivered: Delivered) -> Result<Answer> {
        let Delivered {
            response,
            image,
            received,
        } = delivered;
        let Response {
            context,
            error: reason,
            failure,
            // A capture's unit went to the queue, in its order.
            video: _,
            submitted,
            // The I/O thread keeps the pointer and the units pending.
            cursor: _,
            pending: _,
            double_click,
            caps,
            h265,
            adapter,
            retuned: _,
            modes,
            restored,
            shape_serial,
            shape,
            presented_ago_us,
            presented_count,
        } = response;
        // Only a capture's answer says whether it left the tick armed (it
        // found nothing new, or an encoder not yet asking for input); absent,
        // as every failure answers, the tick was spent, on the picture the
        // answer dates if its source could.
        if owed.capture.is_some() {
            self.submitted = submitted.unwrap_or(true);
            self.armed = (!self.submitted).then_some((received, self.keyframe));
            self.presented = self
                .submitted
                .then(|| presented_at(presented_ago_us, presented_count, received))
                .flatten();
        }
        if let Some(reason) = reason {
            return Err(self.failure(reason, failure));
        }
        if owed.reports_context {
            self.context = context;
        }
        self.double_click = double_click.or(self.double_click);
        if let Some(caps) = caps {
            self.caps = caps.into();
        }
        Ok(Answer {
            image,
            h265,
            adapter,
            modes,
            restored,
            shape_serial,
            shape,
        })
    }

    /// The worker's failure `reason`, of the kind it said. Thread C turns
    /// H.265 off for this process on an H.265 encoder's; the answer kept for
    /// this GPU goes too, so nothing reuses it.
    fn failure(&self, reason: String, failure: Option<FailureKind>) -> std::io::Error {
        if failure
            == Some(FailureKind::EncoderFailed {
                codec: VideoCodec::H265,
            })
            && let Some(adapter) = &self.adapter
        {
            H265_ANSWERS.lock().forget(adapter);
        }
        match failure {
            Some(kind) => BackendError::new(kind, reason).into(),
            None => error(reason),
        }
    }

    /// Whether the worker encodes H.265: what a worker on the GPU and driver
    /// that `Request::Adapter` names answered earlier in this process, else
    /// what this one answers `Request::H265`, which is kept under the GPU
    /// its probe names, and only then. A call that fails says no, and keeps
    /// nothing.
    fn h265(&mut self) -> bool {
        let started = Instant::now();
        let named = self
            .call(Request::Adapter {})
            .ok()
            .and_then(|answer| answer.adapter);
        let kept = named.and_then(|adapter| H265_ANSWERS.lock().get(&adapter));
        let (h265, adapter) = match kept {
            Some(h265) => (h265, named),
            None => {
                let Ok(Answer {
                    h265: Some(h265),
                    adapter: probed,
                    ..
                }) = self.call(Request::H265 {})
                else {
                    return false;
                };
                if let Some(probed) = probed {
                    H265_ANSWERS.lock().put(probed, h265);
                }
                (h265, probed)
            }
        };
        self.adapter = adapter;
        tracing::info!(
            target: "pb_mapper_desktop::session",
            event = "desktop_h265_helper",
            usable = h265,
            named = named.is_some(),
            kept = kept.is_some(),
            ms = started.elapsed().as_millis() as u64,
        );
        h265
    }

    /// The link is lost: every later call fails, and the I/O thread stops.
    fn fail(
        &mut self,
        failure: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> std::io::Error {
        self.failed = true;
        self.link.close();
        disconnected(failure)
    }

    /// Fail when the I/O thread lost the link, as a call then would.
    fn check_link(&mut self) -> Result<()> {
        if self.failed {
            return Err(disconnected("helper disconnected; restart desktop sharing"));
        }
        if self.link.shared.lock().lost {
            return Err(self.fail("helper link ended"));
        }
        Ok(())
    }

    /// Tell the worker whether thread C wants video, once per change. The
    /// worker drops the tick its last capture armed when the stream stops,
    /// and its capture thread stops looking, so the arming goes here too:
    /// the first tick after a resume captures, as in process.
    fn stream(&mut self, on: bool) {
        if on != self.streaming && self.call(Request::Stream { on }).is_ok() {
            self.streaming = on;
            self.armed = None;
        }
    }
}

/// What one answer carried for its caller alone; what the worker holds
/// across calls, the backend or its I/O thread keeps.
struct Answer {
    /// The still or the shape's bitmap after the answer; empty when it has
    /// none.
    image: Vec<u8>,
    /// In the `H265` response.
    h265: Option<bool>,
    /// In the `Adapter` response, and in the `H265` response when its
    /// answer is a probe's.
    adapter: Option<AdapterKey>,
    /// In the `DisplayModes` response.
    modes: Option<ModeList>,
    /// In the `RestoreDisplayMode` response.
    restored: Option<bool>,
    /// The newest shape's number, in an answer that observed the pointer.
    shape_serial: Option<u64>,
    /// In the `CursorShape` response: `image`'s shape.
    shape: Option<ShapeHeader>,
}
/// `failure`, which ends the session, kept as the cause.
fn disconnected(failure: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotConnected, failure)
}
#[deny(clippy::missing_trait_methods)]
impl Backend for RemoteBackend {
    fn configure_video(&mut self, limits: VideoLimits, nominal_fps: u32) -> Result<()> {
        limits.validate()?;
        self.call(Request::ConfigureVideo {
            limits,
            nominal_fps,
        })?;
        Ok(())
    }
    fn display(&mut self) -> Result<crate::Display> {
        Ok(self.context()?.display)
    }
    fn context(&mut self) -> Result<DesktopContext> {
        self.call(Request::Context {})?;
        self.context
            .clone()
            .ok_or_else(|| error("helper did not report desktop identity"))
    }
    fn capture(&mut self) -> Result<Vec<u8>> {
        Ok(self.call(Request::Capture {})?.image)
    }
    /// The pointer as the worker last pushed it, or an answer that observed
    /// it carried it, whichever came last, on the desktop the worker last
    /// reported.
    fn cursor(&mut self, expected: &DesktopContext) -> Result<Option<crate::CursorPosition>> {
        self.check_link()?;
        let mut pushed = self.link.shared.lock();
        pushed.cursor_changed = false;
        if self.context.as_ref() != Some(expected) {
            return Err(error("helper cursor belongs to a different desktop"));
        }
        Ok(pushed.cursor)
    }
    /// The worker pushed a pointer, or a shape's number, other than the one
    /// thread C last read; the I/O thread woke thread C for it.
    fn cursor_changed(&self) -> bool {
        !self.failed && self.link.shared.lock().cursor_changed
    }
    /// The first call asks the worker to read shapes from then on; later
    /// ones cross the pipe only when the worker numbered a newer shape. The
    /// worker's answer is checked here: a shape out of bounds, or a bitmap
    /// of another length, is refused as `InvalidData`, and not asked again.
    fn cursor_shape(&mut self, expected: &DesktopContext) -> Result<Option<crate::CursorShape>> {
        self.check_link()?;
        if self.context.as_ref() != Some(expected) {
            return Err(error("helper cursor belongs to a different desktop"));
        }
        if self.shapes && self.link.shared.lock().shape_serial == self.fetched_shape {
            return Ok(None);
        }
        // Until an ask is answered, the worker may not read shapes yet: the
        // next tick asks again.
        let answer = self.call(Request::CursorShape {})?;
        self.shapes = true;
        self.fetched_shape = answer.shape_serial.unwrap_or(0);
        answer
            .shape
            .map(|shape| shape.shape(answer.image))
            .transpose()
    }
    /// Submit one capture on the worker, then hand thread C the oldest unit
    /// the worker finished: one it pushed before the answer, or the one the
    /// answer carried.
    fn capture_video(
        &mut self,
        expected: &DesktopContext,
        codec: crate::VideoCodec,
        keyframe: bool,
        rate: crate::VideoRate,
    ) -> Result<Option<crate::EncodedFrame>> {
        self.keyframe = keyframe;
        self.call(Request::Video {
            expected: expected.clone(),
            codec,
            keyframe,
            rate,
        })?;
        self.drain_video(expected, Duration::ZERO)
    }
    /// The oldest unit the worker pushed, with no pipe call; one of another
    /// desktop is dropped, and a failure the worker pushed is returned in its
    /// order. Never waits.
    fn drain_video(
        &mut self,
        expected: &DesktopContext,
        _wait: Duration,
    ) -> Result<Option<crate::EncodedFrame>> {
        self.check_link()?;
        let taken = {
            let mut pushed = self.link.shared.lock();
            loop {
                match pushed.queue.pop_front() {
                    Some(Queued::Unit { generation, frame })
                        if generation == expected.generation =>
                    {
                        break Ok(Some(frame));
                    }
                    // Captured for a desktop thread C no longer expects.
                    Some(Queued::Unit { .. }) => {}
                    Some(Queued::Failed { error, failure }) => break Err((error, failure)),
                    None => break Ok(None),
                }
            }
        };
        taken.map_err(|(reason, failure)| self.failure(reason, failure))
    }
    /// What the worker's encoder holds, as its last answer or push said,
    /// and what it pushed that thread C has not taken.
    fn pending_video(&self) -> usize {
        if self.failed {
            return 0;
        }
        let pushed = self.link.shared.lock();
        pushed.reported + pushed.queue.len()
    }
    /// The helper's answer carries no bound of its encoder's own: the
    /// Windows encoder it runs has none below `pending_video`'s.
    fn video_full(&self) -> bool {
        false
    }
    /// What the last capture's answer said: a worker whose source had no new
    /// picture, or whose encoder had not asked for input, leaves the tick
    /// armed, and tells this backend once its source wants it.
    fn submitted_video(&self) -> bool {
        self.submitted
    }
    /// The present the last capture's answer dated, by its age when the
    /// worker wrote it, taken from this answer's receipt: a little later than
    /// the present, by the answer's way through the pipe.
    fn submitted_picture(&self) -> Option<crate::Presented> {
        self.presented
    }
    /// As a source that pushes: none while the tick is spent (the next tick
    /// captures), once the worker said its source wants the armed tick, or
    /// once the link is lost (the next call says so); otherwise the
    /// liveness interval after the answer that armed it, or `keyframe_due`
    /// if sooner, unless the capture that armed it asked for a keyframe
    /// already: the worker's encoder keeps that, and says when it can send
    /// it. The worker's own liveness repeat comes due before the interval
    /// and tells this backend; the interval is the backstop.
    fn capture_idle_until(&self, keyframe_due: Option<Instant>) -> Option<Instant> {
        if self.failed {
            return None;
        }
        let (armed, keyframe) = self.armed?;
        let pushed = self.link.shared.lock();
        if pushed.fresh || pushed.lost {
            return None;
        }
        let until = armed + LIVENESS_INTERVAL;
        Some(match keyframe_due {
            Some(due) if !keyframe => due.min(until),
            Some(_) | None => until,
        })
    }
    /// What the worker said it can do when it started; it probes the GPU of
    /// the display it captures, in the interactive session, which the
    /// background host in session 0 cannot. Only for a viewer that decodes
    /// H.265 is it asked to name its GPU, and then about H.265, unless a
    /// worker's probe on the same GPU and driver answered that in this
    /// process.
    fn describe(&mut self, probe_h265: bool) -> Result<Description> {
        let display = self.display()?;
        let h265 = probe_h265 && self.h265();
        Ok(Description {
            display,
            caps: BackendCaps {
                h265,
                ..self.caps.clone()
            },
        })
    }
    /// The I/O thread wakes thread C for each unit, failure and fresh
    /// picture the worker pushes, and for a pointer that changed; the
    /// worker streams from now on.
    fn bind(&mut self, waker: Waker) {
        self.link.shared.lock().waker = Some(waker);
        self.stream(true);
    }
    fn capture_consistent(&mut self, expected: &DesktopContext) -> Result<Vec<u8>> {
        crate::backend::capture_checked(self, expected, Self::capture)
    }
    fn focus_marker(&mut self, expected: &DesktopContext) -> Result<Option<u64>> {
        if expected.desktop != crate::DesktopKind::Ordinary
            || self.context.as_ref() != Some(expected)
        {
            return Err(error("invalid focus context"));
        }
        let bytes = self
            .call(Request::FocusMarker {
                expected: expected.clone(),
            })?
            .image;
        if self.context.as_ref() != Some(expected) {
            return Err(error("desktop changed during focus check"));
        }
        let marker = u64::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| error("invalid focus marker"))?,
        );
        Ok((marker != 0).then_some(marker))
    }
    /// The worker pushes each unit as it finishes.
    fn poll_still(&mut self, id: u64, expected: &DesktopContext) -> Result<Option<Vec<u8>>> {
        if id == 0
            || expected.desktop != crate::DesktopKind::Ordinary
            || self.context.as_ref() != Some(expected)
        {
            return Err(error("invalid still context"));
        }
        let image = self
            .call(Request::PollStill {
                id,
                expected: expected.clone(),
            })?
            .image;
        if self.context.as_ref() != Some(expected) {
            return Err(error("desktop changed during still capture"));
        }
        if image.is_empty() {
            return Ok(None);
        }
        pb_mapper_desktop_still::bounded(image).map(Some)
    }
    fn drain_poll(&self) -> Option<Duration> {
        None
    }
    /// The worker says when its source wants an armed tick.
    fn capture_poll(&self) -> Option<Duration> {
        None
    }
    /// The worker stops streaming while every viewer is paused: its capture
    /// thread stops looking, and it pushes neither the pointer nor fresh
    /// pictures until thread C resumes.
    fn video_paused(&mut self, paused: bool) {
        self.stream(!paused);
    }
    fn input(&mut self, input: &Input) -> Result<()> {
        let context = self
            .context
            .as_ref()
            .ok_or_else(|| error("no current helper frame"))?
            .clone();
        self.input_in_context(&context, input)
    }
    fn input_in_context(&mut self, expected: &DesktopContext, input: &Input) -> Result<()> {
        input.validate(&expected.display)?;
        self.sequence += 1;
        self.call(Request::Input {
            expected: expected.clone(),
            sequence: self.sequence,
            input: input.clone(),
        })?;
        Ok(())
    }
    fn presented(&mut self, expected: &DesktopContext) -> Result<()> {
        self.call(Request::Presented {
            generation: expected.generation,
        })?;
        Ok(())
    }
    fn release(&mut self) {
        let _ = self.call(Request::Release {});
    }
    fn forget_scroll(&mut self) {}
    /// Never read here: the background host runs in the SYSTEM service in
    /// session 0, whose values are defaults, not the user's.
    fn double_click_guard(&mut self) -> Option<crate::DoubleClickGuard> {
        self.double_click
    }
    fn display_modes(&mut self, expected: &DesktopContext) -> Result<Option<ModeList>> {
        if !self.caps.display_modes {
            return Ok(None);
        }
        let answer = self.call(Request::DisplayModes {
            expected: expected.clone(),
        })?;
        Ok(answer.modes)
    }
    fn set_display_mode(&mut self, expected: &DesktopContext, mode: Mode) -> Result<()> {
        self.call(Request::SetDisplayMode {
            expected: expected.clone(),
            mode,
        })?;
        self.changed_mode = true;
        Ok(())
    }
    /// The worker puts back what it changed; one never changed through this
    /// client is not asked. The worker restores again when it ends.
    fn restore_display_mode(&mut self) -> Result<bool> {
        if !self.changed_mode {
            return Ok(false);
        }
        let answer = self.call(Request::RestoreDisplayMode {})?;
        self.changed_mode = false;
        Ok(answer.restored.unwrap_or(false))
    }
    /// The worker shares the display it was started for, and no other.
    fn displays(&mut self) -> Result<Option<Vec<crate::Display>>> {
        Ok(None)
    }
    fn select_display(&mut self, _id: u32) -> Result<()> {
        Err(BackendError::new(FailureKind::Unsupported, "display switching").into())
    }
    fn unlock(&mut self, _password: &str) -> Result<()> {
        Err(BackendError::new(FailureKind::Unsupported, "unlock the desktop").into())
    }
}
impl Drop for RemoteBackend {
    /// Close the worker, then stop the I/O thread (`Link`'s drop).
    fn drop(&mut self) {
        if !self.failed {
            let _ = self.call(Request::Close {});
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
