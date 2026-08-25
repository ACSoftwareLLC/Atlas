//! Atlas catalog.
//!
//! `atlas-catalog` tracks databases, tables, and columns, plus buckets
//! and the object registry. The engine is authoritative for
//! managed-table schema; the catalog holds a reconciled projection and
//! DDL applies engine-first, per ADR-0009. Metadata is linearizable via
//! the catalog Raft group per ADR-0004. Uses `atlas-storage`'s C1
//! types for column definitions.
//!
//! Skeleton only in B0 (milestone 1.6); catalog v0 lands in B6
//! (milestone 2.10).

pub mod error;
pub mod model;
pub mod persist;
pub mod reconcile;

pub use error::{Error, Result};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-catalog";
