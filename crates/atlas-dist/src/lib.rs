//! Atlas distribution layer.
//!
//! `atlas-dist` holds membership, RPC, routing, and replication:
//! the catalog Raft group and Raft-per-partition replication per
//! ADR-0004, with leader-resolved deterministic write batches and
//! checksum-verified snapshot installs per ADR-0007. Empty in B0 —
//! this crate is intentionally unused until milestone 6; v0.1 runs as
//! a one-node "cluster" with distribution slotted behind interfaces
//! from day one.
//!
//! Skeleton only in B0 (milestone 1.6).

pub mod error;

pub use error::{Error, Result};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-dist";
