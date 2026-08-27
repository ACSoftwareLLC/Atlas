//! Errors for the `atlas-dist` distribution layer.
//!
//! Every Atlas crate owns a `#[non_exhaustive]` error enum whose variants
//! carry a stable `(domain, subcode)` wire pair for the ATLP protocol
//! (per [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)),
//! established in milestone step 1.9 and registered in
//! [error-codes.md](../../../docs/error-codes.md) as contract C5
//! (`docs/BATCHES.md`). This crate's domain is `0x0600` (membership,
//! RPC, routing, replication per ADR-0004/ADR-0007).
//!
//! This crate is intentionally unused until milestone 6 — v0.1 runs as a
//! one-node "cluster" — so this enum covers only the error families the
//! interfaces already imply, plus a small catch-all. Subcodes are never
//! renumbered once shipped; later batches append new variants and new
//! subcodes only.

use std::io;

/// Domain prefix for every `atlas-dist` error code (`0x0600`).
pub const DOMAIN: u16 = 0x0600;

/// Errors raised by membership, RPC routing, and replication.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An underlying network I/O failure (`0x0600/0x0001`).
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),

    /// A distribution-path operation reached an interface whose
    /// distributed implementation lands in milestone 6+ (`0x0600/0x0002`).
    #[error("not implemented: {0}")]
    NotImplemented(String),

    /// An RPC or consensus step exceeded its deadline (`0x0600/0x0003`).
    #[error("timed out after {0}")]
    Timeout(String),

    /// A peer connection was lost mid-operation (`0x0600/0x0004`).
    #[error("peer gone: {0}")]
    PeerGone(String),

    /// A membership update named an invalid or unknown peer set
    /// (`0x0600/0x0005`).
    #[error("invalid membership: {0}")]
    InvalidMembership(String),
}

impl Error {
    /// The stable `(domain, subcode)` wire pair for this error, per
    /// ADR-0002 and milestone step 1.9; registered in
    /// `docs/error-codes.md`.
    ///
    /// Subcodes are append-only and never renumbered.
    pub fn code(&self) -> (u16, u16) {
        let subcode = match self {
            Self::Io(_) => 0x0001,
            Self::NotImplemented(_) => 0x0002,
            Self::Timeout(_) => 0x0003,
            Self::PeerGone(_) => 0x0004,
            Self::InvalidMembership(_) => 0x0005,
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
            (Error::Io(io::Error::other("test i/o failure")), 0x0001),
            (Error::NotImplemented("raft election".to_string()), 0x0002),
            (Error::Timeout("200ms".to_string()), 0x0003),
            (Error::PeerGone("node-2".to_string()), 0x0004),
            (
                Error::InvalidMembership("empty voter set".to_string()),
                0x0005,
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

    /// The crate's domain prefix is `0x0600` per `docs/error-codes.md`.
    #[test]
    fn domain_prefix_is_0x0600() {
        assert_eq!(DOMAIN, 0x0600);
        for (error, _) in sample() {
            assert_eq!(error.code().0, 0x0600, "for {error:?}");
        }
    }
}
