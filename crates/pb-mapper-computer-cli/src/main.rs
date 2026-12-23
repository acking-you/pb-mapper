//! `pb-mapper-computer`: computer use over pb-mapper.
//!
//! ```text
//! the machine to drive                    the agent's machine
//! pb-mapper-computer serve  ──relay / peer to peer──▶  pb-mapper-computer mcp   (Claude Code, …)
//!   computer:<name>  accessibility, input,           pb-mapper-computer gateway  (several computers,
//!                    screenshots, shell, files         MCP over HTTP and REST on loopback)
//!   desktop:<name>   the remote desktop, the fallback pb-mapper-computer exec / screenshot / status
//!                                                  pb-mapper-computer forward  (ssh -p PORT user@127.0.0.1)
//! ```
//!
//! Both ends take the relay from `--server` or `PB_MAPPER_SERVER` and the
//! credential from `MSG_HEADER_KEY`; the controller takes the computer's
//! `pbc1.` or `pba1.` invitation from `--invitation` or `PB_MAPPER_COMPUTER_INVITATION`.

mod gateway;
mod serve;

use clap::{Args, Parser, Subcommand};
use pb_mapper_client::sdk::{Client, ClientConfig, ConnectOptions, PathPolicy};
use pb_mapper_computer_agent::{Driver, Via};
use pb_mapper_computer_gateway::{Reach, computer_from_desktop};
use pb_mapper_computer_mcp as mcp;
use pb_mapper_computer_proto::{ExecRequest, ImageFormat, ScreenshotRequest, Shell};
use pb_mapper_core::listener::accept;
use pb_mapper_desktop_proto::{Invitation, invite::InvitationFormat};
use std::error::Error;
use std::net::Ipv4Addr;
use std::pin::pin;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::io::copy_bidirectional;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Debug, Parser)]
#[command(
    name = "pb-mapper-computer",
    version,
    about = "Share a computer with an agent over pb-mapper, or drive one",
    subcommand_required = true,
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Share this computer: the computer service, and the desktop as its fallback.
    Serve(serve::ServeArgs),
    /// Serve a remote computer to an agent as MCP tools over stdio.
    Mcp(Target),
    /// Serve remote computers to agents on this machine: MCP (Streamable HTTP) and REST on loopback (127.0.0.1 and ::1).
    Gateway(gateway::GatewayArgs),
    /// Run a command on the remote computer, as ssh HOST COMMAND would.
    Exec(ExecArgs),
    /// Open a port on 127.0.0.1 that reaches a port of the remote computer, SSH's by default.
    Forward(ForwardArgs),
    /// Save a screenshot of the remote computer.
    Screenshot(ShotArgs),
    /// Show both paths to the remote computer.
    Status(Target),
}

/// The relay.
#[derive(Debug, Args)]
pub(crate) struct Relay {
    /// Relay address, host:port.
    #[arg(long, env = "PB_MAPPER_SERVER")]
    server: String,
    /// Keep every session on the relay: no direct path.
    #[arg(long)]
    relay_only: bool,
}

impl Relay {
    pub(crate) fn client(&self) -> Outcome<Client> {
        let credential = std::env::var("MSG_HEADER_KEY").map_err(
            |_| "set MSG_HEADER_KEY to the relay credential (never pass it on the command line)",
        )?;
        Ok(Client::new(ClientConfig {
            server: self.server.clone(),
            credential,
            keep_alive: true,
            namespace: None,
        })?)
    }

    pub(crate) fn connect(&self) -> ConnectOptions {
        ConnectOptions {
            path: if self.relay_only {
                PathPolicy::RelayOnly
            } else {
                PathPolicy::Auto
            },
            ..Default::default()
        }
    }
}

/// The computer to drive.
#[derive(Debug, Args)]
struct Target {
    #[command(flatten)]
    relay: Relay,
    /// A computer invitation (pbc1.) or a dedicated agent grant (pba1.).
    #[arg(long, env = "PB_MAPPER_COMPUTER_INVITATION", hide_env_values = true)]
    invitation: Option<String>,
    /// A pbd1. desktop invitation, alone or to replace the one the computer's carries.
    #[arg(long, env = "PB_MAPPER_DESKTOP_INVITATION", hide_env_values = true)]
    desktop_invitation: Option<String>,
}

impl Target {
    fn driver(&self) -> Outcome<Driver> {
        let mut desktop = self
            .desktop_invitation
            .as_deref()
            .map(Invitation::decode)
            .transpose()
            .map_err(|e| format!("the desktop invitation: {e}"))?;
        let mut computer = match self.invitation.as_deref().map(Reach::parse).transpose()? {
            Some(Reach::Computer(computer)) => Some(computer),
            Some(Reach::Desktop(grant)) if grant.format() == InvitationFormat::Agent => {
                if desktop.is_some() {
                    return Err("a separate desktop cannot override an agent invitation".into());
                }
                desktop = Some(grant);
                None
            }
            Some(Reach::Desktop(_)) => {
                return Err("use --desktop-invitation for a desktop invitation".into());
            }
            None => None,
        };
        let implied = computer.is_none()
            && desktop
                .as_ref()
                .is_some_and(|d| d.format() == InvitationFormat::Agent);
        if implied {
            computer = desktop.as_ref().and_then(|d| computer_from_desktop(d).ok());
        }
        let driver = Driver::new(
            self.relay.client()?,
            self.relay.connect(),
            computer,
            desktop,
        )?;
        Ok(if implied { driver.implied() } else { driver })
    }
}

#[derive(Debug, Args)]
struct ExecArgs {
    #[command(flatten)]
    target: Target,
    /// Working directory; the home directory by default.
    #[arg(long)]
    cwd: Option<String>,
    /// Seconds before the command and everything it started are killed.
    #[arg(long, default_value_t = 600)]
    timeout: u64,
    /// default (login shell; PowerShell on Windows), sh, bash, cmd, powershell, pwsh.
    #[arg(long, default_value = "default")]
    shell: String,
    /// The command line.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<String>,
}

#[derive(Debug, Args)]
struct ForwardArgs {
    #[command(flatten)]
    target: Target,
    /// The port on the remote computer, which its host forwards.
    #[arg(long, default_value_t = 22)]
    port: u16,
    /// The port on 127.0.0.1; any free one when omitted.
    #[arg(long, default_value_t = 0)]
    local_port: u16,
}

#[derive(Debug, Args)]
struct ShotArgs {
    #[command(flatten)]
    target: Target,
    /// Where to save it.
    #[arg(short, long, default_value = "screenshot.png")]
    out: std::path::PathBuf,
    /// auto, native or desktop.
    #[arg(long, default_value = "auto")]
    via: String,
    /// The longest side in pixels; 0 for full resolution.
    #[arg(long)]
    max_size: Option<u32>,
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::WARN.into())
        .from_env_lossy();
    // Stdout belongs to MCP and to what is proxied: logs go to stderr.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("pb-mapper-computer: no async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    // Vision's text reader and AppKit finish some of their work on the main
    // dispatch queue: the main thread serves it, and everything else runs
    // beside it, ending the process when done.
    #[cfg(target_os = "macos")]
    {
        let spawned = std::thread::Builder::new()
            .name("pb-mapper-computer".into())
            .spawn(move || std::process::exit(i32::from(runtime.block_on(finish(cli)))));
        if spawned.is_err() {
            eprintln!("pb-mapper-computer: cannot start its main thread");
            return ExitCode::FAILURE;
        }
        dispatch2::dispatch_main()
    }
    #[cfg(not(target_os = "macos"))]
    ExitCode::from(runtime.block_on(finish(cli)))
}

/// The process's exit status once `cli` ran.
async fn finish(cli: Cli) -> u8 {
    match run(cli).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("pb-mapper-computer: {error}");
            1
        }
    }
}

async fn run(cli: Cli) -> Outcome<u8> {
    match cli.command {
        Command::Serve(args) => serve::run(args).await.map(|()| 0),
        Command::Gateway(args) => gateway::run(args).await.map(|()| 0),
        Command::Mcp(target) => {
            let driver = Arc::new(target.driver()?);
            mcp::serve(Arc::clone(&driver)).await?;
            driver.close().await;
            Ok(0)
        }
        Command::Status(target) => {
            let driver = target.driver()?;
            println!("{}", serde_json::to_string_pretty(&driver.status().await)?);
            driver.close().await;
            Ok(0)
        }
        Command::Exec(args) => exec(args).await,
        Command::Forward(args) => forward(args).await.map(|()| 0),
        Command::Screenshot(args) => {
            let driver = args.target.driver()?;
            let format = match args.out.extension().and_then(|e| e.to_str()) {
                Some("jpg" | "jpeg") => ImageFormat::Jpeg,
                _ => ImageFormat::Png,
            };
            let request = ScreenshotRequest {
                max_size: args.max_size,
                format,
                ..Default::default()
            };
            let shot = driver
                .screenshot(request, Via::parse(Some(&args.via))?)
                .await?;
            std::fs::write(&args.out, &shot.bytes)?;
            eprintln!(
                "{} · {}x{} via {:?}{}",
                args.out.display(),
                shot.width,
                shot.height,
                shot.tier,
                shot.fallback
                    .map(|why| format!(" (fell back: {why})"))
                    .unwrap_or_default()
            );
            driver.close().await;
            Ok(0)
        }
    }
}

async fn exec(args: ExecArgs) -> Outcome<u8> {
    let driver = args.target.driver()?;
    let shell = match args.shell.as_str() {
        "default" => Shell::Default,
        "sh" => Shell::Sh,
        "bash" => Shell::Bash,
        "cmd" => Shell::Cmd,
        "powershell" => Shell::Powershell,
        "pwsh" => Shell::Pwsh,
        other => return Err(format!("unknown shell {other:?}").into()),
    };
    let reply = driver
        .exec(ExecRequest {
            command: args.command.join(" "),
            shell,
            cwd: args.cwd,
            timeout_ms: Some(args.timeout.saturating_mul(1000)),
            ..Default::default()
        })
        .await?;
    print!("{}", reply.stdout);
    eprint!("{}", reply.stderr);
    if reply.timed_out {
        eprintln!(
            "pb-mapper-computer: timed out after {} s; killed",
            args.timeout
        );
        return Ok(124);
    }
    Ok(match reply.exit_code {
        Some(code) => u8::try_from(code.rem_euclid(256)).unwrap_or(1),
        None => 128,
    })
}

/// Serves until Ctrl+C. Each local connection opens a stream of its own, so
/// one that fails says why here and leaves the port open.
async fn forward(args: ForwardArgs) -> Outcome {
    let driver = Arc::new(args.target.driver()?);
    if driver.remote().is_none() {
        return Err("forward needs the computer service: pass a pbc1. invitation".into());
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, args.local_port)).await?;
    let local = listener.local_addr()?.port();
    let port = args.port;
    eprintln!("127.0.0.1:{local} reaches port {port} of the remote computer until Ctrl+C");
    if port == 22 {
        println!("ssh -p {local} <user>@127.0.0.1");
    }
    let mut streams = JoinSet::new();
    let mut stopped = pin!(tokio::signal::ctrl_c());
    loop {
        tokio::select! {
            stopped = &mut stopped => return Ok(stopped?),
            Some(_) = streams.join_next() => {}
            mut client = accept(&listener) => {
                let driver = driver.clone();
                streams.spawn(async move {
                    let Some(remote) = driver.remote() else { return };
                    match remote.forward(port).await {
                        // Either end hanging up is how a stream ends.
                        Ok(mut forwarded) => {
                            let _ = copy_bidirectional(&mut client, &mut forwarded.stream).await;
                        }
                        Err(error) => eprintln!("{}", error.into_failure()),
                    }
                });
            }
        }
    }
}
