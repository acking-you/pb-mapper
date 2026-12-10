//! Relay orchestration and the serialized routing-manager event loop.
//!
//! ```text
//! listener task ---- Accept -------+
//! control tasks ---- Register -----+-> ManagerTask loop -> routing maps / quotas
//! subscriber ------- Subcribe -----+                    -> ConnTask responses
//! provider stream -- Stream/Ack ---+
//! ```
//!
//! The manager loop is the single writer for connection IDs, registrations, pending
//! streams, per-namespace counts, and rate limits. Socket I/O runs in spawned connection
//! tasks and communicates with this state only through typed tasks.

use std::sync::Arc;
use std::time::Instant;

use pb_mapper_auth::{AuthConfig, AuthRuntime};
use pb_mapper_core::config::{
    control_io_timeout, keep_alive_from_env, server_lease_sweep_interval,
};
use pb_mapper_protocol::secure::ServerSecurity;
use tokio::net::{TcpListener, ToSocketAddrs};
use tokio_util::sync::CancellationToken;

use crate::connection::handle_listener;
use crate::manager::{TaskManager, TrySendError};
#[cfg(feature = "relay-quic")]
use crate::quic;
use crate::routing::{
    NamespaceRateLimits, PendingStreams, ReplacementWaiters, RoutingConfig, ServerConnMap,
};
use crate::task::ManagerTask;
use crate::{DirectServerConfig, RelayServerOptions, ServerStatusInfo, direct};

mod inventory;
mod lease;
mod router;
mod subscribe;

/// Run a server that takes its keep-alive setting from the environment.
///
/// Callers that own the setting — the binary, and the UI, which has a toggle for
/// it — should use [`run_server_with_shutdown`] and pass it explicitly.
pub async fn run_server<A: ToSocketAddrs>(addr: A) -> std::io::Result<()> {
    run_server_with_shutdown(addr, CancellationToken::new(), None, keep_alive_from_env()).await
}

pub async fn run_server_with_shutdown<A: ToSocketAddrs>(
    addr: A,
    shutdown_token: CancellationToken,
    status_channel: Option<
        tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<ServerStatusInfo>>,
    >,
    keep_alive: bool,
) -> std::io::Result<()> {
    run_server_with_auth_config(
        addr,
        shutdown_token,
        status_channel,
        keep_alive,
        AuthConfig::default(),
    )
    .await
}

pub async fn run_server_with_auth_config<A: ToSocketAddrs>(
    addr: A,
    shutdown_token: CancellationToken,
    status_channel: Option<
        tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<ServerStatusInfo>>,
    >,
    keep_alive: bool,
    auth_config: AuthConfig,
) -> std::io::Result<()> {
    let auth = AuthRuntime::from_process(auth_config)
        .await
        .map_err(std::io::Error::other)?;
    let listener = pb_mapper_core::listener::bind_first(addr).await?;
    run_server_on_listener(listener, shutdown_token, status_channel, keep_alive, auth).await
}

pub async fn run_server_on_listener(
    listener: TcpListener,
    shutdown_token: CancellationToken,
    status_channel: Option<
        tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<ServerStatusInfo>>,
    >,
    keep_alive: bool,
    auth: AuthRuntime,
) -> std::io::Result<()> {
    run_server_on_listener_with_direct(
        listener,
        shutdown_token,
        status_channel,
        keep_alive,
        auth,
        None,
    )
    .await
}

pub async fn run_server_on_listener_with_direct(
    listener: TcpListener,
    shutdown_token: CancellationToken,
    status_channel: Option<
        tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<ServerStatusInfo>>,
    >,
    keep_alive: bool,
    auth: AuthRuntime,
    direct_config: Option<DirectServerConfig>,
) -> std::io::Result<()> {
    run_server_on_listener_with_options(
        listener,
        shutdown_token,
        status_channel,
        keep_alive,
        auth,
        RelayServerOptions {
            direct: direct_config,
            quic: None,
        },
    )
    .await
}

pub async fn run_server_on_listener_with_options(
    listener: TcpListener,
    shutdown_token: CancellationToken,
    status_channel: Option<
        tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<ServerStatusInfo>>,
    >,
    keep_alive: bool,
    auth: AuthRuntime,
    options: RelayServerOptions,
) -> std::io::Result<()> {
    let (capability, stun_task) = direct::bind(options.direct)
        .await?
        .map(|stun| (stun.capability, stun.task))
        .unzip();
    let direct_state = direct::DirectState::new(capability);
    let security = ServerSecurity::new(auth);
    let manager = TaskManager::new();
    let config = RoutingConfig::from_env();

    let listen_addr = listener.local_addr()?;
    tracing::info!(
        event = "pb_server_listening",
        listen_addr = %listen_addr,
        control_timeout = ?control_io_timeout(),
        "pb-mapper server is listening"
    );
    crate::tcp_tuning::log_idle_restart();

    // Clients reach QUIC at the IP they reached TCP at, so a listener on the
    // other address family is one some of them cannot use.
    if let Some(quic) = &options.quic
        && quic.listen.is_ipv6() != listen_addr.is_ipv6()
    {
        tracing::warn!(
            event = "relay_quic_family_mismatch",
            tcp = %listen_addr,
            quic = %quic.listen,
            "QUIC and TCP listen on different address families; clients on TCP's cannot use QUIC"
        );
    }
    let quic_stop = CancellationToken::new();
    #[cfg(feature = "relay-quic")]
    let (quic_task, quic_capability) = quic::start(
        options.quic,
        security.clone(),
        manager.get_task_sender(),
        quic_stop.clone(),
    )
    .await?
    .map(|quic| (quic.task, quic.endpoint))
    .unzip();
    #[cfg(not(feature = "relay-quic"))]
    let (quic_task, quic_capability): (
        Option<tokio_util::task::AbortOnDropHandle<()>>,
        Option<Arc<pb_mapper_protocol::command::QuicEndpoint>>,
    ) = {
        if options.quic.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "binary built without relay-quic",
            ));
        }
        (None, None)
    };
    let task_sender = manager.get_task_sender();
    let shutdown_token_clone = shutdown_token.clone();

    let listener_handle = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = shutdown_token_clone.cancelled() => {
                tracing::info!("Listener shutdown requested");
            }
            result = handle_listener(task_sender, listener, keep_alive) => {
                if let Err(e) = result {
                    tracing::error!("Listener error: {}", snafu::Report::from_error(e));
                }
            }
        }
    }));

    let start_time = std::time::Instant::now();

    let status_forward_handle = status_channel.map(|mut receiver| {
        let status_sender = manager.get_task_sender();
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            while let Some(response_sender) = receiver.recv().await {
                if status_sender
                    .send(ManagerTask::StatusQuery { response_sender })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }))
    });

    let shutdown_handle = {
        let shutdown_sender = manager.get_task_sender();
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            shutdown_token.cancelled().await;
            let _ = shutdown_sender.send(ManagerTask::Shutdown).await;
        }))
    };

    // Drives lease expiry. A tick is a request to sweep, not a deadline: it is
    // dropped rather than queued behind a busy manager, since the next tick asks
    // for the same thing and a backlog of sweeps would only pile up while the loop
    // was already too busy to serve them.
    let sweep_handle = {
        let sweep_sender = manager.get_task_sender();
        let sweep_interval = server_lease_sweep_interval();
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(sweep_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                // A tick that finds the queue full is dropped, not retried: the
                // next tick asks for the same sweep, and a backlog of them would
                // only grow while the manager was already behind.
                if let Err(TrySendError::Closed(_)) =
                    sweep_sender.try_send(ManagerTask::SweepServerLeases)
                {
                    break;
                }
            }
        }))
    };

    let mut router = Router::new(
        manager,
        direct_state,
        security,
        quic_capability,
        config,
        start_time,
    );
    loop {
        // `None` cannot happen while the manager holds its own sender.
        let Some(task) = router.manager.wait_for_task().await else {
            break;
        };

        router.reap_finished_tasks();
        if stun_task.as_ref().is_some_and(|task| task.is_finished()) {
            router.direct_state.capability = None;
        }
        if router.handle(task).is_break() {
            break;
        }
    }

    // Abort first, then wait. Dropping a JoinHandle after abort() does not
    // wait for the task to drop its AuthRuntime clone, so a UI restart can
    // still see auth.lock held.
    router.connection_tasks.abort_all();
    while router.connection_tasks.join_next().await.is_some() {}
    // The QUIC listener drains its own connection tasks before it ends.
    quic_stop.cancel();
    if let Some(task) = quic_task {
        let _ = task.await;
    }
    // The STUN task too: its UDP port must be free again by the time this
    // returns, for a relay restarted in the same process.
    abort_and_wait(
        [listener_handle, shutdown_handle, sweep_handle]
            .into_iter()
            .chain(status_forward_handle)
            .chain(stun_task),
    )
    .await;
    // The replay log's writer too, before the state directory is let go: a
    // relay restarted on it in this process must find the log its own.
    router.security.close_replay_log().await;
    router.security.auth().shutdown_actor().await;
    tracing::info!("Server shutdown completed");
    Ok(())
}

/// The routing manager's state, and the one place that changes it.
///
/// Connection IDs, registrations, pending streams, per-namespace counts and rate
/// limits have a single writer: the relay's routing loop, which hands each task to
/// [`Router::handle`]. Nothing here awaits. The loop's only await is the receive
/// that produced the task, and a handler that waited on a connection's mailbox
/// would stall every other service, heartbeat and retirement behind it.
struct Router {
    manager: TaskManager,
    /// Registered control connections, by service key.
    server_conn_map: ServerConnMap,
    pending_streams: PendingStreams,
    replacement_waiters: ReplacementWaiters,
    namespace_rate_limits: NamespaceRateLimits,
    config: RoutingConfig,
    next_server_generation: u64,
    direct_state: direct::DirectState,
    /// Connection tasks and suspicion timers, aborted when the relay stops.
    connection_tasks: tokio::task::JoinSet<()>,
    security: ServerSecurity,
    quic_capability: Option<Arc<pb_mapper_protocol::command::QuicEndpoint>>,
    start_time: Instant,
}

async fn abort_and_wait(
    handles: impl IntoIterator<Item = tokio_util::task::AbortOnDropHandle<()>>,
) {
    let handles: Vec<_> = handles.into_iter().collect();
    for handle in &handles {
        handle.abort();
    }
    for handle in handles {
        let _ = handle.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::ImutableKey;
    use pb_mapper_auth::{AuthConfig, AuthRuntime};
    use pb_mapper_core::test_support::TempPath;
    use pb_mapper_protocol::command::CONTROL_PROTOCOL_V2;

    /// A direct setup's fallback to the relay is pinned to the registration
    /// and generation its grant named, so no replacement can serve it. Once
    /// its subscribe has given that registration up, or the registration is
    /// gone, it is refused as a subscribe pinned to one that never existed
    /// is, not told to wait for a replacement until its recovery deadline.
    #[tokio::test]
    async fn a_pinned_subscribe_is_refused_once_its_provider_cannot_serve_it() {
        use crate::ConnTask;

        let state_dir = TempPath::new("pinned-subscribe");
        let auth = AuthRuntime::from_isolated_state(AuthConfig {
            state_dir: state_dir.to_path_buf(),
            ..AuthConfig::default()
        })
        .await
        .unwrap();
        let mut router = Router::new(
            TaskManager::new(),
            direct::DirectState::new(None),
            ServerSecurity::new(auth.clone()),
            None,
            RoutingConfig::from_env(),
            Instant::now(),
        );
        let key: ImutableKey = crate::compose_service_key(0, "echo");
        let provider = router.manager.get_conn_id(std::iter::empty()).unwrap();
        let (provider_sender, provider_mailbox) = kanal::bounded_async(MAILBOX_CAPACITY);
        let _ = router.handle(ManagerTask::Register {
            key: key.clone(),
            conn_id: provider,
            need_codec: false,
            is_datagram: false,
            protocol_version: CONTROL_PROTOCOL_V2,
            conn_sender: provider_sender,
            retire_token: CancellationToken::new(),
            direct: None,
        });
        let Ok(Some(ConnTask::RegisterResp { generation, .. })) = provider_mailbox.try_recv()
        else {
            panic!("the provider was not registered");
        };
        let pin = (provider, generation);

        let subscriber = router.manager.get_conn_id(std::iter::empty()).unwrap();
        let (subscriber_sender, subscriber_mailbox) = kanal::bounded_async(MAILBOX_CAPACITY);
        let subscribe = |router: &mut Router, selected, excluded_server_conns| {
            let _ = router.handle(ManagerTask::Subcribe {
                key: key.clone(),
                conn_id: subscriber,
                conn_sender: subscriber_sender.clone(),
                excluded_server_conns,
                selected: Some(selected),
            });
            match subscriber_mailbox.try_recv() {
                Ok(Some(answer)) => answer,
                other => panic!("the subscribe was not answered: {other:?}"),
            }
        };

        // What a subscribe pinned to a registration that does not exist hears.
        let ConnTask::SubcribeFailed {
            code: missing,
            retryable: true,
            ..
        } = subscribe(&mut router, (provider, generation + 1), Vec::new())
        else {
            panic!("a subscribe pinned to no registration was not refused");
        };

        // The pinned registration takes the stream request, and never
        // acknowledges it: the subscribe suspects it and asks again without it.
        assert!(matches!(
            subscribe(&mut router, pin, Vec::new()),
            ConnTask::SubcribeResp { .. }
        ));
        let _ = router.handle(ManagerTask::SuspectServerConn {
            key: key.clone(),
            conn_id: provider,
            generation,
        });
        let answer = subscribe(&mut router, pin, vec![pin]);
        assert!(
            matches!(&answer, ConnTask::SubcribeFailed { code, retryable: true, .. } if *code == missing),
            "a pinned subscribe whose provider was suspected heard {answer:?}"
        );

        // Its registration ends.
        let _ = router.handle(ManagerTask::DeRegisterServerConn {
            key: key.clone(),
            conn_id: provider,
        });
        let answer = subscribe(&mut router, pin, vec![pin]);
        assert!(
            matches!(&answer, ConnTask::SubcribeFailed { code, retryable: true, .. } if *code == missing),
            "a pinned subscribe whose provider is gone heard {answer:?}"
        );

        drop(router);
        auth.shutdown_actor().await;
        drop(auth);
    }

    /// The capacity of a connection's `ConnTask` mailbox; the value does not
    /// matter here.
    const MAILBOX_CAPACITY: usize = 8;
}
