//! Errors for the `atlas-objstore` blob store.
//!
//! Every Atlas crate owns a `#[non_exhaustive]` error enum whose variants
//! carry a stable `(domain, subcode)` wire pair for the ATLP protocol
//! (per [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)),
//! established in milestone step 1.9 and registered in
//! [error-codes.md](../../../docs/error-codes.md) as contract C5
//! (`docs/BATCHES.md`). This crate's domain is `0x0500` (blob store,
//! integrity, compression; object bytes are immutable once registered,
//! per ADR-0003).
//!
//! Subcodes are never renumbered once shipped; later batches append new
//! variants and new subcodes only.

use std::io;

/// Domain prefix for every `atlas-objstore` error code (`0x0500`).
pub const DOMAIN: u16 = 0x0500;

/// Errors raised by the object store: PUT/GET/DELETE/LIST, integrity
/// verification, and compression.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// PUT failed — the object could not be registered (`0x0500/0x0001`).
    #[error("put failed: {0}")]
    PutFailed(String),

    /// GET failed for a reason other than the object being absent
    /// (`0x0500/0x0002`).
    #[error("get failed: {0}")]
    GetFailed(String),

    /// DELETE failed — note object bytes are immutable once registered
    /// (ADR-0003); deletion deregisters the object (`0x0500/0x0003`).
    #[error("delete failed: {0}")]
    DeleteFailed(String),

    /// LIST failed to enumerate a bucket (`0x0500/0x0004`).
    #[error("list failed: {0}")]
    ListFailed(String),

    /// Stored bytes did not match their registered checksum — integrity
    /// verification failed (`0x0500/0x0005`).
    #[error("checksum mismatch for {object}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        /// Object identifier whose bytes failed verification.
        object: String,
        /// Registered checksum, hex-encoded.
        expected: String,
        /// Checksum actually computed over the bytes read, hex-encoded.
        actual: String,
    },

    /// GET addressed an object that is not registered (`0x0500/0x0006`).
    #[error("object not found: {0}")]
    ObjectNotFound(String),

    /// An operation addressed a bucket that does not exist
    /// (`0x0500/0x0007`).
    #[error("bucket not found: {0}")]
    BucketNotFound(String),

    /// An underlying filesystem I/O failure (`0x0500/0x0008`).
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
}

impl Error {
    /// The stable `(domain, subcode)` wire pair for this error, per
    /// ADR-0002 and milestone step 1.9; registered in
    /// `docs/error-codes.md`.
    ///
    /// Subcodes are append-only and never renumbered.
    pub fn code(&self) -> (u16, u16) {
        let subcode = match self {
            Self::PutFailed(_) => 0x0001,
            Self::GetFailed(_) => 0x0002,
            Self::DeleteFailed(_) => 0x0003,
            Self::ListFailed(_) => 0x0004,
            Self::ChecksumMismatch { .. } => 0x0005,
            Self::ObjectNotFound(_) => 0x0006,
            Self::BucketNotFound(_) => 0x0007,
            Self::Io(_) => 0x0008,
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
            (Error::PutFailed("write failed".to_string()), 0x0001),
            (Error::GetFailed("read failed".to_string()), 0x0002),
            (Error::DeleteFailed("deregister failed".to_string()), 0x0003),
            (Error::ListFailed("readdir failed".to_string()), 0x0004),
            (
                Error::ChecksumMismatch {
                    object: "obj-1".to_string(),
                    expected: "aa00".to_string(),
                    actual: "bb11".to_string(),
                },
                0x0005,
            ),
            (Error::ObjectNotFound("obj-1".to_string()), 0x0006),
            (Error::BucketNotFound("media".to_string()), 0x0007),
            (Error::Io(io::Error::other("test i/o failure")), 0x0008),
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

    /// The crate's domain prefix is `0x0500` per `docs/error-codes.md`.
    #[test]
    fn domain_prefix_is_0x0500() {
        assert_eq!(DOMAIN, 0x0500);
        for (error, _) in sample() {
            assert_eq!(error.code().0, 0x0500, "for {error:?}");
        }
    }
}
