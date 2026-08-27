//! Client-side ATLP connection (contract C4, milestones 2.11/2.13).
//!
//! Speaks the framed protocol of [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)
//! as amended by [ADR-0008](../../../docs/adr/0008-protocol-completions.md),
//! consuming the codec from `atlas-server::proto` as a library per
//! `docs/BATCHES.md`. One [`Connection`] performs the versioned handshake on
//! connect, then multiplexes nothing: each [`Connection::sql`] sends one
//! [`SqlRequest`](atlas_server::proto::message::SqlRequest)
//! and collects the schema → rows-chunks → completion stream,
//! correlating every reply frame's `request_id` (ADR-0008 §1). Server error
//! frames surface as [`Error::ServerResponse`]; unknown message types are
//! skipped via their length prefix (ADR-0002 forward compatibility).
//!
//! The codec is I/O agnostic, so the handshake-reply parse and the receive
//! half are written generically over [`Read`] and unit-tested against
//! in-memory buffers; only [`Connection::connect`] touches a real socket.

use crate::error::{Error, Result};
use atlas_server::proto::{
    self,
    message::{self, ColumnDesc, QueryComplete},
};
use atlas_storage::value::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};

/// Everything needed to open a [`Connection`].
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Server address. Loopback is the default target per ADR-0008 §5.
    pub addr: SocketAddr,
    /// Minimum protocol version the client can speak.
    pub min_version: u16,
    /// Maximum protocol version the client can speak.
    pub max_version: u16,
    /// Client capability bitset (reserved; 0 for v1 per ADR-0002).
    pub capabilities: u32,
    /// Session frame cap enforced while reading replies (ADR-0008 §3).
    pub max_frame_len: u32,
}

impl ConnectOptions {
    /// Options speaking exactly protocol v1 with no capabilities against
    /// `addr`, using the codec's default frame cap.
    pub fn v1(addr: SocketAddr) -> Self {
        Self {
            addr,
            min_version: proto::VERSION_V1,
            max_version: proto::VERSION_V1,
            capabilities: 0,
            max_frame_len: proto::DEFAULT_MAX_FRAME_LEN,
        }
    }
}

/// The complete result of one SQL exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct SqlResult {
    /// Correlation id the client chose and the server echoed.
    pub request_id: u64,
    /// Column schema streamed ahead of the rows.
    pub columns: Vec<ColumnDesc>,
    /// All row chunks concatenated, in arrival order.
    pub rows: Vec<Vec<Value>>,
    /// Terminal completion frame (rows affected / last insert rowid).
    pub complete: QueryComplete,
}

/// A live client session to one node (milestone 2.13, batch B8).
pub struct Connection {
    stream: TcpStream,
    next_request_id: u64,
    max_frame_len: u32,
    negotiated_version: u16,
    server_capabilities: u32,
}

/// Classification of the first six bytes a server sends after our handshake
/// preamble, per the documented client parse rule (`atlas-server`
/// proto/handshake.rs + B5 review note): an **accept** is exactly 6 raw
/// bytes (`version u16 | caps u32`, big-endian); a **rejection** travels as
/// a standard framed `ErrorResponse`, recognizable by its leading length
/// prefix fitting the frame cap *and* the `ErrorResponse` type tag at byte
/// offset 4..6.
///
/// Note the heuristic's inherent ambiguity: an accept whose capability
/// bitset's top 16 bits equal `0x0005` would misclassify — no such
/// capability exists in v1 (servers send caps = 0), and the rule above is
/// what the protocol docs pin for clients.
enum HandshakeVerdict {
    Accepted {
        version: u16,
        capabilities: u32,
    },
    Rejected {
        /// Full frame length including the type tag; `frame_len - 2` body
        /// bytes remain to read past the six already consumed.
        frame_len: u32,
    },
}

impl Connection {
    /// Connect to `opts.addr`, run the versioned handshake (ADR-0002), and
    /// return a ready session.
    ///
    /// Fails with [`Error::ConnectionFailed`] if the socket cannot be opened
    /// or the server rejects our version range, and with
    /// [`Error::ProtocolError`] if the reply stream violates the documented
    /// shapes.
    pub fn connect(opts: &ConnectOptions) -> Result<Self> {
        let mut stream = TcpStream::connect(opts.addr)
            .map_err(|e| Error::ConnectionFailed(format!("{}: {e}", opts.addr)))?;
        // Latency matters more than throughput for a request/reply shell.
        let _ = stream.set_nodelay(true);

        let preamble = proto::encode_handshake_request(&proto::HandshakeRequest {
            min_version: opts.min_version,
            max_version: opts.max_version,
            capabilities: opts.capabilities,
        });
        stream
            .write_all(&preamble)
            .map_err(|e| Error::ConnectionFailed(format!("handshake write failed: {e}")))?;

        let mut reply = [0u8; proto::handshake::HANDSHAKE_REPLY_LEN];
        read_exact_or_closed(&mut stream, &mut reply)?;

        match classify_handshake_reply(&reply, opts.max_frame_len)? {
            HandshakeVerdict::Accepted {
                version,
                capabilities,
            } => {
                if !(opts.min_version..=opts.max_version).contains(&version) {
                    return Err(Error::ProtocolError(format!(
                        "server negotiated version {version} outside our range {}..={}",
                        opts.min_version, opts.max_version
                    )));
                }
                Ok(Self {
                    stream,
                    next_request_id: 1,
                    max_frame_len: opts.max_frame_len,
                    negotiated_version: version,
                    server_capabilities: capabilities,
                })
            }
            HandshakeVerdict::Rejected { frame_len } => {
                // Read the remaining body bytes of the ErrorResponse frame
                // (the 6 we already hold cover length prefix + type tag).
                let mut rest = vec![0u8; frame_len as usize - 2];
                read_exact_or_closed(&mut stream, &mut rest)?;
                let err = message::decode_error_response(&rest).map_err(|e| {
                    Error::ProtocolError(format!("handshake rejection undecodable: {e}"))
                })?;
                Err(Error::ConnectionFailed(format!(
                    "handshake rejected ({:#06x}/{:#06x}): {}",
                    err.domain, err.subcode, err.message
                )))
            }
        }
    }

    /// The protocol version selected during the handshake.
    pub fn negotiated_version(&self) -> u16 {
        self.negotiated_version
    }

    /// The server's capability bitset from the handshake.
    pub fn server_capabilities(&self) -> u32 {
        self.server_capabilities
    }

    /// Execute one SQL statement: send it as a [`message::SqlRequest`] and
    /// collect the full reply stream into a [`SqlResult`].
    ///
    /// One call = one statement; multi-statement text is not split here
    /// (documented v0 limit). Executor errors travel back as
    /// [`Error::ServerResponse`] carrying the wire `(domain, subcode)` pair.
    pub fn sql(&mut self, statement: &str) -> Result<SqlResult> {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        let body = message::encode_sql_request(&message::SqlRequest {
            request_id,
            sql: statement.to_string(),
        });
        write_frame(
            &mut self.stream,
            message::MessageType::SqlRequest as u16,
            &body,
            self.max_frame_len,
        )?;
        collect_sql_reply(&mut self.stream, request_id, self.max_frame_len)
    }
}

/// Read exactly `buf.len()` bytes; a peer close before completion becomes a
/// [`Error::ConnectionFailed`] rather than an opaque unexpected-EOF.
fn read_exact_or_closed(stream: &mut impl Read, buf: &mut [u8]) -> Result<()> {
    stream.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::ConnectionFailed("connection closed by server mid-reply".to_string())
        } else {
            Error::Io(e)
        }
    })
}

/// Classify the first six handshake-reply bytes (see [`HandshakeVerdict`]).
fn classify_handshake_reply(reply: &[u8; 6], max_frame_len: u32) -> Result<HandshakeVerdict> {
    let tag = u16::from_be_bytes([reply[4], reply[5]]);
    if tag == message::MessageType::ErrorResponse as u16 {
        let frame_len = u32::from_be_bytes([reply[0], reply[1], reply[2], reply[3]]);
        if frame_len < 2 || frame_len > max_frame_len {
            return Err(Error::ProtocolError(format!(
                "rejection frame length {frame_len} outside cap {max_frame_len}"
            )));
        }
        return Ok(HandshakeVerdict::Rejected { frame_len });
    }
    Ok(HandshakeVerdict::Accepted {
        version: u16::from_be_bytes([reply[0], reply[1]]),
        capabilities: u32::from_be_bytes([reply[2], reply[3], reply[4], reply[5]]),
    })
}

/// Collect one SQL exchange's reply frames from `reader` into a
/// [`SqlResult`], enforcing correlation ids (ADR-0008 §1) and schema-first
/// streaming order (ADR-0002). Unknown message types are skipped via their
/// length prefix (ADR-0002); a clean peer close before the completion frame
/// is a lost connection, not success.
pub(crate) fn collect_sql_reply(
    reader: &mut impl Read,
    request_id: u64,
    max_frame_len: u32,
) -> Result<SqlResult> {
    let mut columns: Option<Vec<ColumnDesc>> = None;
    let mut rows: Vec<Vec<Value>> = Vec::new();
    loop {
        let Some(frame) = proto::read_frame(reader, max_frame_len).map_err(map_codec_error)? else {
            return Err(Error::ConnectionFailed(
                "connection closed before query completion".to_string(),
            ));
        };
        match message::MessageType::from_wire(frame.message_type) {
            Some(message::MessageType::ResultSchema) => {
                if columns.is_some() {
                    return Err(Error::ProtocolError("duplicate result schema".to_string()));
                }
                let schema = message::decode_result_schema(&frame.body).map_err(map_codec_error)?;
                check_correlation(schema.request_id, request_id)?;
                columns = Some(schema.columns);
            }
            Some(message::MessageType::RowsChunk) => {
                let chunk = message::decode_rows_chunk(&frame.body).map_err(map_codec_error)?;
                check_correlation(chunk.request_id, request_id)?;
                let width = columns.as_ref().map_or(0, |c| c.len());
                for row in &chunk.rows {
                    if row.len() != width {
                        return Err(Error::ProtocolError(format!(
                            "row width {} does not match schema width {width}",
                            row.len()
                        )));
                    }
                }
                rows.extend(chunk.rows);
            }
            Some(message::MessageType::QueryComplete) => {
                let complete =
                    message::decode_query_complete(&frame.body).map_err(map_codec_error)?;
                check_correlation(complete.request_id, request_id)?;
                let columns = columns.ok_or_else(|| {
                    Error::ProtocolError(
                        "completion frame arrived before any result schema".to_string(),
                    )
                })?;
                return Ok(SqlResult {
                    request_id,
                    columns,
                    rows,
                    complete,
                });
            }
            Some(message::MessageType::ErrorResponse) => {
                let err = message::decode_error_response(&frame.body).map_err(map_codec_error)?;
                check_correlation(err.request_id, request_id)?;
                return Err(Error::ServerResponse {
                    domain: err.domain,
                    subcode: err.subcode,
                    message: err.message,
                });
            }
            Some(message::MessageType::SqlRequest) => {
                return Err(Error::ProtocolError(
                    "server sent a SqlRequest; that type is client-to-server only".to_string(),
                ));
            }
            // Object-transfer frames are defined (ADR-0008 §4) but carry no
            // meaning inside a v1 SQL exchange; treat them like any other
            // unexpected known type.
            Some(other) => {
                return Err(Error::ProtocolError(format!(
                    "unexpected {other:?} frame during a SQL exchange"
                )));
            }
            None => continue, // unknown type: skip per ADR-0002
        }
    }
}

/// Correlation-id mismatch is a protocol violation (ADR-0008 §1).
fn check_correlation(got: u64, want: u64) -> Result<()> {
    if got != want {
        return Err(Error::ProtocolError(format!(
            "reply correlation id {got} does not match request {want}"
        )));
    }
    Ok(())
}

/// Codec failures from the shared crate become client protocol errors; the
/// rest are transport I/O.
fn map_codec_error(e: atlas_server::Error) -> Error {
    match e {
        atlas_server::Error::FrameDecode(_) => Error::ProtocolError(e.to_string()),
        atlas_server::Error::Io(io) => Error::Io(io),
        other => Error::Io(std::io::Error::other(other.to_string())),
    }
}

/// Write one frame, mapping cap violations to [`Error::ProtocolError`].
fn write_frame(
    stream: &mut impl Write,
    message_type: u16,
    body: &[u8],
    max_frame_len: u32,
) -> Result<()> {
    proto::write_frame(stream, message_type, body, max_frame_len).map_err(|e| match e {
        atlas_server::Error::FrameDecode(_) => Error::ProtocolError(e.to_string()),
        atlas_server::Error::Io(io) => Error::Io(io),
        other => Error::Io(std::io::Error::other(other.to_string())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_server::proto::message::{ErrorResponse, MessageType};

    fn col(name: &str) -> ColumnDesc {
        ColumnDesc {
            name: name.to_string(),
            decl_type: None,
        }
    }

    /// Golden accept reply: version 1, no caps classifies as accepted.
    #[test]
    fn accept_reply_parses_as_accepted() {
        let verdict = classify_handshake_reply(&[0, 1, 0, 0, 0, 0], 1024).unwrap();
        assert_eq!(
            match verdict {
                HandshakeVerdict::Accepted {
                    version,
                    capabilities,
                } => (version, capabilities),
                HandshakeVerdict::Rejected { .. } => panic!("must accept"),
            },
            (1, 0)
        );
    }

    /// A rejection frame header (length ≤ cap, tag 0x0005) classifies as
    /// rejected and reports how many body bytes remain after the 6 read.
    #[test]
    fn framed_error_reply_parses_as_rejected() {
        let body = message::encode_error_response(&ErrorResponse {
            request_id: 0,
            domain: 0x0100,
            subcode: 0x0005,
            message: "unsupported protocol version 9..=9; server supports 1..=1".to_string(),
        });
        let frame = proto::encode_frame(MessageType::ErrorResponse as u16, &body, 1024).unwrap();
        let mut head = [0u8; 6];
        head.copy_from_slice(&frame[..6]);
        let verdict = classify_handshake_reply(&head, 1024).unwrap();
        match verdict {
            HandshakeVerdict::Rejected { frame_len } => {
                // Length prefix counts tag + body, excluding its own 4-byte
                // header.
                assert_eq!(frame_len as usize, frame.len() - 4);
            }
            HandshakeVerdict::Accepted { .. } => panic!("must reject"),
        }
    }

    /// An over-cap "rejection" length is garbage, not a verdict: protocol
    /// error before any allocation (ADR-0008 §3 discipline client-side too).
    #[test]
    fn over_cap_rejection_length_is_a_protocol_error() {
        let mut head = [0u8; 6];
        head[..4].copy_from_slice(&(u32::MAX / 2).to_be_bytes()); // absurd length
        head[4..6].copy_from_slice(&(MessageType::ErrorResponse as u16).to_be_bytes());
        assert!(matches!(
            classify_handshake_reply(&head, 1024),
            Err(Error::ProtocolError(_))
        ));
    }

    /// Happy path over an in-memory buffer: schema → chunk → completion
    /// decodes with correlation checks passing.
    #[test]
    fn collects_full_result_stream() {
        let mut wire = Vec::new();
        wire.extend(
            proto::encode_frame(
                MessageType::ResultSchema as u16,
                &message::encode_result_schema(&message::ResultSchema {
                    request_id: 7,
                    columns: vec![col("result")],
                }),
                u32::MAX,
            )
            .unwrap(),
        );
        wire.extend(
            proto::encode_frame(
                MessageType::RowsChunk as u16,
                &message::encode_rows_chunk(&message::RowsChunk {
                    request_id: 7,
                    rows: vec![vec![Value::Text("echo".to_string())]],
                })
                .unwrap(),
                u32::MAX,
            )
            .unwrap(),
        );
        wire.extend(
            proto::encode_frame(
                MessageType::QueryComplete as u16,
                &message::encode_query_complete(&QueryComplete {
                    request_id: 7,
                    rows_affected: 0,
                    last_insert_rowid: 0,
                }),
                u32::MAX,
            )
            .unwrap(),
        );

        let result = collect_sql_reply(&mut &wire[..], 7, u32::MAX).unwrap();
        assert_eq!(result.request_id, 7);
        assert_eq!(result.columns, vec![col("result")]);
        assert_eq!(result.rows, vec![vec![Value::Text("echo".to_string())]]);
        assert_eq!(result.complete.rows_affected, 0);
    }

    /// An ErrorResponse mid-exchange becomes ServerResponse carrying the
    /// server's stable code pair (C5 on the wire).
    #[test]
    fn error_frame_surfaces_server_code_pair() {
        let mut wire = Vec::new();
        wire.extend(
            proto::encode_frame(
                MessageType::ErrorResponse as u16,
                &message::encode_error_response(&ErrorResponse {
                    request_id: 3,
                    domain: 0x0100,
                    subcode: 0x0007,
                    message: "boom".to_string(),
                }),
                u32::MAX,
            )
            .unwrap(),
        );
        let e = collect_sql_reply(&mut &wire[..], 3, u32::MAX).unwrap_err();
        match e {
            Error::ServerResponse {
                domain,
                subcode,
                message,
            } => {
                assert_eq!((domain, subcode), (0x0100, 0x0007));
                assert_eq!(message, "boom");
            }
            other => panic!("expected ServerResponse, got {other:?}"),
        }
    }

    /// Unknown-type frames are skipped by length prefix and the exchange
    /// still completes (ADR-0002 forward compatibility, client side).
    #[test]
    fn unknown_frames_are_skipped() {
        let mut wire = Vec::new();
        wire.extend(proto::encode_frame(0xBEEF, b"future", u32::MAX).unwrap());
        wire.extend(
            proto::encode_frame(
                MessageType::ResultSchema as u16,
                &message::encode_result_schema(&message::ResultSchema {
                    request_id: 1,
                    columns: Vec::new(),
                }),
                u32::MAX,
            )
            .unwrap(),
        );
        wire.extend(
            proto::encode_frame(
                MessageType::QueryComplete as u16,
                &message::encode_query_complete(&QueryComplete {
                    request_id: 1,
                    rows_affected: 0,
                    last_insert_rowid: 0,
                }),
                u32::MAX,
            )
            .unwrap(),
        );
        let result = collect_sql_reply(&mut &wire[..], 1, u32::MAX).unwrap();
        assert!(result.columns.is_empty());
        assert!(result.rows.is_empty());
    }

    #[test]
    fn mismatched_correlation_ids_are_protocol_errors() {
        let wire = proto::encode_frame(
            MessageType::ResultSchema as u16,
            &message::encode_result_schema(&message::ResultSchema {
                request_id: 99,
                columns: Vec::new(),
            }),
            u32::MAX,
        )
        .unwrap();
        assert!(matches!(
            collect_sql_reply(&mut &wire[..], 1, u32::MAX),
            Err(Error::ProtocolError(_))
        ));
    }

    #[test]
    fn wrong_row_width_is_a_protocol_error() {
        let mut wire = Vec::new();
        wire.extend(
            proto::encode_frame(
                MessageType::ResultSchema as u16,
                &message::encode_result_schema(&message::ResultSchema {
                    request_id: 5,
                    columns: vec![col("a"), col("b")],
                }),
                u32::MAX,
            )
            .unwrap(),
        );
        wire.extend(
            proto::encode_frame(
                MessageType::RowsChunk as u16,
                &message::encode_rows_chunk(&message::RowsChunk {
                    request_id: 5,
                    rows: vec![vec![Value::Null]], // width 1 ≠ schema width 2
                })
                .unwrap(),
                u32::MAX,
            )
            .unwrap(),
        );
        assert!(matches!(
            collect_sql_reply(&mut &wire[..], 5, u32::MAX),
            Err(Error::ProtocolError(_))
        ));
    }

    /// A peer close before the completion frame is a connection loss, not a
    /// partial success.
    #[test]
    fn early_close_is_connection_failure() {
        let wire = proto::encode_frame(
            MessageType::ResultSchema as u16,
            &message::encode_result_schema(&message::ResultSchema {
                request_id: 2,
                columns: Vec::new(),
            }),
            u32::MAX,
        )
        .unwrap();
        assert!(matches!(
            collect_sql_reply(&mut &wire[..], 2, u32::MAX),
            Err(Error::ConnectionFailed(_))
        ));
    }

    /// A truncated accept reply (server died between preamble bytes) reads
    /// as a lost connection, not garbage acceptance.
    #[test]
    fn truncated_handshake_reply_is_connection_failure() {
        use std::io::Cursor;
        // Only 3 bytes available where 6 are required.
        let mut buf = [0u8; 6];
        let e = read_exact_or_closed(&mut Cursor::new(vec![0, 1, 2]), &mut buf).unwrap_err();
        assert!(matches!(e, Error::ConnectionFailed(_)));
    }
}
