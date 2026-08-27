//! Atlas client CLI.
//!
//! `atlas-cli` is the interactive SQL shell: connects to a node over
//! the ATLP protocol (consuming the codec from `atlas-server` as a
//! library, per contract C4 in `docs/BATCHES.md`), sends SQL text,
//! renders aligned result tables, and provides dot-commands
//! (`.quit`, `.tables`) with line editing and history.
//!
//! The working CLI landed in B8 (milestone 2.13): argument parsing
//! ([`args`]), the client connection ([`client`]), result rendering
//! ([`render`]), and the interactive loop ([`repl`]). The binary target is
//! `atlas` (`src/main.rs`); the library stays embeddable so tests drive the
//! same connect + send + render path the REPL uses.
//!
//! Drives the real server: SQL goes over the wire and results come back
//! rendered ([ADR-0008]). Since B11, a non-TTY stdin switches the binary
//! into batch mode (`atlas --port N < script.sql`), so scripted and
//! interactive use share one code path (`run_batch` / [`repl`]).

pub mod args;
pub mod client;
pub mod error;
pub mod render;
pub mod repl;

pub use client::{ConnectOptions, Connection, SqlResult};
pub use error::{Error, Result};
pub use render::{render_result_set, render_table};
pub use repl::{ErrorMode, Flow, run_batch};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-cli";
