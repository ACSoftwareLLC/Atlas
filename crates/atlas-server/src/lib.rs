//! Atlas node library.
//!
//! `atlas-server` hosts the node's runtime: configuration loading
//! (milestone 1.10), tracing/logging setup (1.11), the TCP listener and
//! per-connection session loop speaking the ATLP framed protocol per
//! ADR-0002 ([`proto`], contract C4, see `docs/BATCHES.md`), and statement
//! execution: parse ([`atlas_sql`]) → resolve against the catalog
//! projection ([`atlas_catalog`]) → execute via the engine trait
//! ([`atlas_storage`]) → stream frames ([`executor::NodeExecutor`], wired
//! in batch B10 per ADR-0006/0008/0009). The binary in `src/main.rs` is a
//! thin shell over this library so the CLI and test harness can embed the
//! server as a library (milestone 2.11–2.12).
//!
//! Config landed in B2 (1.10/1.11); protocol codec and server shell in B5
//! (2.11/2.12); execution wiring and durability semantics in B10 (2.14,
//! session sides of 2.10–2.13).

pub mod config;
pub mod error;
pub mod executor;
pub mod listener;
pub mod logging;
pub mod proto;
pub mod reconcile;
pub mod session;

pub use error::{Error, Result};
pub use executor::{NodeExecutor, StartupStats};
pub use listener::Server;
pub use session::{EchoExecutor, SqlExecutor, StatementError};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-server";
