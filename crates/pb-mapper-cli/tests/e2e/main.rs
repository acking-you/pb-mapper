//! End-to-end cases that can share one process.
//!
//! Cargo builds and links each `tests/*.rs` file as a binary of its own, so a
//! case lives here unless it changes state the whole process shares:
//!
//! - `regression` and `regression_cli` set the process credential
//!   themselves, and the second starts processes, which on Windows inherit
//!   every inheritable socket open at the time (see `regression/main.rs`).

// An integration test: a failed `unwrap` is a failed test, which is the report
// this target exists to produce. `allow-unwrap-in-tests` covers `#[cfg(test)]`
// modules but not a `tests/` target, whose whole body is test code.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod data_compatibility;
#[cfg(feature = "p2p")]
mod direct;
#[cfg(all(feature = "p2p", feature = "relay-quic"))]
mod key_namespaces;
mod sdk;
mod tunnel_matrix;
