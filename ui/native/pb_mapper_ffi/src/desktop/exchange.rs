//! Local picker paths stop at this boundary. No remote tool takes a path
//! on the viewer. A transfer never holds the host or the viewer lock.
use super::CtlError;
use crate::handle::PbMapperHandle;
use parking_lot::Mutex;
use pb_mapper::desktop::{
    DesktopExchange,
    exchange::{Connector, Endpoint, Error, Refusal, valid_login},
};
use serde::Deserialize;
use serde_json::{Value, json};
use slab::Slab;
use std::{num::NonZeroU16, path::PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Transfers {
    active: Mutex<Slab<Progress>>,
}

struct Progress {
    id: String,
    cancel: CancellationToken,
    bytes: (u64, u64),
}

// Only this guard can release its slot. The callback borrows the guard,
// so no progress update can land on a later transfer.
struct Running<'a> {
    transfers: &'a Transfers,
    slot: usize,
    cancel: CancellationToken,
}

impl Transfers {
    fn start(&self, id: String) -> Result<Running<'_>, CtlError> {
        let mut active = self.active.lock();
        if active.len() >= 4 || active.iter().any(|(_, p)| p.id == id) {
            return Err(CtlError::already_in_progress("file transfer busy"));
        }
        let cancel = CancellationToken::new();
        let slot = active.insert(Progress {
            id,
            cancel: cancel.clone(),
            bytes: (0, 0),
        });
        Ok(Running {
            transfers: self,
            slot,
            cancel,
        })
    }

    fn read<T>(&self, id: &str, read: impl FnOnce(&Progress) -> T) -> Option<T> {
        self.active
            .lock()
            .iter()
            .find(|(_, p)| p.id == id)
            .map(|(_, p)| read(p))
    }
}

impl Running<'_> {
    fn update(&self, done: u64, total: u64) {
        self.transfers.active.lock()[self.slot].bytes = (done, total);
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.transfers.active.lock().remove(self.slot);
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    #[serde(rename = "exchange_enable")]
    Enable {
        directory: PathBuf,
        ssh: bool,
        login: Option<String>,
    },
    #[serde(rename = "exchange_ssh_host")]
    SshHost {
        session: Option<String>,
        login: Option<String>,
    },
    #[serde(rename = "exchange_ssh_profile")]
    SshProfile {
        session: String,
        computer: Option<String>,
        login: Option<String>,
    },
    #[serde(rename = "exchange_disable")]
    Disable { session: String },
    #[serde(rename = "exchange_snapshot")]
    Snapshot {
        host: bool,
        computer: Option<String>,
        session: Option<String>,
        since: Option<u64>,
        ssh: Option<pb_mapper_ssh::Displayed>,
    },
    #[serde(rename = "exchange_publish")]
    Publish {
        host: bool,
        computer: Option<String>,
        session: String,
        clipboard: bool,
        text: String,
    },
    #[serde(rename = "exchange_transfer")]
    Transfer {
        host: bool,
        computer: Option<String>,
        session: String,
        transfer: String,
        path: PathBuf,
        name: Option<String>,
        id: Option<String>,
    },
    #[serde(rename = "exchange_progress")]
    Progress { transfer: String },
    #[serde(rename = "exchange_cancel")]
    Cancel { transfer: String },
    #[serde(rename = "exchange_ssh")]
    Ssh {
        session: String,
        computer: Option<String>,
        login: Option<String>,
        local_port: Option<NonZeroU16>,
    },
}

fn failure(e: Error) -> CtlError {
    match &e {
        Error::Refused(Refusal::NoControl) => {
            CtlError::new(crate::error::ErrorCode::ControlDenied, e.to_string())
        }
        Error::LocalPort { source, .. } if source.kind() == std::io::ErrorKind::AddrInUse => {
            CtlError::address_in_use(e.to_string())
        }
        Error::LocalPort { .. } => {
            CtlError::new(crate::error::ErrorCode::InvalidAddress, e.to_string())
        }
        Error::Refused(Refusal::Invalid) => CtlError::invalid_argument(e.to_string()),
        Error::Refused(Refusal::Disabled | Refusal::SshUnavailable) => {
            CtlError::unsupported(e.to_string())
        }
        Error::Refused(Refusal::Conflict | Refusal::Missing) => CtlError::not_found(e.to_string()),
        Error::Refused(Refusal::Busy) => CtlError::already_in_progress(e.to_string()),
        Error::Refused(Refusal::IdentityChanged) | Error::Protocol => {
            CtlError::protocol(e.to_string())
        }
        _ => CtlError::io(e.to_string()),
    }
}

/// Resolve the selected device once. The same operations then run with
/// the concrete desktop or agent connector, including across chunks.
enum Action {
    Snapshot(Option<u64>, Option<pb_mapper_ssh::Displayed>),
    Publish {
        clipboard: bool,
        text: String,
    },
    Ssh(Option<String>, Option<NonZeroU16>),
    Profile(Option<String>),
    Transfer {
        transfer: String,
        path: PathBuf,
        name: Option<String>,
        id: Option<String>,
    },
}

pub(super) async fn call(handle: &PbMapperHandle, request: Value) -> Result<Value, CtlError> {
    let state = &handle.desktop;
    let request: Request = serde_json::from_value(request)
        .map_err(|_| CtlError::invalid_argument("invalid sharing request"))?;
    let (host, computer, session, action) = match request {
        Request::SshHost { session, login } => {
            // Local UI only. No OS action can arrive through an exchange.
            let suggested = if let Some(id) = session {
                let room = state
                    .host
                    .lock()
                    .await
                    .host
                    .as_ref()
                    .and_then(|host| host.exchange())
                    .filter(|room| room.id() == id)
                    .ok_or_else(|| CtlError::not_found("sharing is not active"))?;
                if let Some(login) = login {
                    room.suggest_ssh_login((!login.is_empty()).then_some(login))
                        .map_err(failure)?;
                }
                room.ssh_login()
            } else {
                None
            };
            let listening = pb_mapper::desktop::exchange::ssh_listening().await;
            return Ok(json!({"listening":listening, "login":suggested}));
        }
        Request::SshProfile {
            session,
            computer,
            login,
        } => (false, computer, Some(session), Action::Profile(login)),
        Request::Enable {
            directory,
            ssh,
            login,
        } => {
            if login.as_deref().is_some_and(|s| !ssh || !valid_login(s)) {
                return Err(CtlError::invalid_argument("invalid SSH login"));
            }
            let room = {
                let slot = state.host.lock().await;
                let host = slot
                    .host
                    .as_ref()
                    .ok_or_else(|| CtlError::not_found("start this app's desktop host first"))?;
                host.enable_exchange(&directory, ssh).map_err(failure)?
            };
            if login.is_some() {
                room.suggest_ssh_login(login).map_err(failure)?;
            }
            let snapshot = DesktopExchange::Host(room)
                .snapshot(None)
                .await
                .map_err(failure)?;
            return Ok(json!({"snapshot":snapshot}));
        }
        Request::Disable { session } => {
            let slot = state.host.lock().await;
            if let Some(host) = &slot.host
                && host.exchange().is_some_and(|room| room.id() == session)
            {
                host.disable_exchange();
            }
            return Ok(json!({}));
        }
        Request::Progress { transfer } => {
            let bytes = state.transfers.read(&transfer, |p| p.bytes);
            let (done, total) = bytes.unwrap_or_default();
            return Ok(json!({"done":done,"total":total,"active":bytes.is_some()}));
        }
        Request::Cancel { transfer } => {
            if let Some(cancel) = state.transfers.read(&transfer, |p| p.cancel.clone()) {
                cancel.cancel();
            }
            return Ok(json!({}));
        }
        Request::Snapshot {
            host,
            computer,
            session,
            since,
            ssh,
        } => (host, computer, session, Action::Snapshot(since, ssh)),
        Request::Publish {
            host,
            computer,
            session,
            clipboard,
            text,
        } => (
            host,
            computer,
            Some(session),
            Action::Publish { clipboard, text },
        ),
        Request::Ssh {
            session,
            computer,
            login,
            local_port,
        } => (
            false,
            computer,
            Some(session),
            Action::Ssh(login, local_port),
        ),
        Request::Transfer {
            host,
            computer,
            session,
            transfer,
            path,
            name,
            id,
        } => (
            host,
            computer,
            Some(session),
            Action::Transfer {
                transfer,
                path,
                name,
                id,
            },
        ),
    };
    if let Some(id) = computer {
        if host || id.is_empty() {
            return Err(CtlError::invalid_argument("choose one exchange target"));
        }
        #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
        {
            let target =
                crate::computer_use::sharing_endpoint(handle, &id, session.is_none()).await?;
            let proxy = state.proxies.get().map(|p| p.agent.as_ref());
            return execute(&state.transfers, proxy, target, session.as_deref(), action).await;
        }
        #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
        return Err(CtlError::unsupported(
            "the agent workbench runs on a computer",
        ));
    }
    let target = if host {
        state
            .host
            .lock()
            .await
            .host
            .as_ref()
            .and_then(|host| host.exchange())
            .map(DesktopExchange::Host)
    } else {
        state.viewer().and_then(|viewer| viewer.exchange())
    }
    .ok_or_else(|| CtlError::not_found("sharing is not active"))?;
    let proxy = state.proxies.get().map(|p| &p.viewer);
    execute(&state.transfers, proxy, target, session.as_deref(), action).await
}

async fn execute<C: Connector>(
    transfers: &Transfers,
    proxy: Option<&pb_mapper_ssh::Proxy<C>>,
    target: Endpoint<C>,
    session: Option<&str>,
    action: Action,
) -> Result<Value, CtlError> {
    let target = match session {
        Some(id) => target.in_session(id).map_err(failure)?,
        None => target,
    };
    match action {
        Action::Snapshot(since, ssh) => {
            let snapshot = target.snapshot(since).await.map_err(failure)?;
            let mut reply = json!({"snapshot":snapshot});
            if let Some(shown) = ssh {
                match shown.refresh(&target) {
                    Ok(Some(mapped)) => reply["ssh"] = json!(mapped),
                    Err(Error::Refused(Refusal::Disabled)) => reply["ssh"] = Value::Null,
                    Ok(None) | Err(Error::Refused(Refusal::Busy)) => {}
                    Err(error) => return Err(failure(error)),
                }
            }
            Ok(reply)
        }
        Action::Publish { clipboard, text } => {
            let seq = target.publish(clipboard, &text).await.map_err(failure)?;
            Ok(json!({"seq":seq}))
        }
        Action::Profile(login) => {
            let settings = pb_mapper_ssh::prepare(&target, proxy, login.as_deref())
                .await
                .map_err(failure)?;
            Ok(json!(settings))
        }
        Action::Ssh(login, local_port) => {
            match pb_mapper_ssh::open(&target, login, local_port).await {
                Ok(connection) => Ok(json!(connection)),
                Err(Error::Refused(Refusal::SshUnavailable)) => Ok(json!({"listening":false})),
                Err(error) => Err(failure(error)),
            }
        }
        Action::Transfer {
            transfer,
            path,
            name,
            id,
        } => {
            let running = transfers.start(transfer)?;
            let update = |done, total| running.update(done, total);
            let transfer = async {
                match (name, id) {
                    (Some(name), None) => target.send_file(&path, &name, update).await,
                    (None, Some(id)) => target.save_file(&id, &path, update).await,
                    _ => Err(Refusal::Invalid.into()),
                }
            };
            tokio::select! {
                biased;
                () = running.cancel.cancelled() => Ok(json!({"cancelled":true})),
                file = transfer => Ok(json!({"file":file.map_err(failure)?})),
            }
        }
    }
}
