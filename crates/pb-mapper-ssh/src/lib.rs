//! The SSH command shared by the app and its agents: OpenSSH over a reusable
//! port on 127.0.0.1, which pb-mapper carries to the remote computer.
use pb_mapper_exchange::{Connector, Endpoint, Refusal, Result, Tunnel, valid_login};
use std::num::NonZeroU16;

/// The complete command is local. Neither the login nor the chosen port
/// changes the host-side destination.
#[derive(Debug, serde::Serialize)]
pub struct LocalConnection {
    #[serde(flatten)]
    pub tunnel: Tunnel,
    pub command: String,
    pub login: Option<String>,
}

/// Reuse a mapping for this sharing session. No login means OpenSSH uses
/// its normal default, so the command never contains a placeholder.
pub async fn open<C: Connector>(
    target: &Endpoint<C>,
    login: Option<String>,
    local_port: Option<NonZeroU16>,
) -> Result<LocalConnection> {
    if login.as_deref().is_some_and(|name| !valid_login(name)) {
        return Err(Refusal::Invalid.into());
    }
    let (tunnel, profile) = target.map_ssh(local_port).await?;
    Ok(render_local(tunnel, login.or(profile.login)))
}

/// A view of the local command can follow a port change by another caller.
/// The viewer's chosen login stays local. Do not bind or dial on refresh.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Displayed {
    port: u16,
    login: Option<String>,
}

impl Displayed {
    pub fn refresh<C: Connector>(self, target: &Endpoint<C>) -> Result<Option<LocalConnection>> {
        let Some(tunnel) = target.mapped_ssh()? else {
            return Err(Refusal::Disabled.into());
        };
        if tunnel.port == self.port {
            return Ok(None);
        }
        if self.login.as_deref().is_some_and(|name| !valid_login(name)) {
            return Err(Refusal::Invalid.into());
        }
        Ok(Some(render_local(tunnel, self.login)))
    }
}

fn render_local(tunnel: Tunnel, login: Option<String>) -> LocalConnection {
    let Tunnel { host, port, .. } = tunnel;
    // Both sources are checked against valid_login, including its ban
    // on shell syntax. Use -l for a spaced or domain-qualified name.
    let command = match &login {
        Some(user) if user.contains([' ', '@']) => format!("ssh -p {port} -l \"{user}\" {host}"),
        Some(user) => format!("ssh -p {port} {user}@{host}"),
        None => format!("ssh -p {port} {host}"),
    };
    LocalConnection {
        tunnel,
        command,
        login,
    }
}
