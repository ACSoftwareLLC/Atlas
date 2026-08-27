//! Errors for the `atlas-server` node runtime.
//!
//! Every Atlas crate owns a `#[non_exhaustive]` error enum whose variants
//! carry a stable `(domain, subcode)` wire pair for the ATLP protocol
//! (per [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)),
//! established in milestone step 1.9 and registered in
//! [error-codes.md](../../../docs/error-codes.md) as contract C5
//! (`docs/BATCHES.md`). This crate's domain is `0x0100` (listener,
//! session, protocol framing).
//!
//! Subcodes are never renumbered once shipped; later batches append new
//! variants and new subcodes only.

use std::io;

/// Domain prefix for every `atlas-server` error code (`0x0100`).
pub const DOMAIN: u16 = 0x0100;

/// Errors raised by the node runtime: listener, sessions, protocol shell.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An underlying I/O failure on a socket or file (`0x0100/0x0001`).
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),

    /// The listener could not bind its address (`0x0100/0x0002`).
    #[error("failed to bind {addr}: {source}")]
    BindFailed {
        /// Address the node tried to bind.
        addr: String,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// Accepting an inbound connection failed (`0x0100/0x0003`).
    #[error("accept failed: {source}")]
    AcceptFailed {
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// An inbound frame failed ATLP framing rules — bad magic, version,
    /// length beyond the frame cap (`0x0100/0x0004`).
    #[error("frame decode failed: {0}")]
    FrameDecode(String),

    /// The ATLP versioned handshake was rejected or malformed
    /// (`0x0100/0x0005`).
    #[error("handshake failed: {0}")]
    Handshake(String),

    /// A shutdown was requested or interrupted abnormally
    /// (`0x0100/0x0006`).
    #[error("shutdown error: {0}")]
    Shutdown(String),

    /// A session-level failure not attributable to framing or I/O
    /// (`0x0100/0x0007`).
    #[error("session error: {0}")]
    Session(String),

    /// Configuration rejected at startup — populated by B2 (milestone
    /// 1.10) fail-fast validation (`0x0100/0x0008`).
    #[error("invalid configuration: {0}")]
    Config(String),

    /// A request frame arrived with a message type this build does not
    /// support; answered per ADR-0008 §2 with an `ErrorResponse` carrying
    /// this code and the echoed `request_id` (`0x0100/0x0009`, appended by
    /// B5).
    #[error("unsupported request: {0}")]
    UnsupportedRequest(String),

    /// A value or payload could not be represented on the wire — e.g. a
    /// [`atlas_storage::value::Value`] variant newer than this build's ATLP
    /// encoder (`0x0100/0x000A`, appended by B5).
    #[error("wire encode failed: {0}")]
    WireEncode(String),

    /// A catalog-subsystem failure outside statement execution — loading,
    /// persisting, or reconciling the projection at startup (`0x0100/0x000B`,
    /// appended by B10).
    #[error("catalog failure: {0}")]
    Catalog(String),

    /// A storage-engine failure raised directly by node wiring (startup
    /// reconciliation truth-gathering), outside statement execution
    /// (`0x0100/0x000C`, appended by B10).
    #[error("storage failure: {0}")]
    Storage(String),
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
            Self::BindFailed { .. } => 0x0002,
            Self::AcceptFailed { .. } => 0x0003,
            Self::FrameDecode(_) => 0x0004,
            Self::Handshake(_) => 0x0005,
            Self::Shutdown(_) => 0x0006,
            Self::Session(_) => 0x0007,
            Self::Config(_) => 0x0008,
            Self::UnsupportedRequest(_) => 0x0009,
            Self::WireEncode(_) => 0x000A,
            Self::Catalog(_) => 0x000B,
            Self::Storage(_) => 0x000C,
        };
        (DOMAIN, subcode)
    }
}

/// Convenience alias for results produced by this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    fn io_error() -> io::Error {
        io::Error::other("test i/o failure")
    }

    /// One instance of every currently registered variant, paired with
    /// the subcode it must carry.
    fn sample() -> Vec<(Error, u16)> {
        vec![
            (Error::Io(io_error()), 0x0001),
            (
                Error::BindFailed {
                    addr: "127.0.0.1:0".to_string(),
                    source: io_error(),
                },
                0x0002,
            ),
            (Error::AcceptFailed { source: io_error() }, 0x0003),
            (Error::FrameDecode("bad magic".to_string()), 0x0004),
            (Error::Handshake("version 99".to_string()), 0x0005),
            (Error::Shutdown("interrupted".to_string()), 0x0006),
            (Error::Session("no session".to_string()), 0x0007),
            (Error::Config("bind_port out of range".to_string()), 0x0008),
            (Error::UnsupportedRequest("type 99".to_string()), 0x0009),
            (Error::WireEncode("variant 9".to_string()), 0x000A),
            (Error::Catalog("load failed".to_string()), 0x000B),
            (Error::Storage("scan failed".to_string()), 0x000C),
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

    /// The crate's domain prefix is `0x0100` per `docs/error-codes.md`.
    #[test]
    fn domain_prefix_is_0x0100() {
        assert_eq!(DOMAIN, 0x0100);
        for (error, _) in sample() {
            assert_eq!(error.code().0, 0x0100, "for {error:?}");
        }
    }
}
