//! Atlas storage engine seam.
//!
//! `atlas-storage` defines the engine trait (contract C2, `docs/BATCHES.md`)
//! — table lifecycle, batched writes, predicate scans, snapshot handles —
//! and the `Value`/`Affinity` SQLite storage-class vocabulary (contract C1)
//! that the SQL layer and protocol encoding share. Predicates are expressed
//! in the `Value` vocabulary, never a SQL AST, per ADR-0006. The concrete
//! engine embeds SQLite via `rusqlite` with one SQLite file per table
//! partition, per ADR-0001; SQLite's file format is the on-disk format
//! per ADR-0005.
//!
//! Skeleton only in B0 (milestone 1.6); the trait and SQLite backend land
//! in B3 (milestone 2.1, 2.5).

pub mod error;
pub mod value;

pub use error::{Error, Result};
pub use value::{Affinity, StorageClass, Value};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-storage";
