//! Atlas client CLI.
//!
//! `atlas-cli` is the interactive SQL shell: connects to a node over
//! the ATLP protocol (consuming the codec from `atlas-server` as a
//! library, per contract C4 in `docs/BATCHES.md`), sends SQL text,
//! renders aligned result tables, and provides dot-commands
//! (`.quit`, `.tables`) with line editing and history.
//!
//! Skeleton only in B0 (milestone 1.6); the working CLI lands in B8
//! (milestone 2.13). No binary target is shipped yet — it arrives
//! with B8.

pub mod error;

pub use error::{Error, Result};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-cli";
