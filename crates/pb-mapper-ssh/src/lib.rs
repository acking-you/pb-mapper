//! SSH commands shared by the app and its agents. Open a reusable port on
//! loopback by default. The optional ProxyCommand names a pinned machine,
//! never an invitation, and its weak route cannot keep an exchange alive.
use parking_lot::Mutex;
use pb_mapper_exchange::{
    Connector, Endpoint, Refusal, Result, SshProfile, SshRoute, SshStream, Tunnel, valid_login,
};
use std::{collections::BTreeMap, num::NonZeroU16, path::Path, sync::Arc};

const MAX_ROUTES: usize = 128;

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

/// The two applications of the proxy have distinct routes even when they
/// reach the same certificate. Never try a different grant on a refusal.
#[derive(Clone, Copy)]
pub enum Source {
    Viewer,
    Agent,
}

pub struct Proxy<C: Connector> {
    command: String,
    routes: Mutex<BTreeMap<String, Arc<SshRoute<C>>>>,
}

/// Paste `command` in a terminal, or put `config` in ssh_config to also
/// use the alias from scp, SFTP and editors. Nothing is installed here.
#[derive(Debug, serde::Serialize)]
pub struct Connection {
    pub alias: String,
    pub command: String,
    pub config: String,
    pub login: String,
}

/// Both the UI and the agent tools take the same path. Standalone
/// controllers can still check readiness without a running app.
#[derive(Debug, serde::Serialize)]
pub struct Prepared {
    pub profile: SshProfile,
    pub connection: Option<Connection>,
    pub proxy: bool,
}

pub async fn prepare<C: Connector>(
    target: &Endpoint<C>,
    proxy: Option<&Proxy<C>>,
    login: Option<&str>,
) -> Result<Prepared> {
    if login.is_some_and(|name| !valid_login(name)) {
        return Err(Refusal::Invalid.into());
    }
    let profile = target.ssh_profile().await?;
    let connection = match (proxy, profile.listening, login.or(profile.login.as_deref())) {
        (Some(app), true, Some(name)) => Some(app.register(target, &profile, name)?),
        _ => None,
    };
    Ok(Prepared {
        profile,
        connection,
        proxy: proxy.is_some(),
    })
}

impl<C: Connector> Proxy<C> {
    /// The executable must handle `ssh-proxy` before launching its GUI.
    pub fn new(executable: &Path, source: Source) -> Result<Self> {
        let executable = executable
            .to_str()
            .filter(|s| !s.chars().any(char::is_control) && !s.contains(['%', '"', '$', '`']))
            .filter(|_| executable.is_absolute())
            .ok_or(Refusal::Invalid)?;
        // OpenSSH expands % tokens before handing ProxyCommand to a shell.
        // Quote the executable separately from the whole -o argument.
        #[cfg(windows)]
        let exe = format!(
            "\"{}\"",
            executable.trim_start_matches(r"\\?\").replace('\\', "/")
        );
        #[cfg(not(windows))]
        let exe = shlex::try_quote(executable).map_err(|_| Refusal::Invalid)?;
        let flag = match source {
            Source::Viewer => "",
            Source::Agent => " --agent",
        };
        Ok(Self {
            command: format!("{exe} ssh-proxy{flag}"),
            routes: Mutex::default(),
        })
    }

    fn register(
        &self,
        target: &Endpoint<C>,
        profile: &SshProfile,
        login: &str,
    ) -> Result<Connection> {
        // The digest is computed locally from the TLS leaf. Use 128 bits
        // for the stable known_hosts name and the full digest on the pipe.
        let key = &profile.fingerprint;
        let name = format!("pb-{}", key.get(..32).ok_or(Refusal::Invalid)?);
        let alias = format!("pb-{}", key.get(..8).ok_or(Refusal::Invalid)?);
        let connection = render(&self.command, &name, alias, login)?;
        let mut routes = self.routes.lock();
        routes.retain(|_, entry| entry.controller_alive());
        if routes
            .get(&name)
            .is_some_and(|old| old.fingerprint() != key)
        {
            return Err(Refusal::IdentityChanged.into());
        }
        if routes.len() >= MAX_ROUTES && !routes.contains_key(&name) {
            return Err(Refusal::Busy.into());
        }
        routes.insert(name, target.ssh_route(profile)?);
        Ok(connection)
    }

    /// No lock crosses an await and no type-erased stream is in the path.
    pub async fn connect(&self, alias: &str) -> Result<SshStream> {
        let route = self
            .routes
            .lock()
            .get(alias)
            .cloned()
            .ok_or(Refusal::Missing)?;
        route.connect().await
    }
}

fn render(program: &str, name: &str, alias: String, login: &str) -> Result<Connection> {
    // The short alias is only for ssh_config. Its Host label can be changed
    // without changing either the route or OpenSSH's known_hosts lookup.
    let proxy = format!("{program} %n");
    let config = format!(
        "Host {alias}\n    User \"{login}\"\n    HostKeyAlias {name}\n    ProxyCommand {program} {name}\n"
    );
    #[cfg(not(windows))]
    let command = {
        let option = format!("ProxyCommand={proxy}");
        let quoted = shlex::try_quote(&option).map_err(|_| Refusal::Invalid)?;
        let user = shlex::try_quote(login).map_err(|_| Refusal::Invalid)?;
        format!("ssh -o {quoted} -l {user} {name}")
    };
    #[cfg(windows)]
    let command = {
        // Stop PowerShell (including 5.1) from stripping the inner quotes of
        // a Win32 argv element. No % expansions are accepted above.
        let proxy = proxy.replace('"', "\\\"");
        format!("ssh --% -o \"ProxyCommand={proxy}\" -l \"{login}\" {name}")
    };
    Ok(Connection {
        alias,
        command,
        config,
        login: login.to_owned(),
    })
}
