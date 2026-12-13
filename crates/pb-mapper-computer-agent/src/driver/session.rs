//! The driver's connections over time: the remote desktop session a call
//! opens when it needs the fallback, kept while calls use it, let go of
//! when none has for a while, and closed for good with the driver.

use super::Driver;
use crate::desktop::DesktopLink;
use crate::remote::{Remote, let_go};
use pb_mapper_computer_proto::Failure;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

impl Driver {
    /// A local read. In particular, this does not renew the idle lease.
    pub fn session_state(&self) -> pb_mapper_computer_sessions::SessionState {
        self.inner.sessions.snapshot()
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
        let native = match &self.inner.remote {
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
        serde_json::json!({ "computer_service": native, "remote_desktop": desktop })
    }

    /// Lets go of the computer for good: its remote desktop session ends,
    /// its idle connections close, and a call still waiting for its turn,
    /// or begun after, sends nothing and says the computer was let go of.
    /// It never waits for a session being connected: that one closes itself.
    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        self.inner.sessions.native_control(None);
        self.inner.sessions.native_activity(None);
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
