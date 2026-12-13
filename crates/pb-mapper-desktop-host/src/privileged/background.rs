//! The helper service's own host: configured by the app, owned by the
//! service, which keeps sharing while the app is closed.
pub use crate::platform::windows::helper::background::{
    ControlReply, Options, Ready, Settings, Snapshot, configure, configure_with_identity,
    end_session, issue, issue_numbered, operators, pair, readiness, restore_display_mode,
    revoke_agent, revoke_scope, set_control_allowed, set_keep_awake, status, status_of, stop,
};
use crate::{Host, Result, StopReason, error};
use pb_mapper_client::sdk::RelayTransport;
use std::io;

/// Where a resumed background host publishes: the relay, credential and
/// carrier this computer uses now, with its LAN-first choice.
#[derive(Clone, Debug)]
pub struct ResumeTarget {
    pub server: String,
    /// The credential's namespace.
    pub namespace: u64,
    pub credential: String,
    pub relay_transport: RelayTransport,
    pub lan_first: bool,
    pub keep_awake: bool,
}

impl Options {
    /// What resuming the `saved` background host configures: its service,
    /// display and permissions, restored at startup again, published through
    /// `target`. A host saved on another relay or namespace moves there only
    /// with `move_relay`, since moving changes its invitation; otherwise
    /// `ErrorKind::PermissionDenied`.
    pub fn resume(saved: &Snapshot, target: ResumeTarget, move_relay: bool) -> Result<Options> {
        let settings = saved
            .settings
            .clone()
            .filter(|_| saved.configured)
            .ok_or_else(|| error("no saved background host to resume"))?;
        let here = saved.server.as_deref() == Some(target.server.as_str())
            && saved.namespace == Some(target.namespace);
        if !move_relay && !here {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "this computer is shared on another relay or credential namespace; moving it changes its invitation",
            ));
        }
        Ok(Options {
            server: target.server,
            credential: target.credential,
            relay_transport: target.relay_transport,
            settings: Settings {
                auto_start: true,
                keep_awake: target.keep_awake,
                ..settings
            },
            lan_first: target.lan_first,
        })
    }
}

/// Hand a running local host over to the service under the same invitation.
/// It stops first, so that no two owners ever publish one desktop: its
/// viewer hears `Restarting` and reconnects when the service resumes this
/// invitation at once (`resumes_at_once`: the same identity and service, and
/// a helper that needs no setup), else `HostStopped`, rather than retrying a
/// host that may never come. Then the service is configured with the host's
/// identity.
pub async fn adopt(host: Host, options: Options, resumes_at_once: bool) -> Result<Snapshot> {
    let identity = host.identity().clone();
    let reason = if resumes_at_once {
        StopReason::Restarting
    } else {
        StopReason::HostStopped
    };
    host.stop_with(reason).await?;
    configure_with_identity(options, identity).await
}
