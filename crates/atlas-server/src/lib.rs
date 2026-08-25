//! Atlas node library.
//!
//! `atlas-server` hosts the node's runtime: configuration loading
//! (milestone 1.10), tracing/logging setup (1.11), the TCP listener and
//! per-connection session loop speaking the ATLP framed protocol per
//! ADR-0002, and the `proto` module owning the wire codec (contract C4,
//! see `docs/BATCHES.md`). The binary in `src/main.rs` is a thin shell
//! over this library so the CLI and test harness can embed the server
//! as a library (milestone 2.11–2.12).
//!
//! Skeleton only in B0 (milestone 1.6); config lands in B2 (1.10/1.11),
//! the protocol shell in B5 (2.11/2.12), and wiring in B10.

pub mod config;
pub mod error;
pub mod logging;

pub use error::{Error, Result};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-server";
