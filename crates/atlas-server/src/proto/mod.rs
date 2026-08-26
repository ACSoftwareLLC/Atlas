//! ATLP framed wire protocol codec (contract C4, milestone 2.11).
//!
//! This module is the byte-level implementation of Atlas's client/server
//! protocol per [ADR-0002](../../../../docs/adr/0002-framed-binary-wire-protocol.md)
//! as amended by [ADR-0008](../../../../docs/adr/0008-protocol-completions.md):
//!
//! - **Handshake** ([`handshake`]): the client sends
//!   `magic "ATLP" | min-version u16 | max-version u16 | capabilities u32`;
//!   the server replies with the highest mutually supported version and its
//!   capability bitset, or an `ErrorResponse` frame (`0x0100/0x0005`) and
//!   closes.
//! - **Frames** ([`frame`]): `length u32 (big-endian) | message-type u16 |
//!   body`. The length prefix lets a receiver skip unknown *non-request*
//!   message types — that is the forward-compatibility mechanism. A session
//!   frame cap (default 16 MiB) is enforced before allocation per ADR-0008 §3.
//! - **Messages** ([`message`]): request messages carry a sender-chosen
//!   `request_id u64`; responses echo it (ADR-0008 §1). SQL results stream
//!   column-schema-first, then row-chunk frames, then a completion frame
//!   (ADR-0002). Chunked object-transfer shapes are defined now and used by
//!   later milestones for multi-GB transfers (ADR-0008 §4).
//!
//! The codec is deliberately **I/O agnostic and runtime free**: it works on
//! byte buffers and any [`std::io::Read`] / [`std::io::Write`]. It must not
//! gain a dependency on any async runtime (ADR-0010 keeps this module pure);
//! socket ownership lives in [`crate::listener`] and [`crate::session`].
//!
//! Consumed by `atlas-cli` (B8) and the test harness (B7) as a library.

pub mod frame;
pub mod handshake;
pub mod message;

pub use frame::{Frame, decode_frame, encode_frame, read_frame, write_frame};
pub use handshake::{
    HandshakeRequest, HandshakeResponse, decode_handshake_request, encode_handshake_reply,
    encode_handshake_request, negotiate_version,
};
pub use message::{
    ColumnDesc, ErrorResponse, ObjectDataChunk, ObjectDataEnd, QueryComplete, ResultSchema,
    ResultSet, RowsChunk, SqlRequest,
};

/// Protocol magic exchanged at handshake time (ASCII `ATLP`), per ADR-0002.
///
/// Frames themselves do not repeat the magic: ADR-0002 fixes the frame shape
/// as `length u32 | message-type u16 | body`, with the magic living only in
/// the handshake preamble.
pub const MAGIC: [u8; 4] = *b"ATLP";

/// Protocol version 1, reserved for milestone 2 per ADR-0002.
pub const VERSION_V1: u16 = 1;

/// Default maximum frame length in bytes (16 MiB), per ADR-0008 §3.
///
/// Configurable via [`crate::config::Config::max_frame_len`]; enforced before
/// allocation. Larger payloads travel as chunked sequences (ADR-0008 §4).
pub const DEFAULT_MAX_FRAME_LEN: u32 = 16 * 1024 * 1024;

/// Default chunk payload size in bytes (1 MiB), per ADR-0008 §4.
///
/// Bounds each [`message::ObjectDataChunk`] body; configurable via
/// [`crate::config::Config::max_chunk_len`] once object transfer lands.
pub const DEFAULT_CHUNK_LEN: u32 = 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    /// The magic is exactly the ASCII bytes `ATLP` (golden constant).
    #[test]
    fn magic_is_atlp_ascii() {
        assert_eq!(MAGIC, [0x41, 0x54, 0x4C, 0x50]);
    }
}
