//! Errors for the `atlas-storage` engine seam.
//!
//! Every Atlas crate owns a `#[non_exhaustive]` error enum whose variants
//! carry a stable `(domain, subcode)` wire pair for the ATLP protocol
//! (per [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)),
//! established in milestone step 1.9 and registered in
//! [error-codes.md](../../../docs/error-codes.md) as contract C5
//! (`docs/BATCHES.md`). This crate's domain is `0x0300` (engine trait,
//! SQLite backend, per ADR-0001/ADR-0005).
//!
//! Subcodes are never renumbered once shipped; later batches append new
//! variants and new subcodes only. The SQLite backend lands in B3
//! (milestone 2.1, 2.5); until then backend failures surface through
//! these variants' message fields.

use std::io;

/// Domain prefix for every `atlas-storage` error code (`0x0300`).
pub const DOMAIN: u16 = 0x0300;

/// Errors raised by storage engines: opening partitions, executing
/// batches, scans, and snapshot handles.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A table partition (SQLite file, per ADR-0001) could not be opened
    /// (`0x0300/0x0001`).
    #[error("failed to open table partition: {0}")]
    OpenFailed(String),

    /// A statement executed against the engine failed (`0x0300/0x0002`).
    #[error("execution failed: {0}")]
    ExecFailed(String),

    /// A query — scan or passthrough SQL — failed to run or fetch rows
    /// (`0x0300/0x0003`).
    #[error("query failed: {0}")]
    QueryFailed(String),

    /// A value could not be bound to a statement parameter (`0x0300/0x0004`).
    #[error("parameter binding failed: {0}")]
    ParamBinding(String),

    /// A column value could not be converted to/from the `Value`
    /// vocabulary (`0x0300/0x0005`).
    #[error("value conversion failed: {0}")]
    ValueConversion(String),

    /// The requested snapshot handle is unknown or already closed
    /// (`0x0300/0x0006`).
    #[error("snapshot not found: {0}")]
    SnapshotNotFound(String),

    /// A schema change was rejected — malformed DDL, unsupported affinity
    /// (`0x0300/0x0007`).
    #[error("invalid schema: {0}")]
    InvalidSchema(String),

    /// The on-disk state is corrupt or diverged — includes ADR-0007
    /// follower checksum mismatch on snapshot install (`0x0300/0x0008`).
    #[error("corrupt engine state: {0}")]
    Corrupt(String),

    /// Catch-all for engine failures with no more specific home yet,
    /// wrapping the underlying I/O error where natural (`0x0300/0x0009`).
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),

    /// A logical name failed validation — path-shaped or control-laden
    /// names, oversized encoded components, or a column name colliding
    /// with a `rowid` alias (B13.5 widened the policy to printable UTF-8;
    /// path safety moved into the encoder) (`0x0300/0x000A`, appended in
    /// B3).
    #[error("invalid name: {0}")]
    InvalidName(String),

    /// The named table has no partition in this engine — scan, insert,
    /// drop, or snapshot against an unknown table (`0x0300/0x000B`,
    /// appended in B3).
    #[error("table not found: {0}")]
    TableNotFound(String),

    /// [`CREATE TABLE`](crate::Engine::create_table) named an existing
    /// table (`0x0300/0x000C`, appended in B3).
    #[error("duplicate table: {0}")]
    DuplicateTable(String),

    /// The named database directory does not exist under the engine's
    /// data directory (`0x0300/0x000D`, appended in B3).
    #[error("database not found: {0}")]
    DatabaseNotFound(String),

    /// An inserted row's width did not match the table's column count
    /// (`0x0300/0x000E`, appended in B3).
    #[error("row arity mismatch: {0}")]
    RowArity(String),
}

impl Error {
    /// The stable `(domain, subcode)` wire pair for this error, per
    /// ADR-0002 and milestone step 1.9; registered in
    /// `docs/error-codes.md`.
    ///
    /// Subcodes are append-only and never renumbered.
    pub fn code(&self) -> (u16, u16) {
        let subcode = match self {
            Self::OpenFailed(_) => 0x0001,
            Self::ExecFailed(_) => 0x0002,
            Self::QueryFailed(_) => 0x0003,
            Self::ParamBinding(_) => 0x0004,
            Self::ValueConversion(_) => 0x0005,
            Self::SnapshotNotFound(_) => 0x0006,
            Self::InvalidSchema(_) => 0x0007,
            Self::Corrupt(_) => 0x0008,
            Self::Io(_) => 0x0009,
            Self::InvalidName(_) => 0x000A,
            Self::TableNotFound(_) => 0x000B,
            Self::DuplicateTable(_) => 0x000C,
            Self::DatabaseNotFound(_) => 0x000D,
            Self::RowArity(_) => 0x000E,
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
            (Error::OpenFailed("table.sqlite".to_string()), 0x0001),
            (Error::ExecFailed("syntax error".to_string()), 0x0002),
            (Error::QueryFailed("scan aborted".to_string()), 0x0003),
            (
                Error::ParamBinding("index 3 out of range".to_string()),
                0x0004,
            ),
            (
                Error::ValueConversion("BLOB to INTEGER".to_string()),
                0x0005,
            ),
            (Error::SnapshotNotFound("snap-42".to_string()), 0x0006),
            (Error::InvalidSchema("no such affinity".to_string()), 0x0007),
            (Error::Corrupt("checksum mismatch".to_string()), 0x0008),
            (Error::Io(io::Error::other("test i/o failure")), 0x0009),
            (Error::InvalidName("../etc/passwd".to_string()), 0x000A),
            (Error::TableNotFound("readings".to_string()), 0x000B),
            (Error::DuplicateTable("readings".to_string()), 0x000C),
            (Error::DatabaseNotFound("metrics".to_string()), 0x000D),
            (
                Error::RowArity("3 values for 2-column table".to_string()),
                0x000E,
            ),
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

    /// The crate's domain prefix is `0x0300` per `docs/error-codes.md`.
    #[test]
    fn domain_prefix_is_0x0300() {
        assert_eq!(DOMAIN, 0x0300);
        for (error, _) in sample() {
            assert_eq!(error.code().0, 0x0300, "for {error:?}");
        }
    }
}
