//! The service: a loopback listener published as a pb-mapper TCP service,
//! TLS 1.3 under the shared identity with the computer ALPN, the bearer
//! token, then one call at a time per connection. Several connections may
//! run at once (a long `exec` beside screenshots); GUI calls still go one
//! at a time through the GUI lane.

use crate::backend::{GuiCall, GuiLane, Reply};
use pb_mapper_client::sdk::{Client, RegisterOptions, RegisterRequest, Registration, Transport};
use pb_mapper_computer_backend::ComputerBackend;
use pb_mapper_computer_proto::{
    ALPN, ComputerInvitation, DenyReason, Empty, Failure, FailureKind, Features, Header, HostInfo,
    JobsReply, PROTOCOL_VERSION, Request, valid_service,
};
use pb_mapper_computer_shell::{Jobs, exec, files};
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

struct State {
    identity: HostIdentity,
    acceptor: tokio_rustls::TlsAcceptor,
    gui: GuiLane,
    jobs: Jobs,
    options: ComputerOptions,
}

/// A running computer service. Dropping it without `stop` ends the accept
/// loop and every connection, and kills the jobs it started.
pub struct ComputerHost {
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
        let acceptor = identity.acceptor_for(ALPN).map_err(StartError::Identity)?;
        let (fingerprint, token) = identity.grant().map_err(StartError::Identity)?;
        let gui = GuiLane::start(factory).map_err(StartError::Backend)?;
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
        let state = Arc::new(State {
            identity: identity.clone(),
            acceptor,
            gui,
            jobs: Jobs::default(),
            options,
        });
        let cancel = CancellationToken::new();
        let accept = tokio::spawn(accept_loop(listener, state, cancel.clone()));
        Ok(Self {
            invitation,
            registration: Some(registration),
            cancel,
            accept: Some(accept),
            gui_stopped,
        })
    }

    /// The invitation a controller needs. Attach the desktop's own with
    /// `with_desktop` when this screen is also shared for the fallback.
    pub fn invitation(&self) -> &ComputerInvitation {
        &self.invitation
    }

    pub fn with_desktop(&mut self, desktop_invitation: String) {
        self.invitation.desktop = Some(desktop_invitation);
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
        Some(Header::Hello { version, token }) => {
            if !state.identity.token_matches(&token) {
                Err(DenyReason::Token)
            } else if version != PROTOCOL_VERSION {
                Err(DenyReason::Version)
            } else {
                // Only a controller with the token takes a place.
                controllers
                    .try_acquire_owned()
                    .map_err(|_| DenyReason::Busy)
            }
        }
        _ => return Err("the first message was not a hello".into()),
    };
    drop(handshaking);
    let _place = match admitted {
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
    loop {
        let header: Option<Header> = wire::read_header(&mut stream, IDLE)
            .await
            .map_err(|e| e.to_string())?;
        let Some(Header::Call { id, json, binary }) = header else {
            return Ok(());
        };
        let total = json as usize + binary as usize;
        if json == 0 || total > wire::MAX_PAYLOAD {
            return Err("a call breaks the framing".into());
        }
        let payload = wire::read_payload_of(&mut stream, total)
            .await
            .map_err(|e| e.to_string())?;
        let (json, data) = payload.split_at(json as usize);
        let reply = match serde_json::from_slice::<Request>(json) {
            Err(error) => Reply::error(&Failure::invalid(format!("unreadable request: {error}"))),
            Ok(Request::Forward(forward)) => {
                return self::forward(&state, &mut stream, id, forward.port).await;
            }
            Ok(request) => {
                let name = request.name();
                dispatch(&state, request, data)
                    .await
                    .unwrap_or_else(|failure| {
                        tracing::debug!(op = name, %failure, "computer call failed");
                        Reply::error(&failure)
                    })
            }
        };
        send(&mut stream, id, reply).await?;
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

async fn dispatch(state: &State, request: Request, data: &[u8]) -> Result<Reply, Failure> {
    let options = &state.options;
    match request {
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
            state.gui.call(GuiCall::Info(Box::new(info))).await
        }
        Request::Screenshot(request) => state.gui.call(GuiCall::Screenshot(request)).await,
        Request::Input(request) => state.gui.call(GuiCall::Input(request)).await,
        Request::Windows(request) => state.gui.call(GuiCall::Windows(request)).await,
        Request::Focus(request) => state.gui.call(GuiCall::Focus(request)).await,
        Request::Launch(request) => {
            // Arguments make a launch a command line (`cmd.exe /c …`).
            if !request.args.is_empty() {
                allowed(options.shell, "launching with arguments, like the shell,")?;
            }
            state.gui.call(GuiCall::Launch(request)).await
        }
        Request::UiTree(request) => state.gui.call(GuiCall::UiTree(request)).await,
        Request::UiAct(request) => state.gui.call(GuiCall::UiAct(request)).await,
        Request::Exec(request) => {
            allowed(options.shell, "the shell")?;
            Reply::ok(&exec(request).await?)
        }
        Request::Spawn(request) => {
            allowed(options.shell, "the shell")?;
            Reply::ok(&state.jobs.spawn(request)?)
        }
        Request::Jobs => Reply::ok(&JobsReply {
            jobs: state.jobs.list(),
        }),
        Request::JobOutput(request) => Reply::ok(&state.jobs.output(&request)?),
        Request::JobKill(job) => {
            state.jobs.kill(job.job)?;
            Reply::ok(&Empty {})
        }
        Request::ReadFile(request) => {
            allowed(options.files, "file access")?;
            let (reply, bytes) = files::read(&request).await?;
            Reply::with_binary(&reply, bytes)
        }
        Request::WriteFile(request) => {
            allowed(options.files, "file access")?;
            Reply::ok(&files::write(&request, data).await?)
        }
        Request::ListDir(request) => {
            allowed(options.files, "file access")?;
            Reply::ok(&files::list(&request).await?)
        }
        Request::Forward(_) => Err(Failure::invalid("forward is answered before dispatch")),
        Request::Unknown => Err(Failure::unsupported(
            "this host does not know that request; update pb-mapper on it",
        )),
    }
}
