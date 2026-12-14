//! The service: a loopback listener published as a pb-mapper TCP service,
//! TLS 1.3 under the shared identity with the computer ALPN, the bearer
//! token, then one call at a time per connection. Several connections may
//! run at once (a long `exec` beside screenshots); GUI calls still go one
//! at a time through the GUI lane.

use crate::backend::{GuiCall, GuiLane, GuiSession, Reply};
use pb_mapper_client::sdk::{Client, RegisterOptions, RegisterRequest, Registration, Transport};
use pb_mapper_computer_backend::ComputerBackend;
use pb_mapper_computer_proto::{
    ALPN, ComputerInvitation, DenyReason, Empty, Failure, FailureKind, Features, Header, HostInfo,
    JobsReply, PROTOCOL_VERSION, Request, valid_service,
};
use pb_mapper_computer_shell::{Jobs, exec, files};
use pb_mapper_desktop_access::{Channel, PauseReason, Permit, Refusal};
use pb_mapper_desktop_transport::{HostIdentity, wire};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const HANDSHAKE: Duration = Duration::from_secs(15);
/// Connections still in their handshake, bounded apart from the
/// controllers: a peer without the token takes no controller's place, and
/// holds at most this many tasks.
const PENDING: usize = 16;
/// An idle controller connection is closed after this; the agent reconnects.
const IDLE: Duration = Duration::from_secs(30 * 60);
const READY: Duration = Duration::from_secs(20);

/// What the host serves, and where.
#[derive(Debug, Clone)]
pub struct ComputerOptions {
    /// `computer:<name>`.
    pub service: String,
    /// `exec`, `spawn` and jobs.
    pub shell: bool,
    /// Reading, writing and listing files.
    pub files: bool,
    /// Local TCP ports `forward` may reach, such as 22 for ssh.
    pub forward: Vec<u16>,
    /// The desktop service sharing this screen, reported by `info`.
    pub desktop_service: Option<String>,
    /// How the service is published: LAN first, then direct, then the relay
    /// by default.
    pub register: RegisterOptions,
    /// Controller connections served at once.
    pub max_connections: usize,
}

impl ComputerOptions {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            shell: true,
            files: true,
            forward: Vec::new(),
            desktop_service: None,
            register: RegisterOptions::default(),
            max_connections: 8,
        }
    }
}

#[derive(Debug)]
pub enum StartError {
    /// Not `computer:` and 1 to 119 of `[A-Za-z0-9._:-]`.
    InvalidService(String),
    Identity(std::io::Error),
    Listen(std::io::Error),
    Register(pb_mapper_client::sdk::Error),
    /// The relay did not confirm the service in time.
    NotReady,
    Backend(Failure),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidService(service) => write!(
                f,
                "{service:?} is not a computer service name (computer:NAME, letters, digits, . _ : -)"
            ),
            Self::Identity(_) => f.write_str("the host identity is unusable"),
            Self::Listen(_) => f.write_str("cannot listen on loopback"),
            Self::Register(_) => f.write_str("cannot publish the computer service"),
            Self::NotReady => {
                f.write_str("the relay did not confirm the computer service within 20 s")
            }
            Self::Backend(failure) => write!(f, "the native backend did not start: {failure}"),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Identity(e) | Self::Listen(e) => Some(e),
            Self::Register(e) => Some(e),
            Self::Backend(e) => Some(e),
            Self::InvalidService(_) | Self::NotReady => None,
        }
    }
}

type ExchangeSource = Arc<std::sync::Mutex<std::sync::Weak<pb_mapper_exchange::Slot>>>;

struct State {
    exchange: ExchangeSource,
    identity: HostIdentity,
    acceptor: tokio_rustls::TlsAcceptor,
    gui: GuiLane,
    jobs: std::sync::Mutex<std::collections::HashMap<u32, Arc<Jobs>>>,
    options: ComputerOptions,
}

/// A running computer service. Dropping it without `stop` ends the accept
/// loop and every connection, and kills the jobs it started.
pub struct ComputerHost {
    exchange: ExchangeSource,
    identity: HostIdentity,
    invitation: ComputerInvitation,
    registration: Option<Registration>,
    cancel: CancellationToken,
    accept: Option<tokio::task::JoinHandle<()>>,
    /// Drops the GUI calls still queued when the host stops.
    gui_stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl ComputerHost {
    /// Serve this computer through `client` with the native backend.
    pub async fn start(
        client: &Client,
        identity: &HostIdentity,
        options: ComputerOptions,
    ) -> Result<Self, StartError> {
        Self::start_with(client, identity, options, crate::native).await
    }

    /// Serve with the backend `factory` makes on the GUI thread.
    pub async fn start_with<B, F>(
        client: &Client,
        identity: &HostIdentity,
        options: ComputerOptions,
        factory: F,
    ) -> Result<Self, StartError>
    where
        B: ComputerBackend,
        F: FnOnce() -> Result<B, Failure> + Send + 'static,
    {
        if !valid_service(&options.service) {
            return Err(StartError::InvalidService(options.service));
        }
        if identity.is_paired() && identity.access().is_none() {
            return Err(StartError::Identity(std::io::Error::other(
                "start the paired desktop host before the computer service",
            )));
        }
        let acceptor = identity.acceptor_for(ALPN).map_err(StartError::Identity)?;
        let (fingerprint, token) = identity.grant().map_err(StartError::Identity)?;
        let gui = GuiLane::start(
            factory,
            identity.activity().clone(),
            identity.operators().clone(),
        )
        .map_err(StartError::Backend)?;
        let gui_stopped = gui.stopper();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(StartError::Listen)?;
        let local = listener.local_addr().map_err(StartError::Listen)?;
        let registration = client
            .register_with_options(
                RegisterRequest {
                    key: options.service.clone(),
                    local_addr: local.to_string(),
                    transport: Transport::Tcp,
                    // TLS carries the session end to end.
                    codec: false,
                    force_namespace: false,
                },
                options.register,
            )
            .await
            .map_err(StartError::Register)?;
        match tokio::time::timeout(READY, registration.wait_ready()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(StartError::Register(error)),
            Err(_) => return Err(StartError::NotReady),
        }
        let invitation = ComputerInvitation {
            service: options.service.clone(),
            fingerprint,
            token,
            desktop: None,
        };
        let exchange = ExchangeSource::default();
        let state = Arc::new(State {
            exchange: exchange.clone(),
            identity: identity.clone(),
            acceptor,
            gui,
            jobs: Default::default(),
            options,
        });
        let cancel = CancellationToken::new();
        let accept = tokio::spawn(accept_loop(listener, state, cancel.clone()));
        Ok(Self {
            exchange,
            identity: identity.clone(),
            invitation,
            registration: Some(registration),
            cancel,
            accept: Some(accept),
            gui_stopped,
        })
    }

    /// The legacy invitation. In paired mode its token is view-only and
    /// cannot authenticate here. Use the desktop host's agent invitation
    /// and the SDK's `computer_from_desktop` with matching service names.
    /// Attach the legacy desktop's own invitation with
    /// `with_desktop` when this screen is also shared for the fallback.
    pub fn invitation(&self) -> &ComputerInvitation {
        &self.invitation
    }

    /// Explicit opt-in. Dropping the source closes the exchange even when
    /// the native service continues to run on its own.
    pub fn follow_exchange(&self, source: std::sync::Weak<pb_mapper_exchange::Slot>) {
        *self
            .exchange
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = source;
    }

    pub fn with_desktop(&mut self, desktop_invitation: String) {
        self.invitation.desktop = Some(desktop_invitation);
    }

    /// All operators sharing this device, including a linked desktop.
    pub fn operators(&self) -> pb_mapper_desktop_access::Roster {
        self.identity.access().map_or_else(
            || self.identity.operators().roster(),
            |access| access.roster(),
        )
    }

    /// True for the desktop whose operator pool this service uses.
    pub fn shares_operators(&self, screen: &HostIdentity) -> bool {
        self.identity.operators().same_room(screen.operators())
    }

    /// Change the live limits on a standalone or shared computer.
    pub fn set_control_limits(
        &self,
        limits: pb_mapper_desktop_access::ControlLimits,
    ) -> std::io::Result<()> {
        self.set_control_limits_with(limits, || Ok(()))
    }

    /// Persist before opening admission. The callback cannot re-enter
    /// the host while it holds admission.
    pub fn set_control_limits_with(
        &self,
        limits: pb_mapper_desktop_access::ControlLimits,
        save: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        self.identity.set_control_limits_with(limits, save)
    }

    pub fn service(&self) -> &str {
        &self.invitation.service
    }

    /// Withdraw the service, close every connection and kill every job.
    pub async fn stop(mut self) -> Result<(), pb_mapper_client::sdk::Error> {
        self.halt();
        if let Some(accept) = self.accept.take() {
            let _ = accept.await;
        }
        match self.registration.take() {
            Some(registration) => registration.stop().await,
            None => Ok(()),
        }
    }
}

impl ComputerHost {
    /// Nothing queued for the screen runs from now on, and every connection
    /// ends.
    fn halt(&self) {
        self.gui_stopped
            .store(true, std::sync::atomic::Ordering::Release);
        self.cancel.cancel();
    }
}

impl Drop for ComputerHost {
    fn drop(&mut self) {
        self.halt();
    }
}

async fn accept_loop(listener: TcpListener, state: Arc<State>, cancel: CancellationToken) {
    let controllers = Arc::new(Semaphore::new(state.options.max_connections.max(1)));
    let pending = Arc::new(Semaphore::new(PENDING));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => {
                let Ok((socket, _)) = accepted else { continue };
                // Too many handshakes under way: this one is not served.
                let Ok(handshaking) = Arc::clone(&pending).try_acquire_owned() else {
                    continue;
                };
                let state = Arc::clone(&state);
                let controllers = Arc::clone(&controllers);
                connections.spawn(async move {
                    if let Err(reason) = serve(state, socket, handshaking, controllers).await {
                        tracing::debug!(%reason, "computer connection ended");
                    }
                });
            }
        }
    }
    // Dropping the set aborts every connection; dropping the state with the
    // last of them kills the jobs.
    connections.shutdown().await;
}

impl State {
    fn admit(&self, token: &str) -> Result<Option<Permit>, DenyReason> {
        match self.identity.access() {
            Some(access) => access
                .admit(token, Channel::Native)
                .map(Some)
                .map_err(|reason| match reason {
                    Refusal::Revoked => DenyReason::Revoked,
                    Refusal::Busy => DenyReason::Busy,
                    Refusal::Denied => DenyReason::Token,
                }),
            None if !self.identity.is_paired() && self.identity.token_matches(token) => Ok(None),
            None => Err(DenyReason::Token),
        }
    }

    /// All connections of the same agent share the table, but a new
    /// invitation cannot look up an old job or read its output.
    fn jobs(&self, permit: Option<&Permit>) -> Result<Arc<Jobs>, Failure> {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        check(permit)?;
        let id = permit.map_or(0, Permit::participant);
        if let Some(authority) = self.identity.access() {
            let roster = authority.roster();
            jobs.retain(|id, _| roster.operators.iter().any(|m| m.participant == *id));
            check(permit)?;
        }
        Ok(jobs.entry(id).or_default().clone())
    }
}

fn check(permit: Option<&Permit>) -> Result<(), Failure> {
    if permit.is_some_and(|p| !p.live()) {
        Err(Failure::new(FailureKind::Revoked, "agent access withdrawn"))
    } else if permit.is_some_and(|p| !p.may_write()) {
        Err(paused())
    } else {
        Ok(())
    }
}

fn paused() -> Failure {
    Failure::new(
        FailureKind::ControlDenied,
        "agent input paused; wait for the owner and take a new screenshot",
    )
}

/// Hold the turn from admission to the end of the job, even while
/// waiting in an async queue. Read-only observation survives a pause.
fn authorize(permit: Option<&Permit>, request: &Request) -> Result<Option<Permit>, Failure> {
    let Some(permit) = permit else {
        return Ok(None);
    };
    if !permit.live() {
        return Err(Failure::new(FailureKind::Revoked, "agent access withdrawn"));
    }
    if matches!(
        request,
        Request::Info | Request::Operators | Request::Screenshot(_) | Request::Windows(_)
    ) {
        return Ok(Some(permit.clone()));
    }
    let access = permit.access();
    if !access.controls() {
        return Err(paused());
    }
    if let Request::InputAt { target, .. } = request
        && (target.access_revision != Some(access.revision)
            || target.participant != Some(access.participant))
    {
        return Err(Failure::new(
            FailureKind::Stale,
            "the input turn changed; take another screenshot",
        ));
    }
    if matches!(request, Request::Input(_))
        && (access.collaboration.is_some() || permit.requires_target())
    {
        return Err(Failure::new(
            FailureKind::Stale,
            "input requires a current screenshot",
        ));
    }
    if access.collaboration.is_some() {
        match request {
            Request::InputAt { input, .. } if !input.actions.iter().any(needs_confirmation) => {}
            Request::UiTree(_) => {}
            // Match the desktop upgrade. A sharing poll does not inject
            // input or ask the owner to confirm a change of turn.
            Request::Exchange => {
                return Err(Failure::new(
                    FailureKind::ControlDenied,
                    "sharing is unavailable during supervised control",
                ));
            }
            _ => {
                permit.pause(PauseReason::Confirmation);
                return Err(paused());
            }
        }
    }
    permit.bind(access.revision).map(Some).ok_or_else(paused)
}

fn needs_confirmation(action: &pb_mapper_computer_proto::Action) -> bool {
    use pb_mapper_computer_proto::{Action, Chord, KeyName};
    matches!(action, Action::Keys { chord }
        if Chord::parse(chord, cfg!(target_os = "macos")).is_ok_and(|c| c.key == Some(KeyName::Delete)))
}

async fn revoked(permit: Option<&Permit>) {
    match permit {
        Some(permit) => permit.cancelled().await,
        None => std::future::pending().await,
    }
}

/// One connection: the handshake under a `handshaking` permit, then, for a
/// controller with the token, the calls under a place of `controllers`.
async fn serve(
    state: Arc<State>,
    socket: TcpStream,
    handshaking: OwnedSemaphorePermit,
    controllers: Arc<Semaphore>,
) -> Result<(), String> {
    let _ = socket.set_nodelay(true);
    let mut stream = tokio::time::timeout(HANDSHAKE, state.acceptor.accept(socket))
        .await
        .map_err(|_| "TLS handshake timed out".to_string())?
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
    let hello: Option<Header> = wire::read_header(&mut stream, HANDSHAKE)
        .await
        .map_err(|e| format!("no hello: {e}"))?;
    let admitted = match hello {
        Some(Header::Hello { version, token }) => state.admit(&token).and_then(|permit| {
            if version != PROTOCOL_VERSION {
                return Err(DenyReason::Version);
            }
            controllers
                .try_acquire_owned()
                .map(|place| (place, permit))
                .map_err(|_| DenyReason::Busy)
        }),
        _ => return Err("the first message was not a hello".into()),
    };
    drop(handshaking);
    let (_place, permit) = match admitted {
        Ok(place) => place,
        Err(reason) => {
            tracing::warn!(?reason, "refused a computer controller");
            let _ = wire::write_message(&mut stream, &Header::Denied { reason }, None).await;
            return Ok(());
        }
    };
    wire::write_message(
        &mut stream,
        &Header::Welcome {
            version: PROTOCOL_VERSION,
        },
        None,
    )
    .await
    .map_err(|e| e.to_string())?;
    tracing::info!("a computer controller connected");
    let permit = permit.as_ref();
    // An exchange opens its own connection with the same hello. Wait
    // for a native request before counting this as an operator, or an
    // exchange-only disconnect could pause a supervised turn.
    let mut presence = None;
    // A capture is valid on precisely this authenticated GUI stream.
    let mut session = state.gui.session(permit);
    loop {
        let header: Option<Header> = tokio::select! {
            biased;
            () = revoked(permit) => return Ok(()),
            header = wire::read_header(&mut stream, IDLE) => header.map_err(|e| e.to_string())?,
        };
        let Some(Header::Call { id, json, binary }) = header else {
            return Ok(());
        };
        let total = json as usize + binary as usize;
        if json == 0 || total > wire::MAX_PAYLOAD {
            return Err("a call breaks the framing".into());
        }
        let payload = tokio::select! {
            biased;
            () = revoked(permit) => return Ok(()),
            body = wire::read_payload_of(&mut stream, total) => body.map_err(|e| e.to_string())?,
        };
        let (json, data) = payload.split_at(json as usize);
        let admitted = serde_json::from_slice::<Request>(json)
            .map_err(|error| Failure::invalid(format!("unreadable request: {error}")))
            .and_then(|request| {
                if presence.is_none() && !matches!(request, Request::Exchange) {
                    presence = permit.map(Permit::presence);
                }
                let authorized = authorize(permit, &request)?;
                // This stream can only access the explicitly enabled room.
                // Its own capacity bounds transfers. It never injects GUI
                // input or runs jobs, so it needs no second GUI seat.
                if !matches!(
                    request,
                    Request::Info
                        | Request::Operators
                        | Request::Screenshot(_)
                        | Request::Windows(_)
                        | Request::UiTree(_)
                        | Request::Jobs
                        | Request::JobOutput(_)
                        | Request::ReadFile(_)
                        | Request::ListDir(_)
                        | Request::Exchange
                        | Request::Unknown
                ) {
                    session.reserve(state.identity.operators())?;
                }
                Ok((authorized, request))
            });
        let reply = match admitted {
            Err(failure) => Reply::error(&failure),
            Ok((authorized, request)) => {
                let permit = authorized.as_ref();
                if matches!(request, Request::Exchange) {
                    check(permit).map_err(|e| e.to_string())?;
                    let room = state
                        .exchange
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .upgrade()
                        .and_then(|slot| slot.get());
                    let Some(room) = room else {
                        let failure =
                            Failure::new(FailureKind::Disabled, "exchange is disabled on the host");
                        return send(&mut stream, id, Reply::error(&failure)).await;
                    };
                    let Some(channel) = room.try_admit(pb_mapper_exchange::Sender::Agent) else {
                        let failure = Failure::new(FailureKind::Busy, "exchange is full");
                        return send(&mut stream, id, Reply::error(&failure)).await;
                    };
                    return tokio::select! {
                        biased;
                        () = revoked(permit) => Ok(()),
                        () = room.cancelled() => Ok(()),
                        result = async {
                            let ready = Reply::ok(&Empty {}).map_err(|e| e.to_string())?;
                            send(&mut stream, id, ready).await?;
                            channel.serve(&mut stream)
                                .await
                                .map_err(|e| e.to_string())
                        } => result,
                    };
                }
                if let Request::Forward(forward) = request {
                    check(permit).map_err(|e| e.to_string())?;
                    return tokio::select! {
                        biased;
                        () = revoked(permit) => Ok(()),
                        result = self::forward(&state, &mut stream, id, forward.port) => result,
                    };
                }
                let name = request.name();
                dispatch(&state, permit, &session, request, data)
                    .await
                    .unwrap_or_else(|failure| {
                        tracing::debug!(op = name, %failure, "computer call failed");
                        Reply::error(&failure)
                    })
            }
        };
        tokio::select! {
            biased;
            () = revoked(permit) => return Ok(()),
            sent = send(&mut stream, id, reply) => sent?,
        }
    }
}

async fn send<S: AsyncWrite + Unpin>(stream: &mut S, id: u64, reply: Reply) -> Result<(), String> {
    // A reply too large for one record is answered as that failure, so the
    // controller learns it and the connection stays up.
    let reply = if reply.json.len() + reply.binary.len() > wire::MAX_PAYLOAD {
        Reply::error(&Failure::failed(
            "the reply is larger than 4 MiB; ask for less",
        ))
    } else {
        reply
    };
    let Reply { mut json, binary } = reply;
    let header = Header::Reply {
        id,
        json: json.len() as u32,
        binary: binary.len() as u32,
    };
    json.extend_from_slice(&binary);
    wire::write_message(stream, &header, Some(&json))
        .await
        .map_err(|e| e.to_string())
}

async fn forward<S: AsyncRead + AsyncWrite + Unpin>(
    state: &State,
    stream: &mut S,
    id: u64,
    port: u16,
) -> Result<(), String> {
    if !state.options.forward.contains(&port) {
        let failure = Failure::new(
            FailureKind::Disabled,
            format!("port {port} is not forwarded; start the host with --forward {port}"),
        );
        return send(stream, id, Reply::error(&failure)).await;
    }
    let mut local = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(local) => local,
        Err(error) => {
            let failure = Failure::failed(format!("nothing answers on port {port}: {error}"));
            return send(stream, id, Reply::error(&failure)).await;
        }
    };
    let _ = local.set_nodelay(true);
    send(stream, id, Reply::ok(&Empty {}).map_err(|f| f.to_string())?).await?;
    tracing::info!(port, "forwarding a controller connection");
    tokio::io::copy_bidirectional(stream, &mut local)
        .await
        .map(drop)
        .map_err(|e| e.to_string())
}

fn allowed(enabled: bool, what: &str) -> Result<(), Failure> {
    if enabled {
        Ok(())
    } else {
        Err(Failure::new(
            FailureKind::Disabled,
            format!("{what} is turned off on this host"),
        ))
    }
}

async fn dispatch(
    state: &State,
    permit: Option<&Permit>,
    session: &GuiSession,
    request: Request,
    data: &[u8],
) -> Result<Reply, Failure> {
    if !matches!(
        request,
        Request::Info | Request::Operators | Request::Screenshot(_) | Request::Windows(_)
    ) {
        check(permit)?;
    }
    let options = &state.options;
    match request {
        Request::Operators => {
            let roster = state
                .identity
                .access()
                .map_or_else(|| state.identity.operators().roster(), |a| a.roster());
            Reply::ok(&pb_mapper_computer_proto::access::OperatorView {
                me: session.participant(),
                roster,
            })
        }
        Request::Info => {
            let info = HostInfo {
                os: std::env::consts::OS.into(),
                os_version: String::new(),
                hostname: pb_mapper_computer_shell::hostname(),
                user: std::env::var("USER")
                    .or_else(|_| std::env::var("USERNAME"))
                    .unwrap_or_default(),
                version: env!("CARGO_PKG_VERSION").into(),
                displays: Vec::new(),
                permissions: Default::default(),
                features: Features {
                    gui: false,
                    accessibility: false,
                    shell: options.shell,
                    files: options.files,
                    forward: options.forward.clone(),
                },
                desktop_service: options.desktop_service.clone(),
            };
            state
                .gui
                .call(permit, session, GuiCall::Info(Box::new(info)))
                .await
        }
        Request::Screenshot(request) => {
            state
                .gui
                .call(permit, session, GuiCall::Screenshot(request))
                .await
        }
        Request::Input(request) => {
            state
                .gui
                .call(permit, session, GuiCall::Input(request, None))
                .await
        }
        Request::InputAt { input, target } => {
            state
                .gui
                .call(permit, session, GuiCall::Input(input, Some(target)))
                .await
        }
        Request::Windows(request) => {
            state
                .gui
                .call(permit, session, GuiCall::Windows(request))
                .await
        }
        Request::Focus(request) => {
            state
                .gui
                .call(permit, session, GuiCall::Focus(request))
                .await
        }
        Request::Launch(request) => {
            // Arguments make a launch a command line (`cmd.exe /c …`).
            if !request.args.is_empty() {
                allowed(options.shell, "launching with arguments, like the shell,")?;
            }
            state
                .gui
                .call(permit, session, GuiCall::Launch(request))
                .await
        }
        Request::UiTree(request) => {
            state
                .gui
                .call(permit, session, GuiCall::UiTree(request))
                .await
        }
        Request::UiAct(request) => {
            state
                .gui
                .call(permit, session, GuiCall::UiAct(request))
                .await
        }
        Request::Exec(request) => {
            allowed(options.shell, "the shell")?;
            let Some(permit) = permit else {
                return Reply::ok(&exec(request).await?);
            };
            let result = pb_mapper_computer_shell::exec_until(
                request,
                permit.cancelled(),
                |cancelled, confirmed| permit.task_ended(cancelled, confirmed),
            )
            .await;
            Reply::ok(&result?)
        }
        Request::Spawn(request) => {
            allowed(options.shell, "the shell")?;
            let jobs = state.jobs(permit)?;
            let Some(permit) = permit else {
                return Reply::ok(&jobs.spawn(request)?);
            };
            let guard = permit.clone();
            let end = guard.clone();
            let reply = jobs.spawn_until(
                request,
                async move { end.cancelled().await },
                move |cancelled, confirmed| guard.task_ended(cancelled, confirmed),
            )?;
            Reply::ok(&reply)
        }
        Request::Jobs => Reply::ok(&JobsReply {
            jobs: state.jobs(permit)?.list(),
        }),
        Request::JobOutput(request) => Reply::ok(&state.jobs(permit)?.output(&request)?),
        Request::JobKill(job) => {
            state.jobs(permit)?.kill(job.job)?;
            Reply::ok(&Empty {})
        }
        Request::ReadFile(request) => {
            allowed(options.files, "file access")?;
            let (reply, bytes) = files::read(&request).await?;
            Reply::with_binary(&reply, bytes)
        }
        Request::WriteFile(request) => {
            allowed(options.files, "file access")?;
            Reply::ok(&files::write_while(&request, data, || check(permit)).await?)
        }
        Request::ListDir(request) => {
            allowed(options.files, "file access")?;
            Reply::ok(&files::list(&request).await?)
        }
        Request::Forward(_) | Request::Exchange => Err(Failure::invalid(
            "stream upgrades are answered before dispatch",
        )),
        Request::Unknown => Err(Failure::unsupported(
            "this host does not know that request; update pb-mapper on it",
        )),
    }
}
