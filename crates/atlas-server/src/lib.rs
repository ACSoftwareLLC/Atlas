//! Atlas node library.
//!
//! `atlas-server` hosts the node's runtime: configuration loading
//! (milestone 1.10), tracing/logging setup (1.11), the TCP listener and
//! per-connection session loop speaking the ATLP framed protocol per
//! ADR-0002 ([`proto`], contract C4, see `docs/BATCHES.md`), and the
//! pluggable SQL-executor seam used until real execution wiring lands in
//! B10. The binary in `src/main.rs` is a thin shell over this library so
//! the CLI and test harness can embed the server as a library
//! (milestone 2.11–2.12).
//!
//! Config landed in B2 (1.10/1.11); the protocol codec and server shell in
//! B5 (2.11/2.12); full query wiring in B10.

pub mod config;
pub mod error;
pub mod listener;
pub mod logging;
pub mod proto;
pub mod session;

pub use error::{Error, Result};
pub use listener::Server;
pub use session::{EchoExecutor, SqlExecutor};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-server";
