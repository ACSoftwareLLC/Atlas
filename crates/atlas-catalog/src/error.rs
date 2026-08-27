//! Errors for the `atlas-catalog` crate.
//!
//! Every Atlas crate owns a `#[non_exhaustive]` error enum whose variants
//! carry a stable `(domain, subcode)` wire pair for the ATLP protocol
//! (per [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)),
//! established in milestone step 1.9 and registered in
//! [error-codes.md](../../../docs/error-codes.md) as contract C5
//! (`docs/BATCHES.md`). This crate's domain is `0x0400` (catalog,
//! buckets, object registry; the engine is authoritative for schema and
//! the catalog is a reconciled projection, per ADR-0009).
//!
//! Subcodes are never renumbered once shipped; later batches append new
//! variants and new subcodes only.

use std::io;

/// Domain prefix for every `atlas-catalog` error code (`0x0400`).
pub const DOMAIN: u16 = 0x0400;

/// Errors raised by the catalog: name registration, lookups, and
/// persistence of the reconciled projection.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// CREATE DATABASE names an existing database (`0x0400/0x0001`).
    #[error("database already exists: {0}")]
    DuplicateDatabase(String),

    /// CREATE TABLE names an existing table in that database
    /// (`0x0400/0x0002`).
    #[error("table already exists: {0}")]
    DuplicateTable(String),

    /// A column definition duplicates an existing column name
    /// (`0x0400/0x0003`).
    #[error("column already exists: {0}")]
    DuplicateColumn(String),

    /// A database name resolved to nothing (`0x0400/0x0004`).
    #[error("database not found: {0}")]
    DatabaseNotFound(String),

    /// A table name resolved to nothing (`0x0400/0x0005`).
    #[error("table not found: {0}")]
    TableNotFound(String),

    /// A column name resolved to nothing in its table (`0x0400/0x0006`).
    #[error("column not found: {0}")]
    ColumnNotFound(String),

    /// A database, table, or bucket name is syntactically invalid —
    /// empty, malformed, or a reserved word (`0x0400/0x0007`).
    #[error("invalid name: {0}")]
    InvalidName(String),

    /// The catalog state could not be persisted or reloaded
    /// (`0x0400/0x0008`).
    #[error("catalog persistence failed: {0}")]
    PersistenceFailed(#[source] io::Error),

    /// The persisted catalog could not be deserialized — the projection
    /// is unreadable and must be reconciled from the engine per
    /// ADR-0009 (`0x0400/0x0009`).
    #[error("corrupt catalog state: {0}")]
    Corrupt(String),
}

impl Error {
    /// The stable `(domain, subcode)` wire pair for this error, per
    /// ADR-0002 and milestone step 1.9; registered in
    /// `docs/error-codes.md`.
    ///
    /// Subcodes are append-only and never renumbered.
    pub fn code(&self) -> (u16, u16) {
        let subcode = match self {
            Self::DuplicateDatabase(_) => 0x0001,
            Self::DuplicateTable(_) => 0x0002,
            Self::DuplicateColumn(_) => 0x0003,
            Self::DatabaseNotFound(_) => 0x0004,
            Self::TableNotFound(_) => 0x0005,
            Self::ColumnNotFound(_) => 0x0006,
            Self::InvalidName(_) => 0x0007,
            Self::PersistenceFailed(_) => 0x0008,
            Self::Corrupt(_) => 0x0009,
        };
        (DOMAIN, subcode)
    }
}

/// Convenience alias for results produced by this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    /// One instance of every currently registered variant, paired with
    /// the subcode it must carry.
    fn sample() -> Vec<(Error, u16)> {
        vec![
            (Error::DuplicateDatabase("main".to_string()), 0x0001),
            (Error::DuplicateTable("t".to_string()), 0x0002),
            (Error::DuplicateColumn("id".to_string()), 0x0003),
            (Error::DatabaseNotFound("nope".to_string()), 0x0004),
            (Error::TableNotFound("nope".to_string()), 0x0005),
            (Error::ColumnNotFound("nope".to_string()), 0x0006),
            (Error::InvalidName("".to_string()), 0x0007),
            (
                Error::PersistenceFailed(io::Error::other("test i/o failure")),
                0x0008,
            ),
            (Error::Corrupt("truncated state".to_string()), 0x0009),
        ]
    }

    /// Every variant reports its registered `(domain, subcode)` pair.
    #[test]
    fn code_matches_registered_pairs() {
        for (error, subcode) in sample() {
            assert_eq!(error.code(), (DOMAIN, subcode), "for {error:?}");
        }
    }

    /// No two variants share a subcode within this domain.
    #[test]
    fn subcodes_are_unique_within_domain() {
        let mut codes: Vec<u16> = sample().into_iter().map(|(e, _)| e.code().1).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), sample().len());
    }

    /// The crate's domain prefix is `0x0400` per `docs/error-codes.md`.
    #[test]
    fn domain_prefix_is_0x0400() {
        assert_eq!(DOMAIN, 0x0400);
        for (error, _) in sample() {
            assert_eq!(error.code().0, 0x0400, "for {error:?}");
        }
    }
}
