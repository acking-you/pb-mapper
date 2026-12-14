//! The viewer of pb-mapper's remote desktop (protocol v2). `Viewer::connect`
//! returns once the host accepted; one spawned task then runs the session, racing its two halves
//! (`run`):
//!
//! - The reader decodes host messages. For every video record it queues
//!   the transport receipt before anything else, so the host's send credit
//!   covers units the sink later drops; then it hands the unit to the
//!   `VideoSink` and updates the state, cursor and stats slots. No FFI, Dart
//!   or decoder work happens on it.
//! - The writer writes `Outbound`'s messages, one per pick in priority
//!   order, and runs the 250 ms viewer tick.
//!
//! Input is authorised only by a presentation the sink validated, stamped by
//! Rust and preceded on the wire by that presentation. Receipts, probes,
//! cursor and input traffic never grant or renew anything.
//!
//! The sink keeps only the newest decodable frames (`sink`), recovery
//! asks for IDRs on a limited backoff (`recovery`), and when the consumer
//! falls behind the host is capped below what it can take (`fps_cap`). A
//! decoder that cannot recover ends the session with `decoder_failed`.
//!
//! Beside a session on a path the relay can stand in for, or on the relay
//! after direct fell back for a while, a standby session on the other path
//! waits to take its place (`standby`).
//!
//! Most apps use it through `pb-mapper-desktop`, which also has the host.
mod calls;
mod config;
mod error;
mod fps_cap;
mod mapping;
mod outbound;
mod recovery;
mod session;
mod shared;
mod sink;
mod standby;
mod stats;
mod status;
pub mod supervisor;
#[doc(hidden)]
pub mod test_support;
mod watch;

pub use config::{ConnectStage, Decoders, ViewerConfig};
pub use error::{ConnectError, DisplaySwitchError, InputError, UnlockError};
pub use sink::{AttachError, Pull, VideoConsumer, VideoSink, VideoUnit};
pub use status::{
    DecoderInfo, DecoderState, DesktopView, IntervalStats, NoticeInfo, PresentedInfo, VideoInfo,
    ViewerInputState, ViewerLink, ViewerNetwork, ViewerReason, ViewerState, ViewerStats,
    ViewerStatus,
};

pub use input::cursor::{CursorKind, CursorShape};
pub use input::{Button, DoubleClickGuard, Input, InputEvent, Key, cursor::CursorPosition};
pub use invite::{Invitation, InvitationError, InvitationFormat, valid_service};
pub use modes::{DisplayModeError, Mode, ModeList, ModeTarget};
pub use pb_mapper_desktop_proto::{DesktopContext, Display};
pub use protocol::{
    Adaptation, DesktopKind, HostOs, NoticeCode, RateModel, RejectReason, Route, SessionState,
    StateReason, StopReason, VideoSize,
};
pub use video::{
    EncodedFrame, KeyframeReason, QualityPreset, Resolution, VideoCodec, VideoFormat, VideoLimits,
    VideoRate,
};

use pb_mapper_desktop_proto::{input, invite, modes, protocol, video};
use pb_mapper_desktop_qos as qos;
use pb_mapper_desktop_transport::{security, wire};
use pb_mapper_exchange::{Connector, Endpoint, Peer, Pipe};
// The host that the tests connect to, at the paths they name it by.
#[cfg(test)]
use pb_mapper_desktop_host::*;

pub type Result<T> = io::Result<T>;
/// A failure as `ErrorKind::Other`: a message this crate writes, or an
/// error value, which stays the cause; either way its text is the failure's.
pub(crate) fn error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}

use outbound::{Barrier, Lifecycle, ModeRequest, Outbound};
use parking_lot::Mutex;
use pb_mapper_client::sdk::{
    Client, ConnectOptions, Connection, PathPolicy, TunnelMetrics, TunnelMetricsStream,
};
use pb_mapper_core::time::saturating_millis;
use protocol::{
    CAPABILITY_ARRIVAL_TIME, CAPABILITY_CURSOR_SHAPE, CAPABILITY_DISPLAY_MODE,
    CAPABILITY_DISPLAY_SWITCH, CAPABILITY_KEYFRAME_SEQ, CAPABILITY_PEER_CURSORS,
    CAPABILITY_PHYSICAL_KEYS, CAPABILITY_UNLOCK, CAPABILITY_WHEEL_HIRES, CURSOR_SLOTS, DisplayList,
    MAX_PEER_CURSORS, MAX_VIEWERS, ShapeSlot, StateRecord, UnlockSecret,
};
use session::{Shared, handshake};
use shared::*;
use standby::{ConnectionSlot, Plan, PlanBase, drive};
use stats::ViewerStatsAcc;
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

/// The TLS handshake, pinning included, must finish within this.
const TLS_TIMEOUT: Duration = Duration::from_secs(15);

// Embedders share a viewer across threads, and native threads own consumers.
const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<Viewer>();
    shared::<crate::VideoConsumer>();
};

/// Parameters for an exchange opened without joining a video room.
#[derive(Clone)]
pub struct DesktopConnector {
    client: Client,
    invitation: Invitation,
    options: ConnectOptions,
}

impl Connector for DesktopConnector {
    async fn connect(&self) -> pb_mapper_exchange::Result<Pipe> {
        Viewer::open_exchange(&self.client, &self.invitation, self.options).await
    }
}

pub type DesktopExchange = Endpoint<DesktopConnector>;

pub struct Viewer {
    shared: Arc<ViewerShared>,
    sink: Arc<VideoSink>,
    /// The live connection's tunnel, which a standby's replaces when it
    /// takes the session; `None` only for sessions over a test stream.
    connection: ConnectionSlot,
    cancel: CancellationToken,
    sharing: Option<DesktopConnector>,
    exchange: std::sync::OnceLock<Arc<Peer<DesktopConnector>>>,
    join: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Viewer {
    /// Returns only after the host's `Accepted`, or a typed rejection, pin or
    /// version failure. With `PathPolicy::Auto`, a host that offers standbys
    /// gets one beside a session that runs direct across the internet, on
    /// the relay, or beside one the relay carries after direct fell back for
    /// a while, direct; either takes the session's place when its own path
    /// fails (see [`Self::subscribe_metrics`]).
    pub async fn connect(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        config: ViewerConfig,
    ) -> std::result::Result<Self, ConnectError> {
        Self::connect_mode(client, invitation, options, config, false).await
    }

    /// Subscribe to JPEG stills without constraining the video room.
    /// Older hosts reject the empty list of video codecs before they can
    /// renegotiate a live room. A legacy JPEG stream requires explicit consent.
    pub async fn connect_stills(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
    ) -> std::result::Result<Self, ConnectError> {
        Self::connect_mode(
            client,
            invitation,
            options,
            ViewerConfig::new(vec![VideoCodec::Jpeg]),
            true,
        )
        .await
    }

    async fn connect_mode(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        config: ViewerConfig,
        stills: bool,
    ) -> std::result::Result<Self, ConnectError> {
        let base = (stills || options.path == PathPolicy::Auto).then(|| PlanBase {
            stills,
            client: client.clone(),
            invitation: invitation.clone(),
            options,
            config: config.clone(),
            #[cfg(test)]
            hooks: standby::Hooks::default(),
        });
        Self::connect_with(client, invitation, options, config, base).await
    }

    /// [`Self::connect`], with standbys as a test gives them.
    #[cfg(test)]
    pub(crate) async fn connect_with_hooks(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        config: ViewerConfig,
        hooks: standby::Hooks,
    ) -> std::result::Result<Self, ConnectError> {
        let base = PlanBase {
            stills: false,
            client: client.clone(),
            invitation: invitation.clone(),
            options,
            config: config.clone(),
            hooks,
        };
        Self::connect_with(client, invitation, options, config, Some(base)).await
    }

    async fn open(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        config: &ViewerConfig,
    ) -> std::result::Result<(pb_mapper_exchange::Stream, Connection), ConnectError> {
        // The service is public, so check what an SDK caller may have changed.
        if !valid_service(&invitation.service) {
            return Err(ConnectError::InvalidRequest);
        }
        config.progress(ConnectStage::Path);
        let (stream, connection) = client
            .connect_tcp(invitation.service.clone(), options)
            .await
            .map_err(|failure| ConnectError::Transport(io::Error::other(failure)))?;
        config.progress(ConnectStage::Identity);
        let name = quinn::rustls::pki_types::ServerName::try_from(security::NAME)
            .map_err(|failure| ConnectError::Transport(io::Error::other(failure)))?;
        let tls = security::client(invitation.fingerprint).map_err(ConnectError::Transport)?;
        let stream = match tokio::time::timeout(TLS_TIMEOUT, tls.connect(name, stream)).await {
            Err(_) => {
                return Err(ConnectError::Transport(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "desktop TLS handshake timed out",
                )));
            }
            Ok(Err(failure)) => {
                return Err(match security::handshake_failure(&failure) {
                    Some(security::HandshakeFailure::IdentityChanged) => {
                        ConnectError::IdentityChanged
                    }
                    Some(security::HandshakeFailure::VersionMismatch) => {
                        ConnectError::VersionMismatch
                    }
                    None => ConnectError::Transport(failure),
                });
            }
            Ok(Ok(stream)) => stream,
        };
        config.progress(ConnectStage::Authorizing);
        Ok((stream, connection))
    }

    /// Issue a single owner command over pinned TLS. This path takes no
    /// video seat, negotiates no codec and never retries an uncertain write.
    pub async fn manage(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        command: pb_mapper_desktop_proto::access::Command,
    ) -> std::result::Result<pb_mapper_desktop_proto::access::Receipt, ConnectError> {
        use pb_mapper_desktop_proto::access::Receipt;
        use protocol::{CAPABILITY_MANAGE, CAPABILITY_SHARED};
        let mut requested = vec![CAPABILITY_MANAGE.to_owned()];
        if command.action.needs_collaboration() {
            requested.push(CAPABILITY_SHARED.to_owned());
        }
        let reply: Receipt =
            Self::owner_call(client, invitation, options, requested, command).await?;
        if reply.request != command.request {
            return Err(ConnectError::Protocol("mismatched control receipt".into()));
        }
        Ok(reply)
    }

    /// Inspect the roster or revoke an individual agent as an owner.
    /// Only invitations issued with the manager permission can change
    /// limits or issue new agents. The secret is returned just once.
    pub async fn administer(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        command: pb_mapper_desktop_proto::access::AdminCommand,
    ) -> std::result::Result<pb_mapper_desktop_proto::access::Administration, ConnectError> {
        use pb_mapper_desktop_proto::access::{
            AdminAction, Administration, OperatorKind, Outcome, Role,
        };
        use protocol::{CAPABILITY_MANAGE, CAPABILITY_OPERATORS, CAPABILITY_SHARED};
        let requested = [CAPABILITY_MANAGE, CAPABILITY_SHARED, CAPABILITY_OPERATORS]
            .map(str::to_owned)
            .to_vec();
        let reply: Administration =
            Self::owner_call(client, invitation, options, requested, command).await?;
        if reply.request != command.request
            || !reply.roster.valid()
            || reply.access.role != Role::Owner
        {
            return Err(ConnectError::Protocol(
                "invalid administration receipt".into(),
            ));
        }
        let issued =
            command.action == AdminAction::InviteAgent && reply.outcome == Outcome::Applied;
        if issued != reply.invitation.is_some()
            || reply.invitation.as_deref().is_some_and(|text| {
                !reply.manager
                    || !reply.roster.operators.iter().any(|m| {
                        m.kind == OperatorKind::Agent && Some(m.participant) == reply.participant
                    })
                    || !Invitation::decode(text).is_ok_and(|agent| {
                        agent.format() == InvitationFormat::Agent
                            && agent.service == invitation.service
                            && agent.fingerprint == invitation.fingerprint
                    })
            })
        {
            return Err(ConnectError::Protocol(
                "invalid agent invitation receipt".into(),
            ));
        }
        Ok(reply)
    }

    async fn owner_call<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        requested: Vec<String>,
        command: T,
    ) -> std::result::Result<R, ConnectError> {
        if invitation.format() != invite::InvitationFormat::Owner {
            return Err(ConnectError::Denied);
        }
        let (mut stream, _connection) =
            Self::control_channel(client, invitation, options, requested).await?;
        tokio::time::timeout(Duration::from_secs(10), async {
            wire::write_message(&mut stream, &command, None)
                .await
                .map_err(|failure| ConnectError::Transport(failure.into()))?;
            let receipt = wire::read_header(&mut stream, Duration::from_secs(6))
                .await
                .map_err(|failure| ConnectError::Transport(failure.into()))?
                .ok_or_else(|| ConnectError::Protocol("missing control receipt".into()))?;
            Ok(receipt)
        })
        .await
        .map_err(|_| ConnectError::Transport(io::ErrorKind::TimedOut.into()))?
    }

    async fn control_channel(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        requested: Vec<String>,
    ) -> std::result::Result<(pb_mapper_exchange::Stream, Connection), ConnectError> {
        use protocol::{HostMessage, ViewerMessage};
        let config = ViewerConfig::new(Vec::new());
        let (mut stream, connection) = Self::open(client, invitation, options, &config).await?;
        let handshake = ViewerMessage::Authenticate {
            token: invitation.token_text(),
            codecs: Vec::new(),
            limits: config.limits,
            quality: config.quality,
            capabilities: requested.clone(),
            standby_for: None,
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            wire::write_message(&mut stream, &handshake, None)
                .await
                .map_err(|failure| ConnectError::Transport(failure.into()))?;
            match wire::read_header(&mut stream, Duration::from_secs(3))
                .await
                .map_err(|failure| ConnectError::Transport(failure.into()))?
            {
                Some(HostMessage::Accepted { capabilities, .. }) if capabilities == requested => {}
                Some(HostMessage::Rejected {
                    reason: RejectReason::Busy,
                }) => return Err(ConnectError::Busy),
                Some(HostMessage::Rejected { .. }) => return Err(ConnectError::Denied),
                _ => return Err(ConnectError::VersionMismatch),
            }
            Ok((stream, connection))
        })
        .await
        .map_err(|_| ConnectError::Transport(io::ErrorKind::TimedOut.into()))?
    }

    /// Make a lazy exchange client without joining a video room. The
    /// handshake must echo the extension before either side sends data.
    pub fn exchange_peer(
        client: Client,
        invitation: Invitation,
        options: ConnectOptions,
    ) -> Arc<Peer<DesktopConnector>> {
        Peer::new(DesktopConnector {
            client,
            invitation,
            options,
        })
    }

    /// The authenticated upgrade is shared by viewers and agents using
    /// a desktop invitation. A rejected extension never sends a request.
    pub async fn open_exchange(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
    ) -> pb_mapper_exchange::Result<Pipe> {
        use pb_mapper_exchange::{Error, Refusal};
        let (stream, connection) = Self::control_channel(
            client,
            invitation,
            options,
            vec![protocol::CAPABILITY_EXCHANGE.into()],
        )
        .await
        .map_err(|e| match e {
            ConnectError::Denied | ConnectError::VersionMismatch => {
                Error::Refused(Refusal::Disabled)
            }
            ConnectError::Busy => Error::Refused(Refusal::Busy),
            ConnectError::Transport(e) => Error::Io(e),
            ConnectError::IdentityChanged => Error::Refused(Refusal::IdentityChanged),
            _ => Error::Protocol,
        })?;
        Ok(Pipe::new(stream, Arc::new(connection)))
    }

    /// Shares this viewer's lifetime. Allocate the peer and its pipe
    /// cache only when the user opens sharing, never for video alone.
    pub fn exchange(&self) -> Option<DesktopExchange> {
        let sharing = self.sharing.as_ref()?;
        let peer = self.exchange.get_or_init(|| Peer::new(sharing.clone()));
        if self.cancel.is_cancelled() {
            peer.close();
            return None;
        }
        Some(Endpoint::Remote(peer.clone()))
    }

    async fn connect_with(
        client: &Client,
        invitation: &Invitation,
        options: ConnectOptions,
        config: ViewerConfig,
        base: Option<PlanBase>,
    ) -> std::result::Result<Self, ConnectError> {
        config.validate()?;
        let (stream, connection) = Self::open(client, invitation, options, &config).await?;
        let mut viewer = Self::start(
            stream,
            invitation.token_text(),
            config,
            Some(Arc::new(connection)),
            base,
        )
        .await?;
        viewer.sharing = Some(DesktopConnector {
            client: client.clone(),
            invitation: invitation.clone(),
            options,
        });
        Ok(viewer)
    }

    /// A session over a stream whose other end plays the host from
    /// `Authenticate` on: for embedders' tests, which have no host to reach.
    #[doc(hidden)]
    pub async fn over_stream_for_test<S>(
        stream: S,
        token: String,
        config: ViewerConfig,
    ) -> std::result::Result<Self, ConnectError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        config.validate()?;
        Self::start(stream, token, config, None, None).await
    }

    /// Authenticate over an established stream, then run the session on it.
    async fn start<S>(
        mut stream: S,
        token: String,
        config: ViewerConfig,
        connection: Option<Arc<Connection>>,
        base: Option<PlanBase>,
    ) -> std::result::Result<Self, ConnectError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let stills = base.as_ref().is_some_and(|plan| plan.stills);
        let accepted = handshake(&mut stream, token, &config, None, stills).await?;
        let plan = Plan::new(base, &accepted);
        tracing::info!(
            target: "pb_mapper_desktop::session",
            event = "desktop_viewer_connected",
            codec = ?accepted.codec,
            quality = ?accepted.quality,
        );
        let now = Instant::now();
        // This viewer always lists `cursor_shape`.
        let cursor_shapes = accepted
            .capabilities
            .iter()
            .any(|capability| capability == CAPABILITY_CURSOR_SHAPE);
        let peer_cursors = accepted
            .capabilities
            .iter()
            .any(|capability| capability == CAPABILITY_PEER_CURSORS);
        // This viewer always lists both: each is spoken if the host listed it.
        let listed = |wanted: &str| {
            accepted
                .capabilities
                .iter()
                .any(|capability| capability == wanted)
        };
        let outbound = Outbound::new(
            listed(CAPABILITY_ARRIVAL_TIME).then_some(now),
            listed(CAPABILITY_KEYFRAME_SEQ),
        );
        let shared = Arc::new(ViewerShared {
            state: Mutex::new(ViewerStateSlot {
                codec: accepted.codec,
                capabilities: accepted.capabilities,
                quality: accepted.quality,
                host: None,
                host_at: None,
                operator_seq: 0,
                operators: None,
                activity: None,
                network: ViewerNetwork::default(),
                route: None,
                link: None,
                paused: false,
                control_requested: false,
                control_wanted: None,
                local_reason: None,
                notice: None,
                stopped: None,
                entered_streaming: now,
            }),
            stats: Mutex::new(ViewerStatsAcc::new(now, config.limits.max_fps)),
            cursor: Mutex::new(CursorSlot::default()),
            peer_cursors: Mutex::new(PeerCursorsSlot::default()),
            shapes: Mutex::new(ShapeTable::default()),
            outbound,
        });
        let sink = VideoSink::for_session(
            Arc::downgrade(&shared),
            config.limits.max_fps,
            config.fps_override,
        );
        let cancel = CancellationToken::new();
        let connection: ConnectionSlot = Arc::new(Mutex::new(connection));
        let join = tokio::spawn(drive(
            stream,
            Arc::new(Shared {
                shared: shared.clone(),
                sink: sink.clone(),
                cancel: cancel.clone(),
                codec: accepted.codec,
                limits: config.limits,
                cursor_shapes,
                peer_cursors,
            }),
            connection.clone(),
            plan,
        ));
        Ok(Self {
            shared,
            sink,
            connection,
            cancel,
            sharing: None,
            exchange: Default::default(),
            join: tokio::sync::Mutex::new(Some(join)),
        })
    }

    /// The existing viewer tick's last path sample. Does not subscribe
    /// to video, update counters or request a connection.
    pub fn path_state(&self) -> Option<ViewerNetwork> {
        let state = self.shared.state.lock();
        state.stopped.is_none().then_some(state.network)
    }

    /// The live connection's tunnel, if any.
    fn tunnel(&self) -> Option<Arc<Connection>> {
        self.connection.lock().clone()
    }

    /// The figures of the tunnel the session runs over, sampled now: its
    /// path, the bytes it carried, the relay's health and the direct link.
    /// After a standby took the session's place, its tunnel's. `None` only
    /// for a session over a test stream.
    pub fn metrics(&self) -> Option<TunnelMetrics> {
        self.tunnel().map(|connection| connection.metrics())
    }

    /// [`Self::metrics`] at once, then every `every` and as the tunnel
    /// changes, until the session's tunnel stops: see
    /// [`TunnelMetricsStream`]. A standby that takes the session's place
    /// brings a tunnel of its own, and the stream of the one it replaced
    /// ends: subscribe again then.
    pub fn subscribe_metrics(&self, every: std::time::Duration) -> Option<TunnelMetricsStream> {
        self.tunnel()
            .map(|connection| connection.subscribe_metrics(every))
    }

    /// The session for polls: never waits on the network.
    pub fn status(&self) -> ViewerStatus {
        current_status(&self.shared, &self.sink)
    }

    /// What reads this viewer's status, apart from the viewer.
    pub(crate) fn status_handle(&self) -> ViewerStatusHandle {
        ViewerStatusHandle {
            shared: self.shared.clone(),
            sink: self.sink.clone(),
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(peer) = self.exchange.get() {
            peer.close();
        }
    }
}

#[cfg(test)]
mod tests;
