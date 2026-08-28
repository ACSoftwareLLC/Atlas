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
//! Row sources follow [ADR-0010](../../../docs/adr/0010-executor-concurrency-model.md):
//! sync, pull-based, batch-grain; every source is `Send + 'static` and owns
//! its resources (`RowBatch`/[`Column`] live in this crate per C2 and are
//! mirrored by `atlas-sql`'s operator interface).
//!
//! The trait and SQLite backend landed in B3 (milestone 2.1, 2.5; durability
//! half of 2.14).

pub mod engine;
pub mod error;
pub mod predicate;
pub mod sqlite;
pub mod value;

pub use engine::{
    Column, Engine, InputRow, QueryResult, RowBatch, RowSource, Snapshot, TableSchema,
};
pub use error::{Error, Result};
pub use predicate::{Cmp, Predicate};
pub use sqlite::SqliteEngine;
/// Shared storage-layout name seam (B13.5): the logical-name policy and
/// percent-encoding that directory components use. Re-exported so the
/// catalog (projection) and server (discovery mirror) share one spelling
/// instead of duplicating constants.
pub use sqlite::ident::{decode_name, encode_name, validate_logical_name};
pub use value::{Affinity, StorageClass, Value};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-storage";
