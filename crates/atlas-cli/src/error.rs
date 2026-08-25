//! Errors for the `atlas-cli` client shell.
//!
//! Every Atlas crate owns a `#[non_exhaustive]` error enum whose variants
//! carry a stable `(domain, subcode)` wire pair for the ATLP protocol
//! (per [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)),
//! established in milestone step 1.9 and registered in
//! [error-codes.md](../../../docs/error-codes.md) as contract C5
//! (`docs/BATCHES.md`). This crate's domain is `0x0700` — client-side
//! errors surfaced to the terminal, distinct from server-side failures
//! the protocol carries.
//!
//! Subcodes are never renumbered once shipped; later batches append new
//! variants and new subcodes only. The working CLI lands in B8
//! (milestone 2.13).

use std::io;

/// Domain prefix for every `atlas-cli` error code (`0x0700`).
pub const DOMAIN: u16 = 0x0700;

/// Errors raised client-side: connecting, speaking the protocol, and
/// rendering results.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The CLI could not establish a connection to the target node
    /// (`0x0700/0x0001`).
    #[error("connection failed: {0}")]
    ConnectionFailed(String),

    /// The client-side ATLP codec rejected a frame from the server
    /// (`0x0700/0x0002`).
    #[error("protocol error: {0}")]
    ProtocolError(String),

    /// A result set could not be rendered — terminal width, encoding
    /// (`0x0700/0x0003`).
    #[error("render error: {0}")]
    RenderError(String),

    /// An underlying I/O failure — stdin/stdout, socket, history file
    /// (`0x0700/0x0004`).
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
            Self::ConnectionFailed(_) => 0x0001,
            Self::ProtocolError(_) => 0x0002,
            Self::RenderError(_) => 0x0003,
            Self::Io(_) => 0x0004,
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
            (
                Error::ConnectionFailed("127.0.0.1:2040 refused".to_string()),
                0x0001,
            ),
            (Error::ProtocolError("bad frame length".to_string()), 0x0002),
            (Error::RenderError("not a terminal".to_string()), 0x0003),
            (Error::Io(io::Error::other("test i/o failure")), 0x0004),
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

    /// The crate's domain prefix is `0x0700` per `docs/error-codes.md`.
    #[test]
    fn domain_prefix_is_0x0700() {
        assert_eq!(DOMAIN, 0x0700);
        for (error, _) in sample() {
            assert_eq!(error.code().0, 0x0700, "for {error:?}");
        }
    }
}
