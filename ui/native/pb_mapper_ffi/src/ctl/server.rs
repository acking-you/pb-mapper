//! The listener that lives inside the running UI process.
//!
//! Spawned onto the runtime `PbMapperHandle` already owns, holding a clone of
//! the same state the FFI mutates — so a command from a terminal and a click in
//! the window go through exactly the same code.

use std::sync::Arc;
use std::time::Duration;

use pb_mapper::desktop::{
    DesktopConnector,
    exchange::{Error, Refusal, SshStream},
};
use pb_mapper_ssh::{Proxy, Source};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::ctl::endpoint;
use crate::ctl::proto::{self, FrameError, PROTOCOL_VERSION, Request, Response};
use crate::ctl::{Command, Origin, dispatch};
use crate::error::CtlError;
use crate::state::PbMapperState;

/// How long a peer has to send its request once connected, and to take its
/// answer once written. The command line does each at once, so one silent
/// for this long never will, and its connection's task ends rather than
/// waiting on it for as long as the app runs. The command itself takes as
/// long as it takes.
const PEER_WAIT: Duration = Duration::from_secs(10);

/// Shared only after this instance has claimed its own control socket.
pub(crate) struct Proxies {
    pub viewer: Proxy<DesktopConnector>,
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    pub agent: Arc<pb_mapper_computer_gateway::AgentProxy>,
}

impl Proxies {
    pub fn local() -> Option<Arc<Self>> {
        if cfg!(any(target_os = "android", target_os = "ios")) {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        Some(Arc::new(Self {
            viewer: Proxy::new(&exe, Source::Viewer).ok()?,
            #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
            agent: Arc::new(Proxy::new(&exe, Source::Agent).ok()?),
        }))
    }

    async fn connect(&self, agent: bool, target: &str) -> Result<SshStream, Error> {
        if agent {
            #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
            return self.agent.connect(target).await;
            #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
            return Err(Refusal::Disabled.into());
        }
        self.viewer.connect(target).await
    }
}

async fn serve_one<S>(
    state: Arc<Mutex<PbMapperState>>,
    proxies: Option<Arc<Proxies>>,
    mut stream: S,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request: Request =
        match tokio::time::timeout(PEER_WAIT, proto::read_frame(&mut stream)).await {
            Ok(Ok(request)) => request,
            Ok(Err(e)) => {
                tracing::debug!("control: unreadable request: {e}");
                let response = Response::err(&CtlError::invalid_argument(format!(
                    "could not read the request: {e}"
                )));
                answer(&mut stream, &response).await;
                return;
            }
            Err(_) => {
                tracing::debug!("control: no request within {PEER_WAIT:?}");
                return;
            }
        };

    // Version before command, so a mismatch is reported as itself rather than
    // as an unknown field somewhere inside.
    if request.v > PROTOCOL_VERSION {
        let response = Response::err(&CtlError::invalid_argument(format!(
            "this pb-mapper UI speaks control protocol v{PROTOCOL_VERSION}, \
             the caller asked for v{}. Restart the UI to pick up the newer build.",
            request.v
        )))
        .with_id(request.id);
        answer(&mut stream, &response).await;
        return;
    }

    if let Command::SshProxy { agent, target } = request.command {
        let result = match proxies {
            Some(proxies) => proxies.connect(agent, &target).await,
            None => Err(Refusal::Disabled.into()),
        };
        match result {
            Ok(remote) => {
                let ready = Response::ok(None, None).with_id(request.id);
                if matches!(
                    tokio::time::timeout(PEER_WAIT, proto::write_frame(&mut stream, &ready)).await,
                    Ok(Ok(()))
                ) {
                    let _ = remote.bridge(&mut stream).await;
                }
            }
            Err(error) => {
                let message = match error {
                    Error::Refused(Refusal::Missing | Refusal::Conflict | Refusal::Disabled) => {
                        "SSH profile expired. Reopen SSH on the selected computer in pb-mapper."
                            .to_owned()
                    }
                    Error::Refused(Refusal::Busy) => {
                        "SSH is busy. Close an unused session or try again shortly.".to_owned()
                    }
                    _ => error.to_string(),
                };
                answer(
                    &mut stream,
                    &Response::err(&CtlError::io(message)).with_id(request.id),
                )
                .await;
            }
        }
        return;
    }

    let id = request.id;
    let response = dispatch(&state, request.command, Origin::Cli)
        .await
        .with_id(id);
    answer(&mut stream, &response).await;
}

/// Writes `response`, for at most [`PEER_WAIT`].
async fn answer<S: AsyncWrite + Unpin>(stream: &mut S, response: &Response) {
    match tokio::time::timeout(PEER_WAIT, proto::write_frame(stream, response)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::debug!("control: could not answer: {e}"),
        Err(_) => tracing::debug!("control: the answer was not taken within {PEER_WAIT:?}"),
    }
}

/// Start listening. Returns an error if the endpoint cannot be claimed, which
/// the caller should treat as "run as a window only" rather than as fatal — a
/// GUI that refuses to open because a pipe is unavailable would be a poor
/// trade.
pub fn start(
    state: Arc<Mutex<PbMapperState>>,
    shutdown: CancellationToken,
    proxies: Option<Arc<Proxies>>,
) -> std::io::Result<String> {
    let name = endpoint::endpoint();

    #[cfg(windows)]
    {
        // A named pipe serves one client per instance, so the loop hands the
        // connected instance off and immediately creates the next.
        let mut server = endpoint::bind_first(&name)?;
        let loop_name = name.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    result = server.connect() => {
                        if let Err(e) = result {
                            tracing::warn!("control: accept failed: {e}");
                            break;
                        }
                        let connected = std::mem::replace(
                            &mut server,
                            match endpoint::bind_next(&loop_name) {
                                Ok(next) => next,
                                Err(e) => {
                                    tracing::error!("control: could not open the next pipe instance: {e}");
                                    break;
                                }
                            },
                        );
                        tokio::spawn(serve_one(state.clone(), proxies.clone(), connected));
                    }
                }
            }
            tracing::info!("control server stopped");
        });
    }

    #[cfg(unix)]
    {
        let listener = endpoint::bind_first(&name)?;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    result = listener.accept() => match result {
                        Ok((stream, _)) => {
                            tokio::spawn(serve_one(state.clone(), proxies.clone(), stream));
                        }
                        Err(e) => {
                            tracing::warn!("control: accept failed: {e}");
                            break;
                        }
                    },
                }
            }
            tracing::info!("control server stopped");
        });
    }

    tracing::info!("control server listening on {name}");
    Ok(name)
}

/// Send one command to a running UI and read its answer.
pub async fn request(command: Command) -> Result<(Response, endpoint::Stream), FrameError> {
    let name = endpoint::endpoint();
    let mut stream = endpoint::connect(&name).await?;
    let request = Request {
        v: PROTOCOL_VERSION,
        id: None,
        command,
    };
    proto::write_frame(&mut stream, &request).await?;
    Ok((proto::read_frame(&mut stream).await?, stream))
}
