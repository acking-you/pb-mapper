//! The driver's connections over time: the remote desktop session a call
//! opens when it needs the fallback, kept while calls use it, let go of
//! when none has for a while, and closed for good with the driver.

use super::{AgentConnector, AgentExchange, Driver, Tier};
use crate::actions::{Activity, ActivityLog, InProgress};
use crate::desktop::DesktopLink;
use crate::remote::{Remote, let_go};
use pb_mapper_computer_proto::{Failure, FailureKind};
use pb_mapper_computer_sessions::{
    Application, ApplicationState, LastPicture, PictureState, Recovery, Source, ms, unix_ms,
};
use pb_mapper_desktop_viewer::{ViewerReason, ViewerState};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

impl Driver {
    pub fn activity(&self) -> Vec<Activity> {
        self.inner
            .activity
            .get()
            .map_or_else(Vec::new, |log| log.recent(self.caller))
    }

    pub fn record_tool(&self, name: &'static str) -> InProgress<&ActivityLog> {
        self.inner
            .activity
            .get_or_init(Default::default)
            .begin(self.caller, name)
    }

    /// HTTP response bodies finish independently of their request.
    pub fn record_download(&self) -> InProgress<Arc<ActivityLog>> {
        self.inner
            .activity
            .get_or_init(Default::default)
            .begin_owned(self.caller, "receive_file")
    }

    /// One local sequence owns this driver's input until it finishes.
    /// A person can still take over from the host or the viewer.
    pub fn sequence(
        &self,
    ) -> Result<
        (
            tokio::sync::RwLockWriteGuard<'_, ()>,
            tokio::sync::watch::Receiver<u64>,
        ),
        Failure,
    > {
        let stop = self.inner.stop_steps.subscribe();
        let guard = self
            .inner
            .scripts
            .try_write()
            .map_err(|_| Failure::new(FailureKind::Busy, "another input is active"))?;
        Ok((guard, stop))
    }

    pub fn single_input(&self) -> Result<tokio::sync::RwLockReadGuard<'_, ()>, Failure> {
        self.inner
            .scripts
            .try_read()
            .map_err(|_| Failure::new(FailureKind::Busy, "a sequence is active"))
    }

    pub fn interrupt_steps(&self) {
        self.inner
            .stop_steps
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    pub fn exchange_tier(&self) -> Tier {
        if self.inner.remote.is_some() && (!self.implied || !self.has_desktop()) {
            Tier::Native
        } else {
            Tier::Desktop
        }
    }

    /// A saved desktop is sufficient. Use the independent agent channel
    /// when explicitly configured, never a merely inferred native identity.
    pub fn exchange(&self) -> Result<AgentExchange, Failure> {
        if self.closed() {
            return Err(let_go());
        }
        self.check_grant()?;
        let peer = self.inner.exchange.get_or_init(|| {
            pb_mapper_exchange::Peer::new(AgentConnector {
                machine: Arc::downgrade(&self.inner),
                tier: self.exchange_tier(),
            })
        });
        if self.closed() || self.inner.revoked.load(Ordering::Acquire) {
            peer.close();
            return Err(let_go());
        }
        Ok(pb_mapper_exchange::Endpoint::Remote(peer.clone()))
    }

    /// A local read. In particular, this does not renew the idle lease.
    pub fn session_state(&self) -> pb_mapper_computer_sessions::SessionState {
        let mut snapshot = self.inner.sessions.snapshot();
        snapshot.recovery = Some(self.recovery(None));
        snapshot
    }

    /// Explicit observation. Read the native roster without consuming a
    /// video seat, or join the on-demand desktop when it is the only path.
    /// The passive alternative is [Self::session_state].
    pub async fn operators(
        &self,
    ) -> Result<pb_mapper_computer_proto::access::OperatorView, Failure> {
        use pb_mapper_computer_proto::{FailureKind, Request, access::OperatorView};
        use pb_mapper_desktop_proto::protocol::CAPABILITY_OPERATORS;
        let wait = Duration::from_secs(10);
        self.check_grant()?;
        if self.closed() {
            return Err(let_go());
        }
        if self.implied
            && let Some(view) = self
                .state()
                .link
                .as_ref()
                .and_then(|link| link.viewer.operators())
        {
            return Ok(view);
        }
        if let Ok((view, _, _)) = self
            .try_native::<OperatorView>(super::Via::Auto, Request::Operators, true, wait, None)
            .await?
        {
            if !view.valid() {
                return Err(Failure::failed("invalid operator roster from the computer"));
            }
            self.check_grant()?;
            if self.closed() {
                return Err(let_go());
            }
            self.inner.sessions.native_operators(Some(view.clone()));
            return Ok(view);
        }
        let link = self.desktop().await?;
        if !link
            .viewer
            .status()
            .capabilities
            .iter()
            .any(|c| c == CAPABILITY_OPERATORS)
        {
            return Err(Failure::unsupported(
                "the desktop does not support operator cursors",
            ));
        }
        let mut changes = link.viewer.watch(Duration::from_millis(33));
        let ready = changes.wait_for(|s| s.operators.is_some() || s.state == ViewerState::Stopped);
        tokio::time::timeout(wait, ready)
            .await
            .map_err(|_| Failure::new(FailureKind::Timeout, "no operator roster arrived"))?
            .map_err(|_| let_go())?
            .operators
            .clone()
            .ok_or_else(let_go)
    }

    /// Record a caller's application observation without contacting the
    /// computer or recording a URL, request, credentials or error text.
    pub fn report_application(&self, state: Option<ApplicationState>) {
        self.state().application = state.map(|s| (s, Instant::now(), unix_ms()));
    }

    /// Local diagnostics. A gateway supplies its actual (idle, sweep)
    /// durations. Standalone drivers have no default idle timer.
    pub fn recovery(&self, policy: Option<(Duration, Duration)>) -> Recovery {
        let now = Instant::now();
        let state = self.state();
        let view = state.link.as_ref().map(|link| link.viewer.status());
        let native = self.inner.remote.as_ref();
        let last_picture = state
            .last_picture
            .map(|(source, at, observed_at)| LastPicture {
                source,
                observed_at,
                age_ms: ms(now.saturating_duration_since(at)),
            });
        let picture = if self.inner.revoked.load(Ordering::Acquire)
            || view
                .as_ref()
                .is_some_and(|s| s.reason == Some(ViewerReason::Revoked))
        {
            PictureState::Revoked
        } else if view
            .as_ref()
            .is_some_and(|s| s.reason == Some(ViewerReason::SecureDesktop))
        {
            PictureState::SecureDesktop
        } else if self.inner.reading.load(Ordering::Relaxed) != 0 {
            PictureState::Waiting
        } else if let Some(problem) = state.picture_problem {
            problem
        } else if let Some(last) = &last_picture {
            let active = match last.source {
                Source::AgentDesktop => view
                    .as_ref()
                    .is_some_and(|s| s.state == ViewerState::Streaming),
                Source::AgentNative => native.is_some_and(Remote::connected),
                Source::Viewer => false,
            };
            if active && last.age_ms < ms(super::CAPTURE_LIFETIME) && !state.captures.is_empty() {
                PictureState::Recent
            } else {
                PictureState::LastPicture
            }
        } else {
            PictureState::Never
        };
        let remaining = |elapsed| policy.map(|(idle, _)| ms(idle.saturating_sub(elapsed)));
        Recovery {
            source: "controller",
            observed_at: unix_ms(),
            age_ms: 0,
            picture,
            last_picture,
            application: state
                .application
                .map(|(state, at, observed_at)| Application {
                    state,
                    observed_at,
                    source: "caller_report",
                    age_ms: ms(now.saturating_duration_since(at)),
                }),
            native_retry_in_ms: state
                .native_paused
                .filter(|until| *until > now)
                .map(|until| ms(until - now)),
            native_idle_in_ms: native.and_then(Remote::gui_idle).and_then(remaining),
            desktop_idle_in_ms: state
                .link_used
                .filter(|_| view.is_some_and(|s| s.state != ViewerState::Stopped))
                .and_then(|at| remaining(now.saturating_duration_since(at))),
            idle_sweep_ms: policy.map(|(_, sweep)| ms(sweep)),
        }
    }

    /// Whether it holds a live connection now: to the computer service, or
    /// a remote desktop session that has not stopped. Making a driver
    /// connects nothing, and one being connected is not connected yet.
    pub fn connected(&self) -> bool {
        self.inner.remote.as_ref().is_some_and(Remote::connected)
            || self.state().link.as_ref().is_some_and(|link| link.alive())
    }

    /// The remote desktop session, connected now if there is none alive.
    pub(super) async fn desktop(&self) -> Result<Arc<DesktopLink>, Failure> {
        self.open_desktop(false).await
    }

    /// Called only by an operator who approved the legacy room's possible
    /// codec switch. This choice expires with the connection.
    pub async fn open_legacy_video(&self) -> Result<(), Failure> {
        self.open_desktop(true).await.map(drop)
    }

    async fn open_desktop(&self, legacy: bool) -> Result<Arc<DesktopLink>, Failure> {
        let invitation = self.inner.desktop_invitation.as_ref().ok_or_else(|| {
            Failure::unsupported("no remote desktop is configured for the fallback")
        })?;
        let _connecting = self.inner.connecting.lock().await;
        self.check_grant()?;
        if self.closed() {
            return Err(let_go());
        }
        {
            let mut state = self.state();
            state.link_used = Some(Instant::now());
            if let Some(link) = state.link.as_ref()
                && link.alive()
            {
                return Ok(Arc::clone(link));
            }
        }
        let link = Arc::new(if legacy {
            DesktopLink::legacy(&self.inner.client, invitation, self.inner.connect).await?
        } else {
            DesktopLink::connect(&self.inner.client, invitation, self.inner.connect)
                .await
                .inspect_err(|failure| {
                    if failure.kind == pb_mapper_computer_proto::FailureKind::Revoked {
                        self.revoke();
                    }
                })?
        });
        // Asked under the lock `close` takes the session under, after it
        // said closed: a session kept here is one `close` then finds.
        let replaced = {
            let mut state = self.state();
            if self.closed() {
                None
            } else {
                state.link_used = Some(Instant::now());
                Some(state.link.replace(Arc::clone(&link)))
            }
        };
        let Some(replaced) = replaced else {
            // Let go of while it connected: nothing keeps the session.
            link.close().await;
            return Err(let_go());
        };
        self.inner.sessions.desktop(&link.viewer, true);
        if let Some(stopped) = replaced {
            stopped.close().await;
        }
        Ok(link)
    }

    /// Lets go of the connections no call used for `idle`: the remote
    /// desktop session, which streams, and holds input control once a call
    /// took it, for as long as it stays open, and idle connections to the
    /// computer service. The next call connects again.
    pub async fn release_idle(&self, idle: Duration) {
        let gui = self
            .inner
            .remote
            .as_ref()
            .is_some_and(|remote| remote.release_idle(idle));
        let link = {
            let mut state = self.state();
            let link = if state.link_used.is_some_and(|used| used.elapsed() >= idle) {
                state.link_used = None;
                state.link.take()
            } else {
                None
            };
            if gui || link.is_some() {
                state.needs_picture = true;
                state.captures.retain(|(_, capture)| match capture.source {
                    super::Source::Native { .. } => !gui,
                    super::Source::Desktop { .. } => link.is_none(),
                });
                if gui {
                    state.elements.clear();
                    self.inner.sessions.native_control(None);
                    self.inner.sessions.native_activity(None);
                    self.inner.sessions.native_operators(None);
                }
            }
            link
        };
        if let Some(link) = link {
            link.close().await;
        }
    }

    /// Both paths as they stand, connecting the desktop if it is configured.
    pub async fn status(&self) -> serde_json::Value {
        let desktop = match &self.inner.desktop_invitation {
            None => serde_json::json!({ "configured": false }),
            Some(invitation) => match self.desktop().await {
                Ok(link) => {
                    serde_json::json!({ "service": invitation.service, "session": link.describe() })
                }
                Err(failure) => {
                    serde_json::json!({ "service": invitation.service, "error": failure.to_string() })
                }
            },
        };
        let native = match &self.inner.remote {
            _ if self.phone_screen_only() => serde_json::json!({
                "configured": false, "reason":"separate_android_identity",
                "next":"Use the Android AI agents invitation for native tools. Screen controls are independent."
            }),
            None => serde_json::json!({ "configured": false }),
            Some(remote) => match self.info().await {
                Ok(info) => {
                    serde_json::json!({ "service": remote.invitation().service, "info": info })
                }
                Err(failure) => {
                    serde_json::json!({ "service": remote.invitation().service, "error": failure.to_string() })
                }
            },
        };
        serde_json::json!({ "source": "active_status", "observed_at": unix_ms(), "age_ms": 0,
            "computer_service": native, "remote_desktop": desktop })
    }

    /// Lets go of the computer for good: its remote desktop session ends,
    /// its idle connections close, and a call still waiting for its turn,
    /// or begun after, sends nothing and says the computer was let go of.
    /// It never waits for a session being connected: that one closes itself.
    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        self.inner.sessions.native_control(None);
        self.inner.sessions.native_activity(None);
        self.inner.sessions.native_operators(None);
        self.interrupt_steps();
        if let Some(peer) = self.inner.exchange.get() {
            peer.close();
        }
        if let Some(remote) = &self.inner.remote {
            remote.close();
        }
        let link = {
            let mut state = self.state();
            state.captures.clear();
            state.elements.clear();
            state.link.take()
        };
        if let Some(link) = link {
            link.close().await;
        }
    }
}
