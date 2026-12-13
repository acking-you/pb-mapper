//! `gateway`: computers served to agents on this machine, MCP (Streamable
//! HTTP) and REST on loopback (127.0.0.1 and ::1), behind a bearer token.

use crate::{Outcome, Relay};
use clap::Args;
use pb_mapper_computer_gateway::{
    Computer, DEFAULT_PORT, Fleet, Gateway, GatewayOptions, Reach, Source, generate_token,
};
use std::sync::Arc;

#[derive(Debug, Args)]
pub(crate) struct GatewayArgs {
    #[command(flatten)]
    relay: Relay,
    /// A paired pba1. agent invitation, a pbc1. computer invitation or a
    /// pbd1. desktop invitation. Repeatable. Invitations give access and arguments
    /// show to other users of this machine: prefer
    /// PB_MAPPER_GATEWAY_COMPUTERS, which takes them comma-separated.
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

/// `text` as a computer of the fleet, named after its service. A damaged
/// invitation is refused here, at start, not by every call an agent makes.
fn computer(text: &str) -> Outcome<Computer> {
    let reach = Reach::parse(text)?;
    let name = reach.machine().0.to_string();
    Ok(reach.computer(name.clone(), name, Source::Added))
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
        "Claude Code: claude mcp add --transport http --scope user computers {} --header \"Authorization: Bearer <token>\"",
        gateway.mcp_url()
    );

    tokio::signal::ctrl_c().await?;
    eprintln!("stopping");
    gateway.stop().await;
    fleet.close().await;
    Ok(())
}
