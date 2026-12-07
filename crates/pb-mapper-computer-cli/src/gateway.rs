//! `gateway`: computers served to agents on this machine, MCP (Streamable
//! HTTP) and REST on loopback (127.0.0.1 and ::1), behind a bearer token.

use crate::{Outcome, Relay};
use clap::Args;
use pb_mapper_computer_gateway::{
    Computer, DEFAULT_PORT, Fleet, Gateway, GatewayOptions, Source, generate_token,
};
use pb_mapper_computer_proto::ComputerInvitation;
use pb_mapper_desktop_proto::Invitation;
use std::sync::Arc;

#[derive(Debug, Args)]
pub(crate) struct GatewayArgs {
    #[command(flatten)]
    relay: Relay,
    /// A computer agents may use: its pbc1. invitation, or the pbd1. of its
    /// desktop. Repeatable; PB_MAPPER_GATEWAY_COMPUTERS takes them comma-separated.
    #[arg(
        long = "computer",
        env = "PB_MAPPER_GATEWAY_COMPUTERS",
        hide_env_values = true,
        value_delimiter = ',',
        required = true
    )]
    computers: Vec<String>,
    /// The port, on 127.0.0.1 and ::1.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,
}

/// `text` as a computer of the fleet, named after its service.
fn computer(text: &str) -> Outcome<Computer> {
    let text = text.trim();
    let (name, computer, desktop) = if text.starts_with("pbd1.") {
        let desktop = Invitation::decode(text).map_err(|e| format!("a desktop invitation: {e}"))?;
        let name = desktop.service.trim_start_matches("desktop:").to_string();
        (name, None, Some(desktop))
    } else {
        let computer = ComputerInvitation::decode(text)?;
        // Refused at start, not by every call once an agent works it.
        if let Some(desktop) = computer.desktop.as_deref() {
            Invitation::decode(desktop)
                .map_err(|e| format!("the desktop invitation inside a computer invitation: {e}"))?;
        }
        let name = computer.service.trim_start_matches("computer:").to_string();
        (name, Some(computer), None)
    };
    Ok(Computer {
        id: name.clone(),
        name,
        source: Source::Added,
        computer,
        desktop,
    })
}

pub(crate) async fn run(args: GatewayArgs) -> Outcome {
    let mut computers: Vec<Computer> = Vec::new();
    for text in &args.computers {
        let mut computer = computer(text)?;
        // Two of one name stay apart by id.
        let base = computer.id.clone();
        let mut n = 1;
        while computers.iter().any(|known| known.id == computer.id) {
            n += 1;
            computer.id = format!("{base}-{n}");
        }
        computers.push(computer);
    }
    let fleet = Arc::new(Fleet::new());
    fleet
        .set_relay(args.relay.client()?, args.relay.connect())
        .await;
    fleet.replace(computers).await;

    let (token, generated) = match std::env::var("PB_MAPPER_GATEWAY_TOKEN") {
        Ok(token) if !token.trim().is_empty() => (token.trim().to_string(), false),
        _ => (generate_token()?, true),
    };
    let gateway = Gateway::start(
        Arc::clone(&fleet),
        GatewayOptions::new(args.port, token.clone()),
    )
    .await?;
    for listed in fleet.list() {
        eprintln!(
            "computer {} ({})",
            listed.id,
            if listed.native {
                "computer service"
            } else {
                "remote desktop"
            }
        );
    }
    eprintln!(
        "serving agents at {} (REST under {}/v1). Anyone holding the token can drive these computers; keep it secret.",
        gateway.mcp_url(),
        gateway.url()
    );
    if generated {
        eprintln!("token (set PB_MAPPER_GATEWAY_TOKEN to keep one across restarts):");
        println!("{token}");
    }
    eprintln!(
        "Claude Code: claude mcp add --transport http computers {} --header \"Authorization: Bearer <token>\"",
        gateway.mcp_url()
    );

    tokio::signal::ctrl_c().await?;
    eprintln!("stopping");
    gateway.stop().await;
    fleet.close().await;
    Ok(())
}
