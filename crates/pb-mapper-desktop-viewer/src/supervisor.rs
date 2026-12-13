//! Reconnecting a viewer by policy: backoff within a window, a limit on
//! protocol failures in a row, a stall that counts as an end, and H.265
//! falling back to H.264 after a decoder failure.
//!
//! [`Reconnect`] is the policy alone, a pure state machine an app with its
//! own timers can drive; [`Supervisor`] drives it, connecting and waiting.
//!
//! ```no_run
//! # async fn example(
//! #     client: pb_mapper_client::sdk::Client,
//! #     invitation: pb_mapper_desktop_viewer::Invitation,
//! # ) {
//! use pb_mapper_client::sdk::ConnectOptions;
//! use pb_mapper_desktop_viewer::{VideoCodec, ViewerConfig, supervisor::Supervisor};
//!
//! let config = ViewerConfig::new(vec![VideoCodec::H265, VideoCodec::H264]);
//! let mut supervisor = Supervisor::new(client, invitation, ConnectOptions::default(), config);
//! while let Some(attempt) = supervisor.next().await {
//!     match attempt {
//!         // Attach a consumer, present, send input, as with any viewer.
//!         Ok(viewer) => println!("ended: {:?}", supervisor.ended(&viewer).await.reason),
//!         Err(failure) => println!("could not connect: {failure}"),
//!     }
//! }
//! # }
//! ```
use crate::{
    ConnectError, DecoderState, Invitation, QualityPreset, VideoCodec, Viewer, ViewerConfig,
    ViewerReason, ViewerState, ViewerStatus,
};
use pb_mapper_client::sdk::{Client, ConnectOptions};
use std::time::{Duration, Instant};

/// How often [`Supervisor::ended`] reads the viewer's status.
const POLL: Duration = Duration::from_millis(250);
/// The least time between two requests for control the host has not
/// granted yet.
const CONTROL_RETRY: Duration = Duration::from_secs(1);

/// When a viewer connects again. The default is the app's own policy.
#[derive(Clone, Debug)]
pub struct RetryPolicy {
    /// The wait before each retry of a run of failures, the last repeating:
    /// 1, 2, 4, 8 and 15 s.
    pub backoff: Vec<Duration>,
    /// A run of failures that lasted this long gives up: 120 s, time for a
    /// host that lost its relay, or restarts, to register again.
    pub window: Duration,
    /// `protocol` stops retried in a row before giving up, 3: one a
    /// version mismatch or a parse failure causes would loop.
    pub protocol_limit: u32,
    /// This long without video, while streaming, not paused and with a
    /// decoder that has not failed, is a stall, which ends a session as a
    /// `timeout` would: 5 s.
    pub stall: Duration,
}
impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            backoff: [1, 2, 4, 8, 15].map(Duration::from_secs).to_vec(),
            window: Duration::from_secs(120),
            protocol_limit: 3,
            stall: Duration::from_secs(5),
        }
    }
}

/// Connect again, after `delay`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retry {
    pub delay: Duration,
    /// Without offering H.265, which this device failed to decode.
    pub drop_h265: bool,
}

/// The policy, pure: what to do after a viewer ended or a connect failed.
/// Stops that come back by themselves retry with backoff: `transport`,
/// `timeout`, `capture_failed`, `restarting` (a host switching display), a
/// stall, and `protocol` a few times in a row; so do a lost path and a busy
/// host at connect. A decoder failure on H.265 connects again at once on
/// H.264, once. Anything else (the host stopped, ended the session or
/// revoked the invitation, this end stopped) gives up.
#[derive(Clone, Debug)]
pub struct Reconnect {
    policy: RetryPolicy,
    /// Retries in this run of failures.
    attempts: u32,
    /// `protocol` stops in a row.
    protocol_stops: u32,
    /// When this run of failures began.
    failing_since: Option<Instant>,
    /// H.265 was dropped; a decoder failure now ends the run.
    h265_dropped: bool,
}
impl Reconnect {
    pub fn new(policy: RetryPolicy) -> Self {
        Self {
            policy,
            attempts: 0,
            protocol_stops: 0,
            failing_since: None,
            h265_dropped: false,
        }
    }
    /// A session is live, streaming with a picture shown: a later failure
    /// starts a new run, from the first backoff step.
    pub fn connected(&mut self) {
        self.attempts = 0;
        self.protocol_stops = 0;
        self.failing_since = None;
    }
    /// `status` has had no video for the policy's `stall` while it was due.
    pub fn stalled(&self, status: &ViewerStatus) -> bool {
        status.state == ViewerState::Streaming
            && !status.paused
            && status.decoder.state != DecoderState::Failed
            && status
                .last_video_age_ms
                .is_some_and(|age| Duration::from_millis(age) >= self.policy.stall)
    }
    /// After a viewer ended at `now`, stopped or [stalled](Self::stalled),
    /// as its last status says: when to connect again, or `None` to give
    /// up. A status that did neither gives `None`.
    pub fn after(&mut self, ended: &ViewerStatus, now: Instant) -> Option<Retry> {
        if self.stalled(ended) {
            return self.backoff(now);
        }
        if ended.state != ViewerState::Stopped {
            return None;
        }
        match ended.reason? {
            ViewerReason::Protocol => {
                self.protocol_stops += 1;
                if self.protocol_stops > self.policy.protocol_limit {
                    return None;
                }
                self.backoff(now)
            }
            ViewerReason::Transport
            | ViewerReason::Timeout
            | ViewerReason::CaptureFailed
            | ViewerReason::Restarting => self.backoff(now),
            ViewerReason::DecoderFailed
                if ended.stats.codec == VideoCodec::H265 && !self.h265_dropped =>
            {
                self.h265_dropped = true;
                self.connected();
                Some(Retry {
                    delay: Duration::ZERO,
                    drop_h265: true,
                })
            }
            // H.264, or H.265 already dropped.
            ViewerReason::DecoderFailed
            | ViewerReason::HostStopped
            | ViewerReason::HostEnded
            | ViewerReason::Revoked
            | ViewerReason::StillUnsupported
            | ViewerReason::SecureDesktop
            | ViewerReason::HelperUnavailable
            | ViewerReason::DisplayLost
            | ViewerReason::InputFailed
            | ViewerReason::ControlDenied
            | ViewerReason::InputCongestion
            | ViewerReason::StalePresentation
            | ViewerReason::DisplayChanging => None,
        }
    }
    /// After a connect failed at `now`: when to try again, or `None` to give
    /// up. Only a failed path and a busy host are worth another try.
    pub fn refused(&mut self, failure: &ConnectError, now: Instant) -> Option<Retry> {
        match failure {
            ConnectError::Transport(_) | ConnectError::Busy => self.backoff(now),
            ConnectError::Room(rejection)
                if matches!(
                    rejection.reason,
                    pb_mapper_desktop_proto::AdmissionReason::RoomFull
                        | pb_mapper_desktop_proto::AdmissionReason::RoomRestarting
                ) =>
            {
                self.backoff(now)
            }
            ConnectError::Room(_)
            | ConnectError::IdentityChanged
            | ConnectError::VersionMismatch
            | ConnectError::Denied
            | ConnectError::InvalidRequest
            | ConnectError::Cancelled
            | ConnectError::Protocol(_) => None,
        }
    }
    fn backoff(&mut self, now: Instant) -> Option<Retry> {
        let since = *self.failing_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= self.policy.window {
            return None;
        }
        let step = usize::try_from(self.attempts).unwrap_or(usize::MAX);
        self.attempts = self.attempts.saturating_add(1);
        let backoff = &self.policy.backoff;
        Some(Retry {
            delay: backoff
                .get(step)
                .or(backoff.last())
                .copied()
                .unwrap_or_default(),
            drop_h265: false,
        })
    }
}

/// What the next [`Supervisor::next`] does.
#[derive(Clone, Copy, Debug)]
enum Next {
    Now,
    After(Duration),
    Done,
}

/// What [`Supervisor::ended`] keeps from one poll of a viewer to the next.
struct Following {
    /// The remembered control choice went to this viewer, or was not needed.
    handed: bool,
    /// Control lost on the host's side is asked for again.
    again: bool,
    /// When control was last asked for.
    asked: Option<Instant>,
}
impl Default for Following {
    fn default() -> Self {
        Self {
            handed: false,
            again: true,
            asked: None,
        }
    }
}

/// A viewer kept connected by a [`Reconnect`] policy. It connects, waits for
/// each viewer to end or stall, and connects again as the policy says,
/// keeping the control choice and the preset; after a decoder failure on
/// H.265 it no longer offers H.265.
pub struct Supervisor {
    client: Client,
    invitation: Invitation,
    options: ConnectOptions,
    config: ViewerConfig,
    reconnect: Reconnect,
    next: Next,
    /// Control is wanted: the choice the next viewer is handed.
    control: bool,
}
impl Supervisor {
    /// A supervisor of viewers of `invitation`, under the default policy.
    pub fn new(
        client: Client,
        invitation: Invitation,
        options: ConnectOptions,
        config: ViewerConfig,
    ) -> Self {
        Self {
            client,
            invitation,
            options,
            config,
            reconnect: Reconnect::new(RetryPolicy::default()),
            next: Next::Now,
            control: false,
        }
    }
    pub fn with_policy(mut self, policy: RetryPolicy) -> Self {
        self.reconnect = Reconnect::new(policy);
        self
    }
    /// The next attempt, at once the first time, then after the delay the
    /// policy gave for how the last viewer ended or the last attempt failed.
    /// A failed attempt is returned too, and the policy says whether another
    /// follows; `None` once it gave up. Give each viewer to [`Self::ended`]
    /// before asking for the next.
    pub async fn next(&mut self) -> Option<std::result::Result<Viewer, ConnectError>> {
        match self.next {
            Next::Done => return None,
            Next::After(delay) => tokio::time::sleep(delay).await,
            Next::Now => {}
        }
        self.next = Next::Now;
        let attempt = Viewer::connect(
            &self.client,
            &self.invitation,
            self.options,
            self.config.clone(),
        )
        .await;
        if let Err(failure) = &attempt {
            let retry = self.reconnect.refused(failure, Instant::now());
            self.schedule(retry);
        }
        Some(attempt)
    }
    /// Resolves with `viewer`'s last status once it stopped or stalled; it
    /// is stopped on a stall. Meanwhile it follows the session: a live
    /// picture starts a new run of failures, and the preset and the control
    /// choice follow the viewer's.
    ///
    /// Control is the app's to choose ([`ViewerStatus::control_wanted`]):
    /// the remembered choice goes to a viewer the app has not asked yet, once
    /// its picture is current, and the supervisor never asks against what the
    /// app asked, even between a poll and the request it led to. Control the
    /// app wants but lost on the host's side (a pause, input congestion, a
    /// refusal) is asked for again, at most once a second, until the host's
    /// input fails or the host allows no control, as in the app; holding
    /// control again resumes that. The next viewer starts with the app's
    /// choice, unless those requests had stopped.
    pub async fn ended(&mut self, viewer: &Viewer) -> ViewerStatus {
        let mut ticks = tokio::time::interval(POLL);
        let mut following = Following::default();
        loop {
            ticks.tick().await;
            let status = viewer.status();
            let Some(stalled) = self.follow(viewer, &status, &mut following) else {
                continue;
            };
            if stalled {
                let _ = viewer.stop().await;
            }
            let retry = self.reconnect.after(&status, Instant::now());
            self.schedule(retry);
            return status;
        }
    }
    /// One poll of [`Self::ended`], on the `status` it just read of
    /// `viewer`: `Some(stalled)` once the viewer stopped or stalled. A
    /// request for control is made only if the app's choice is still the
    /// one `status` read when the viewer takes it.
    fn follow(
        &mut self,
        viewer: &Viewer,
        status: &ViewerStatus,
        following: &mut Following,
    ) -> Option<bool> {
        if status.controlling {
            following.again = true;
        } else if status.reason == Some(ViewerReason::InputFailed)
            || (status.fresh && !status.control_allowed)
        {
            following.again = false;
        }
        if !following.handed && status.control_wanted.is_none() && status.fresh {
            following.handed = true;
            following.asked = Some(Instant::now());
            if self.control && following.again && viewer.ask_control(None).is_err() {
                // Stopped meanwhile: the choice is kept for the next one.
                following.handed = false;
            }
        }
        self.control = status.control_wanted.unwrap_or(self.control) && following.again;
        let stalled = self.reconnect.stalled(status);
        if stalled || status.state == ViewerState::Stopped {
            return Some(stalled);
        }
        self.config.quality = status.quality;
        if status.state == ViewerState::Streaming && status.presented.is_some() {
            self.reconnect.connected();
        }
        if following.again
            && status.control_wanted == Some(true)
            && status.fresh
            && !status.controlling
            && following
                .asked
                .is_none_or(|at| at.elapsed() >= CONTROL_RETRY)
        {
            following.asked = Some(Instant::now());
            let _ = viewer.ask_control(Some(true));
        }
        None
    }
    /// The control choice the next viewer starts with, asked for once its
    /// picture is current unless the app asked that viewer first. During
    /// [`Self::ended`] the choice follows the app's instead: call
    /// [`Viewer::request_control`] there.
    pub fn remember_control(&mut self, enabled: bool) {
        self.control = enabled;
    }
    /// The preset the next viewer starts with; [`Self::ended`] keeps it in
    /// step with [`Viewer::set_quality`] by itself.
    pub fn remember_quality(&mut self, preset: QualityPreset) {
        self.config.quality = preset;
    }
    fn schedule(&mut self, retry: Option<Retry>) {
        self.next = match retry {
            None => Next::Done,
            Some(retry) => {
                if retry.drop_h265 {
                    self.config
                        .codecs
                        .retain(|codec| *codec != VideoCodec::H265);
                }
                Next::After(retry.delay)
            }
        };
    }
}
