//! What `regression` and `regression_cli` share: a relay in this process.
//! `regression_cli` includes this file by path.
//!
//! Every relay here is listening by the time a case knows its address, so
//! peers connect without waiting for one to start.

use std::net::SocketAddr;
use std::time::Duration;

use pb_mapper_auth::{
    ADMIN_KEY_ID, AuthConfig, AuthRuntime, IssuedTemporaryKey, write_admin_key_file,
};
use pb_mapper_server::run_server_on_listener;
use pb_mapper_testkit::{TEST_ADMIN_KEY, admin_key_bytes};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::credential::StateDir;

/// A relay in this process, on a socket it bound before it started, so nothing
/// else can take the port in between.
///
/// The server under test is `run_server_with_auth_config`'s: the same
/// `AuthRuntime::from_process` and `run_server_on_listener`, with the bind
/// moved ahead of them.
pub(crate) struct InProcessRelay {
    pub(crate) addr: SocketAddr,
    auth: AuthRuntime,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
    // Last, so the directory goes only after the relay is told to stop.
    _state: StateDir,
}

impl InProcessRelay {
    pub(crate) async fn start(config: AuthConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = StateDir(config.state_dir.clone());
        let auth = AuthRuntime::from_process(config).await.unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let shutdown = shutdown.clone();
            let auth = auth.clone();
            async move {
                run_server_on_listener(listener, shutdown, None, false, auth)
                    .await
                    .unwrap();
            }
        });
        Self {
            addr,
            auth,
            shutdown,
            task,
            _state: state,
        }
    }

    /// Stop the server, which must not have failed, then the auth actor that
    /// holds the state directory's lock, so the directory can go.
    pub(crate) async fn stop(mut self) {
        self.shutdown.cancel();
        (&mut self.task).await.unwrap();
        self.auth.shutdown_actor().await;
    }
}

impl Drop for InProcessRelay {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
    }
}

/// Issue temporary keys into `config`'s state before a relay starts on it, one
/// per label, so the relay has to load them from disk.
pub(crate) async fn issue_before_start<const N: usize>(
    config: &AuthConfig,
    labels: [&str; N],
) -> [IssuedTemporaryKey; N] {
    let _ = std::fs::remove_dir_all(&config.state_dir);
    write_admin_key_file(&config.state_dir.join("admin.key"), TEST_ADMIN_KEY, true).unwrap();
    let runtime = AuthRuntime::start(admin_key_bytes(), config.clone())
        .await
        .unwrap();
    let admin = runtime
        .authenticate_presented(ADMIN_KEY_ID, &admin_key_bytes())
        .unwrap();
    let mut issued = Vec::with_capacity(N);
    for label in labels {
        issued.push(
            runtime
                .issue(&admin, Duration::from_secs(120), Some(label.to_string()))
                .await
                .unwrap(),
        );
    }
    // The actor holds `auth.lock` until it ends; the relay takes it next.
    runtime.shutdown_actor().await;
    issued.try_into().unwrap()
}
