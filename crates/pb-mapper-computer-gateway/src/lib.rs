//! The computer-use gateway: the computers agents on this machine may use,
//! served on loopback to any agent holding the gateway's token.
//!
//! ```text
//! agent (Claude Code, a script) ──HTTP, 127.0.0.1, Bearer token──▶ Gateway
//!   POST /mcp                         MCP Streamable HTTP; every tool takes `computer`
//!   GET  /v1/computers, /v1/tools     REST
//!   POST /v1/computers/{id}/tools/{tool}, /v1/computers/{id}/check
//!                                       │
//!                                     Fleet ── a Driver per computer, made when first worked
//!                                       └──relay / LAN / direct──▶ its computer service,
//!                                                                  else its remote desktop
//! ```
//!
//! A computer is reached from either invitation: a `pbc1.` names its
//! computer service and carries its desktop's `pbd1.`; a `pbd1.` alone
//! implies the computer service of the same name, certificate and token
//! ([`computer_from_desktop`]), and where that does not answer the agent
//! works the remote desktop. The gateway listens on 127.0.0.1 and `[::1]` at
//! one port, so no other program there gets what agents send to
//! `localhost`, and answers only requests that name it by a loopback name
//! at its port, from no web page but one served on loopback (DNS
//! rebinding), with the token. Connections that send nothing lock out no
//! one, and a handshake or a list never waits for the computers.

mod fleet;
mod guard;
mod mcp_http;
mod places;
mod routes;
mod server;
mod token;

pub use fleet::{Check, Computer, Fleet, Preview, Source, Summary, computer_from_desktop};
pub use pb_mapper_computer_agent::Tier;
pub use server::{DEFAULT_PORT, Gateway, GatewayError, GatewayOptions};
pub use token::generate_token;
