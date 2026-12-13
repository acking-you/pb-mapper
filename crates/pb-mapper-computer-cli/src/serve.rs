//! `serve`: this computer's service, and its desktop for the fallback,
//! under one identity kept sealed (Keychain, DPAPI) so the invitation stays
//! the same across restarts.

use crate::{Outcome, Relay};
use clap::Args;
use pb_mapper_client::sdk::RegisterOptions;
use pb_mapper_computer_host::{ComputerHost, ComputerOptions};
use pb_mapper_desktop_host::trust::RelayScope;
use pb_mapper_desktop_host::{Access, DisplaySelection, Host, HostIdentity, HostOptions};
use pb_mapper_desktop_proto::access::ControlLimits;

#[derive(Debug, Args)]
pub(crate) struct ServeArgs {
    #[command(flatten)]
    relay: Relay,
    /// The name both services carry: computer:NAME and desktop:NAME. The host name by default.
    #[arg(long)]
    name: Option<String>,
    /// Total simultaneous controllers across both services (1–8).
    #[arg(long, default_value_t = ControlLimits::default().total)]
    max_operators: u8,
    /// Human controllers within the total (1–4).
    #[arg(long, default_value_t = ControlLimits::default().humans)]
    max_humans: u8,
    /// Agent controllers within the total (0–8).
    #[arg(long, default_value_t = ControlLimits::default().agents)]
    max_agents: u8,
    /// Do not share the desktop: no fallback path.
    #[arg(long)]
    no_desktop: bool,
    /// Share the desktop through the installed helper, which reaches UAC and the lock screen (Windows).
    #[arg(long)]
    privileged: bool,
    /// The display the desktop shares; the primary by default.
    #[arg(long)]
    display: Option<u32>,
    /// A local TCP port a controller may reach through `proxy`, such as 22 for ssh. Repeatable.
    #[arg(long)]
    forward: Vec<u16>,
    /// Refuse commands, background jobs and launches with arguments. Not a
    /// sandbox: whoever drives the screen can still open a terminal.
    #[arg(long)]
    no_shell: bool,
    /// Refuse reading and writing files. Not a sandbox either.
    #[arg(long)]
    no_files: bool,
    /// Do not keep the identity: a new invitation every start.
    #[arg(long)]
    ephemeral: bool,
    /// Forget the kept identity first: every earlier invitation stops working.
    #[arg(long)]
    reset_identity: bool,
    /// Also write the invitation to this file, readable by its owner only.
    #[arg(long)]
    invitation_file: Option<std::path::PathBuf>,
}

fn default_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        })
        .unwrap_or_default();
    let name: String = raw
        .split('.')
        .next()
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(60)
        .collect();
    if name.is_empty() {
        "computer".into()
    } else {
        name
    }
}

#[cfg(target_os = "macos")]
fn sealer() -> pb_mapper_desktop_host::trust::Keychain {
    pb_mapper_desktop_host::trust::Keychain {
        service: "pb-mapper computer trust",
        account: "v1",
    }
}

#[cfg(windows)]
fn sealer() -> pb_mapper_desktop_host::trust::CurrentUser {
    pb_mapper_desktop_host::trust::CurrentUser {
        entropy: b"pb-mapper/computer-trust/v1",
        description: "pb-mapper computer trust",
    }
}

/// The kept identity for `service` on this relay and namespace, or a new
/// one, kept unless `ephemeral`.
#[cfg(any(target_os = "macos", windows))]
fn identity(args: &ServeArgs, scope: RelayScope, service: &str) -> Outcome<HostIdentity> {
    use pb_mapper_desktop_host::trust::{Remembered, TrustFile};
    if args.ephemeral {
        return Ok(HostIdentity::generate()?);
    }
    let directory = dirs::data_local_dir()
        .ok_or("no local data directory for the identity")?
        .join("pb-mapper")
        .join("computer")
        .join(service.trim_start_matches("computer:"));
    let file = TrustFile::<_, String>::new(directory, sealer());
    if args.reset_identity {
        file.revoke()?;
    }
    if let Some(saved) = file
        .load()?
        .filter(|saved| saved.matches(&scope) && saved.settings == service)
    {
        return Ok(saved.identity);
    }
    let identity = HostIdentity::generate()?;
    file.save(&Remembered {
        scope,
        settings: service.to_string(),
        identity: identity.clone(),
        display_device: None,
    })?;
    Ok(identity)
}

/// No OS vault to seal the identity with here: a new one every start.
#[cfg(not(any(target_os = "macos", windows)))]
fn identity(args: &ServeArgs, _: RelayScope, _: &str) -> Outcome<HostIdentity> {
    if !args.ephemeral {
        eprintln!("note: no OS vault to keep the identity in: a new invitation every start");
    }
    Ok(HostIdentity::generate()?)
}

pub(crate) async fn run(args: ServeArgs) -> Outcome {
    let limits = ControlLimits {
        total: args.max_operators,
        humans: args.max_humans,
        agents: args.max_agents,
    };
    if !limits.valid() {
        return Err("expected 1–8 total controllers, 1–4 humans and 0–8 agents".into());
    }
    let name = args.name.clone().unwrap_or_else(default_name);
    let computer_service = format!("computer:{name}");
    let desktop_service = format!("desktop:{name}");
    let client = args.relay.client()?;
    let scope = RelayScope {
        relay: args.relay.server.clone(),
        namespace: client.credential_namespace(),
    };
    let identity = identity(&args, scope, &computer_service)?;

    let permissions = pb_mapper_computer_host::request_permissions();
    if permissions.screen_recording == Some(false) {
        eprintln!(
            "warning: Screen Recording is not granted to this terminal: screenshots will fail until it is (System Settings > Privacy & Security)"
        );
    }
    if permissions.accessibility == Some(false) {
        eprintln!(
            "warning: Accessibility is not granted to this terminal: input and the accessibility tree will fail until it is"
        );
    }

    let desktop = if args.no_desktop {
        None
    } else {
        let support = pb_mapper_desktop_host::host_support();
        if support.host {
            let mut options = HostOptions::new(desktop_service);
            options.allow_control = true;
            options.control_limits = limits;
            options.allow_direct = !args.relay.relay_only;
            options.access = if args.privileged {
                Access::Privileged
            } else {
                Access::Ordinary
            };
            if let Some(id) = args.display {
                options.display = DisplaySelection::Id(id);
            }
            match Host::builder(options)
                .identity(identity.clone())
                .start(&client)
                .await
            {
                Ok(host) => Some(host),
                Err(error) => {
                    eprintln!("warning: the desktop fallback is off: {error}");
                    None
                }
            }
        } else {
            eprintln!(
                "note: this computer cannot share its desktop ({:?}): no fallback path",
                support.reason
            );
            None
        }
    };

    let mut options = ComputerOptions::new(computer_service);
    options.shell = !args.no_shell;
    options.files = !args.no_files;
    options.forward = args.forward.clone();
    options.desktop_service = desktop
        .as_ref()
        .map(|host| host.invitation().service.clone());
    options.register = RegisterOptions {
        allow_direct: !args.relay.relay_only,
        ..Default::default()
    };
    // A desktop launch creates a fresh per-run operator pool. Both
    // services must count against it, even with a legacy invitation.
    let running = match &desktop {
        Some(host) => host.identity(),
        None => {
            identity.operators().set_limits(limits)?;
            &identity
        }
    };
    let mut computer = ComputerHost::start(&client, running, options).await?;
    if let Some(desktop) = &desktop {
        computer.with_desktop(desktop.invitation().encode());
    }
    let invitation = computer.invitation().encode();
    if let Some(path) = &args.invitation_file {
        write_private(path, &invitation)?;
    }
    eprintln!(
        "serving {}{}. Anyone holding this invitation can drive this computer; keep it secret:",
        computer.service(),
        if desktop.is_some() {
            " with its desktop as the fallback"
        } else {
            ""
        }
    );
    println!("{invitation}");
    eprintln!("On the agent's machine: PB_MAPPER_COMPUTER_INVITATION=<it> pb-mapper-computer mcp");
    if args.forward.contains(&22) {
        eprintln!("ssh: ssh -o ProxyCommand='pb-mapper-computer proxy --port 22' <user>@{name}");
    }

    tokio::signal::ctrl_c().await?;
    eprintln!("stopping");
    computer.stop().await?;
    if let Some(desktop) = desktop {
        desktop.stop().await?;
    }
    Ok(())
}

/// `text` in a file only its owner reads, written whole: a new file of
/// mode 0600 renamed over `path`, so an existing file's wider mode never
/// holds the secret.
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use pb_mapper_core::durable_file::{NewFileMode, replace_contents};
    // A bare file name is in the current directory, which the last step syncs.
    let path = if path
        .parent()
        .is_some_and(|parent| parent.as_os_str().is_empty())
    {
        std::path::Path::new(".").join(path)
    } else {
        path.to_path_buf()
    };
    replace_contents(
        &path,
        format!("{text}\n").as_bytes(),
        NewFileMode::Exactly(0o600),
    )?;
    Ok(())
}
