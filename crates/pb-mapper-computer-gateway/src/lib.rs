//! The computer-use gateway: a fleet of computers
//! (`pb-mapper-computer-fleet`) served on loopback to any agent on this
//! machine holding the gateway's token.
//!
//! ```text
//! agent (Claude Code, a script) ──HTTP, 127.0.0.1, Bearer token──▶ Gateway
//!   POST /mcp                         MCP Streamable HTTP; every tool takes `computer`
//!   GET  /v1/computers, /v1/tools     REST
//!   POST /v1/computers/{id}/tools/{tool}, /v1/computers/{id}/steps, /v1/computers/{id}/check
//!   PUT  /v1/computers/{id}/files/{name}    stream to the current exchange
//!   GET  /v1/computers/{id}/files/{id}      stream a published file
//!                                       │
//!                                     Fleet ── a Driver per computer, made when first worked
//!                                       └──relay / LAN / direct──▶ its computer service,
//!                                                                  else its remote desktop
//! ```
//!
//! The gateway listens on 127.0.0.1 and `[::1]` at one port, so no other
//! program there gets what agents send to `localhost`, and answers only
//! requests that name it by a loopback name at its port, from no web page
//! but one served on loopback (DNS rebinding), with the token. Connections
//! that send nothing, or take nothing of an answer, lock out no one; a
//! handshake or a list never waits for the computers; a request that
//! waited is refused once the token was reset meanwhile; and what no agent
//! used for a few minutes is let go of.

mod conn;
mod guard;
mod mcp_http;
mod places;
mod routes;
mod server;
mod token;

// The fleet's own items, at the paths they had while it lived here.
pub use pb_mapper_computer_fleet::{
    AgentConnector, AgentProxy, Check, Computer, Fleet, Preview, Reach, Source, Summary, Tier,
    computer_from_desktop,
};
pub use server::{DEFAULT_PORT, Gateway, GatewayError, GatewayOptions};
pub use token::generate_token;
