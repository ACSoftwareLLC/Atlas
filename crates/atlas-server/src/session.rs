//! Per-connection session loop (milestone 2.12; execution wired in B10).
//!
//! A session performs the ATLP versioned handshake, then dispatches frames:
//! [`message::MessageType::SqlRequest`] executes against the pluggable
//! [`SqlExecutor`] seam and answers with the schema → rows → completion
//! stream (or an error
//! frame) echoing the request's correlation id per ADR-0008 §1. Unknown
//! *request* types are answered with an `UnsupportedRequest`
//! (`0x0100/0x0009`) error frame — never silently dropped (ADR-0008 §2);
//! known non-request (server→client) types arriving at the server are a role
//! violation and close the connection. Shutdown is cooperative: the loop
//! checks the flag between frames, so an already-received frame always
//! completes before the connection closes.
//!
//! **Error discipline (B10):** statement-level failures — parse/resolution/
//! execution errors and result-encoding failures such as an oversized row
//! ([`Error::WireEncode`]) — are answered as `ErrorResponse` frames and keep
//! the session open. Only framing, handshake, and transport failures end the
//! session.

use crate::{
    Error, Result,
    proto::{self, message},
};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use atlas_storage::value::Value;

/// A statement-execution failure reported by the [`SqlExecutor`] seam.
///
/// Unlike [`crate::Error`] (which describes *node/runtime* faults in the
/// `atlas-server` domain), a statement failure carries the stable wire pair
/// of whichever subsystem rejected it per contract C5: `0x0200/*` from the
/// SQL front-end, `0x0300/*` from the engine, `0x0400/*` from the catalog.
/// The pairs are registered in `docs/error-codes.md`; this envelope adds no
/// code of its own (appended by B10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementError {
    /// Error domain (crate prefix), e.g. `0x0200` for `atlas-sql`.
    pub domain: u16,
    /// Subcode within the domain.
    pub subcode: u16,
    /// Human-readable detail for logs and CLI display.
    pub message: String,
}

impl StatementError {
    /// Builds an envelope for a registered `(domain, subcode)` pair.
    pub fn new(domain: u16, subcode: u16, message: impl Into<String>) -> Self {
        Self {
            domain,
            subcode,
            message: message.into(),
        }
    }

    /// The registered `(domain, subcode)` pair this error carries.
    pub fn code_pair(&self) -> (u16, u16) {
        (self.domain, self.subcode)
    }
}

impl fmt::Display for StatementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "statement failed ({:#06x}/{:#06x}): {}",
            self.domain, self.subcode, self.message
        )
    }
}

impl std::error::Error for StatementError {}

impl From<Error> for StatementError {
    fn from(e: Error) -> Self {
        let (domain, subcode) = e.code();
        Self::new(domain, subcode, e.to_string())
    }
}

/// The pluggable SQL executor seam (B5 shell; real parse → resolve →
/// execute path wired in B10 via [`crate::executor::NodeExecutor`]).
///
/// Receives SQL text, returns a complete [`message::ResultSet`] or a
/// [`StatementError`] whose registered `(domain, subcode)` pair travels on
/// the wire verbatim.
pub type SqlExecutor =
    Box<dyn Fn(&str) -> std::result::Result<message::ResultSet, StatementError> + Send + Sync>;

/// The B5 stub executor: echoes the received SQL back through a real
/// one-column result set, exercising the full schema/rows/completion path.
///
/// Production wiring replaced this with [`crate::executor::NodeExecutor`]
/// (B10); the stub remains the canned backend for the protocol tests of B5,
/// the harness (1.13), and the CLI loopback (2.13).
pub struct EchoExecutor;

impl EchoExecutor {
    /// Run the echo behavior against `sql`.
    pub fn execute(sql: &str) -> message::ResultSet {
        message::ResultSet {
            columns: vec![message::ColumnDesc {
                name: "result".to_string(),
                decl_type: Some("TEXT".to_string()),
            }],
            rows: vec![vec![Value::Text(sql.to_string())]],
            rows_affected: 0,
            last_insert_rowid: 0,
        }
    }
}

/// Best-effort correlation-id extraction from an unknown request body per
/// the ADR-0008 §1 convention: requests lead with their `request_id u64`, so
/// a body of at least 8 bytes lets us echo the id; otherwise 0.
fn probe_request_id(body: &[u8]) -> u64 {
    body.first_chunk::<8>()
        .map_or(0, |bytes| u64::from_be_bytes(*bytes))
}

/// Build the reply frames for one executed result set, streaming per
/// ADR-0002: [`message::MessageType::ResultSchema`], then rows split into
/// [`message::MessageType::RowsChunk`] bodies of at most `max_chunk_len`
/// encoded bytes each (`chunk_rows` below, ADR-0008 §4 discipline), then a
/// [`message::MessageType::QueryComplete`] completion frame carrying the
/// result's [`message::ResultSet::rows_affected`].
///
/// All frames echo `request_id`. Small results normally fit one chunk;
/// splitting exists for real query output. `last_insert_rowid` flows from
/// the engine per B13 (INSERT statements; 0 otherwise).
///
/// Fails with [`Error::WireEncode`] when a result cannot be streamed within
/// the configured budget (an oversized single row); callers answer the
/// request with an error frame instead of tearing the session down (B10
/// error discipline).
pub fn build_result_frames(
    set: &message::ResultSet,
    request_id: u64,
    max_chunk_len: u32,
) -> Result<Vec<(message::MessageType, Vec<u8>)>> {
    let mut frames = vec![(
        message::MessageType::ResultSchema,
        message::encode_result_schema(&message::ResultSchema {
            request_id,
            columns: set.columns.clone(),
        }),
    )];
    for body in chunk_rows(request_id, set.rows.clone(), max_chunk_len)? {
        frames.push((message::MessageType::RowsChunk, body));
    }
    frames.push((
        message::MessageType::QueryComplete,
        message::encode_query_complete(&message::QueryComplete {
            request_id,
            rows_affected: set.rows_affected,
            last_insert_rowid: set.last_insert_rowid,
        }),
    ));
    Ok(frames)
}

/// Chunk `rows` into [`message::RowsChunk`] bodies of at most `max_chunk_len`
/// encoded bytes each (ADR-0008 §4 discipline applied to row streaming).
/// Each chunk carries the full encoded body (request-id prefix included), so
/// every emitted frame respects the budget end to end. An empty row list
/// yields no chunks.
///
/// A single row whose own encoded body would exceed the budget can never fit
/// any chunk; it fails with [`Error::WireEncode`] rather than silently
/// emitting an over-budget frame (B5 invariant, answered as an ErrorResponse
/// per B10's error discipline).
fn chunk_rows(request_id: u64, rows: Vec<Vec<Value>>, max_chunk_len: u32) -> Result<Vec<Vec<u8>>> {
    let mut chunks = Vec::new();
    let mut current: Vec<Vec<Value>> = Vec::new();
    let mut current_len = 8usize; // request_id prefix
    for row in rows {
        // Cost of appending this row: a single-row chunk minus its prefix.
        let row_cost = message::encode_rows_chunk(&message::RowsChunk {
            request_id: 0,
            rows: std::slice::from_ref(&row).to_vec(),
        })?
        .len()
            - 8;
        if current_len + row_cost > max_chunk_len as usize {
            if !current.is_empty() {
                chunks.push(message::encode_rows_chunk(&message::RowsChunk {
                    request_id,
                    rows: std::mem::take(&mut current),
                })?);
                current_len = 8;
            }
            // With the buffer flushed, this lone row would form a chunk of
            // its own — if even that exceeds the budget, no framing can
            // carry it (B5 invariant).
            if 8 + row_cost > max_chunk_len as usize {
                return Err(Error::WireEncode(format!(
                    "single encoded row of {} bytes exceeds configured max_chunk_len {} and cannot be streamed",
                    8 + row_cost,
                    max_chunk_len
                )));
            }
        }
        current.push(row);
        current_len += row_cost;
    }
    if !current.is_empty() {
        chunks.push(message::encode_rows_chunk(&message::RowsChunk {
            request_id,
            rows: current,
        })?);
    }
    Ok(chunks)
}

/// Handle one fully-read frame, returning any frames to write in reply.
fn handle_frame(
    frame: proto::Frame,
    executor: &SqlExecutor,
    max_chunk_len: u32,
) -> Result<Vec<(message::MessageType, Vec<u8>)>> {
    match message::MessageType::from_wire(frame.message_type) {
        Some(message::MessageType::SqlRequest) => {
            let req = message::decode_sql_request(&frame.body)?;
            match executor(&req.sql) {
                Ok(set) => {
                    // Encoding failures (e.g. an oversized row) are per-
                    // request failures: answer with an error frame echoing
                    // the correlation id and keep the session open (B10).
                    Ok(
                        build_result_frames(&set, req.request_id, max_chunk_len).unwrap_or_else(
                            |e| error_reply_frames(req.request_id, &StatementError::from(e)),
                        ),
                    )
                }
                Err(e) => Ok(error_reply_frames(req.request_id, &e)),
            }
        }
        Some(other) => Err(Error::Session(format!(
            "{other:?} is a server-to-client type; clients must not send it"
        ))),
        None => {
            // Unknown type per ADR-0008 §2: answer unknown *requests* with an
            // unsupported-request error echoing the correlation id; we cannot
            // distinguish request from notification for unknown types, so we
            // err toward "no silent request drops" and keep the session open.
            let unsupported = Error::UnsupportedRequest(String::new());
            Ok(vec![(
                message::MessageType::ErrorResponse,
                message::encode_error_response(&message::ErrorResponse {
                    request_id: probe_request_id(&frame.body),
                    domain: crate::error::DOMAIN,
                    subcode: unsupported.code().1,
                    message: format!(
                        "unsupported request type {:#06x} for protocol v1",
                        frame.message_type
                    ),
                }),
            )])
        }
    }
}

/// The single `ErrorResponse` frame answering a failed statement, echoing
/// `request_id` with the error's registered `(domain, subcode)` pair.
fn error_reply_frames(request_id: u64, e: &StatementError) -> Vec<(message::MessageType, Vec<u8>)> {
    vec![(
        message::MessageType::ErrorResponse,
        message::encode_error_response(&message::ErrorResponse {
            request_id,
            domain: e.domain,
            subcode: e.subcode,
            message: e.message.clone(),
        }),
    )]
}

/// Serve one established connection: handshake, then the frame loop.
///
/// Returns when the peer closes cleanly, the shutdown flag is observed
/// between frames, or a fatal framing/handshake error occurs. Unknown-type
/// errors are answered inline and do not end the session.
pub fn run_session(
    stream: &mut (impl std::io::Read + std::io::Write),
    shutdown: &AtomicBool,
    max_frame_len: u32,
    max_chunk_len: u32,
    executor: &SqlExecutor,
) -> Result<()> {
    // --- Versioned handshake (ADR-0002) -----------------------------------
    let mut preamble = [0u8; proto::handshake::HANDSHAKE_REQUEST_LEN];
    stream.read_exact(&mut preamble)?;
    let client = proto::decode_handshake_request(&preamble)?;
    let response = proto::negotiate_version(&client, proto::VERSION_V1, proto::VERSION_V1)?;
    match response {
        proto::HandshakeResponse::Accepted { .. } => {
            stream.write_all(&proto::encode_handshake_reply(&response)?)?;
        }
        proto::HandshakeResponse::UnsupportedVersion {
            min_version,
            max_version,
        } => {
            // Clean unsupported-version error frame carrying the versions we
            // do support (ADR-0002), then close.
            let body = message::encode_error_response(&message::ErrorResponse {
                request_id: 0,
                domain: crate::error::DOMAIN,
                subcode: Error::Handshake("unsupported version".to_string()).code().1,
                message: format!(
                    "unsupported protocol version {}..={}; server supports {min_version}..={max_version}",
                    client.min_version, client.max_version
                ),
            });
            proto::write_frame(
                stream,
                message::MessageType::ErrorResponse as u16,
                &body,
                max_frame_len,
            )?;
            return Err(Error::Handshake(format!(
                "client versions {}..={} unsupported",
                client.min_version, client.max_version
            )));
        }
    }

    // --- Frame loop --------------------------------------------------------
    while !shutdown.load(Ordering::Relaxed) {
        // None == clean peer close at a frame boundary.
        let Some(frame) = proto::read_frame(stream, max_frame_len)? else {
            return Ok(());
        };
        for (message_type, body) in handle_frame(frame, executor, max_chunk_len)? {
            proto::write_frame(stream, message_type as u16, &body, max_frame_len)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn executor() -> SqlExecutor {
        Box::new(|sql| Ok(EchoExecutor::execute(sql)))
    }

    #[test]
    fn sql_request_gets_schema_rows_completion_echoing_request_id() {
        let raw = proto::encode_frame(
            message::MessageType::SqlRequest as u16,
            &message::encode_sql_request(&message::SqlRequest {
                request_id: 5,
                sql: "select 1".to_string(),
            }),
            u32::MAX,
        )
        .unwrap();
        let (frame, _) = proto::decode_frame(&raw, u32::MAX).unwrap().unwrap();
        let replies = handle_frame(frame, &executor(), proto::DEFAULT_CHUNK_LEN).unwrap();
        let types: Vec<_> = replies.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            types,
            vec![
                message::MessageType::ResultSchema,
                message::MessageType::RowsChunk,
                message::MessageType::QueryComplete,
            ]
        );
        let schema = message::decode_result_schema(&replies[0].1).unwrap();
        assert_eq!(schema.request_id, 5);
        assert_eq!(schema.columns[0].name, "result");
        let rows = message::decode_rows_chunk(&replies[1].1).unwrap();
        assert_eq!(rows.request_id, 5);
        assert_eq!(rows.rows, vec![vec![Value::Text("select 1".to_string())]]);
        let done = message::decode_query_complete(&replies[2].1).unwrap();
        assert_eq!(done.request_id, 5);
    }

    #[test]
    fn executor_error_becomes_error_response_with_wire_code() {
        let failing: SqlExecutor =
            Box::new(|_| Err(StatementError::from(Error::Session("boom".to_string()))));
        let raw = proto::encode_frame(
            message::MessageType::SqlRequest as u16,
            &message::encode_sql_request(&message::SqlRequest {
                request_id: 3,
                sql: "bad".to_string(),
            }),
            u32::MAX,
        )
        .unwrap();
        let (frame, _) = proto::decode_frame(&raw, u32::MAX).unwrap().unwrap();
        let replies = handle_frame(frame, &failing, proto::DEFAULT_CHUNK_LEN).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, message::MessageType::ErrorResponse);
        let err = message::decode_error_response(&replies[0].1).unwrap();
        assert_eq!(err.request_id, 3);
        assert_eq!(err.code_pair(), (crate::error::DOMAIN, 0x0007));
    }

    /// ADR-0008 §2: unknown request types get an unsupported-request reply
    /// echoing the leading correlation id, and never kill the session.
    #[test]
    fn unknown_request_is_answered_not_dropped() {
        let mut body = Vec::new();
        body.extend_from_slice(&99u64.to_be_bytes());
        body.extend_from_slice(b"future stuff");
        let raw = proto::encode_frame(0xBEEF, &body, u32::MAX).unwrap();
        let (frame, _) = proto::decode_frame(&raw, u32::MAX).unwrap().unwrap();
        let replies = handle_frame(frame, &executor(), proto::DEFAULT_CHUNK_LEN).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, message::MessageType::ErrorResponse);
        let err = message::decode_error_response(&replies[0].1).unwrap();
        assert_eq!(err.request_id, 99);
        assert_eq!(err.code_pair(), (crate::error::DOMAIN, 0x0009));
    }

    #[test]
    fn short_unknown_body_probes_request_id_zero() {
        let raw = proto::encode_frame(0x1234, &[1, 2, 3], u32::MAX).unwrap();
        let (frame, _) = proto::decode_frame(&raw, u32::MAX).unwrap().unwrap();
        let replies = handle_frame(frame, &executor(), proto::DEFAULT_CHUNK_LEN).unwrap();
        let err = message::decode_error_response(&replies[0].1).unwrap();
        assert_eq!(err.request_id, 0);
    }

    #[test]
    fn server_to_client_types_sent_by_clients_close_the_session() {
        let raw = proto::encode_frame(
            message::MessageType::ResultSchema as u16,
            &message::encode_result_schema(&message::ResultSchema {
                request_id: 1,
                columns: Vec::new(),
            }),
            u32::MAX,
        )
        .unwrap();
        let (frame, _) = proto::decode_frame(&raw, u32::MAX).unwrap().unwrap();
        let err = handle_frame(frame, &executor(), proto::DEFAULT_CHUNK_LEN).unwrap_err();
        assert!(matches!(err, Error::Session(_)));
    }

    #[test]
    fn build_result_frames_splits_rows_by_byte_budget() {
        let set = message::ResultSet {
            columns: vec![message::ColumnDesc {
                name: "v".to_string(),
                decl_type: None,
            }],
            rows: (0..100)
                .map(|i| vec![Value::Text(format!("row-{i}-{}", "x".repeat(64)))])
                .collect(),
            rows_affected: 0,
            last_insert_rowid: 0,
        };
        let frames = build_result_frames(&set, 9, 1024).unwrap();

        assert_eq!(frames[0].0, message::MessageType::ResultSchema);
        assert_eq!(*frames.last().unwrap(), {
            (
                message::MessageType::QueryComplete,
                message::encode_query_complete(&message::QueryComplete {
                    request_id: 9,
                    rows_affected: 0,
                    last_insert_rowid: 0,
                }),
            )
        });

        let chunks = &frames[1..frames.len() - 1];
        assert!(chunks.len() > 1, "small budget must split rows");
        let mut seen = Vec::new();
        for (ty, body) in chunks {
            assert_eq!(*ty, message::MessageType::RowsChunk);
            assert!(body.len() <= 1024, "chunk exceeded budget: {}", body.len());
            seen.extend(message::decode_rows_chunk(body).unwrap().rows);
        }
        assert_eq!(seen, set.rows);

        // A generous budget keeps everything in a single chunk.
        let one = build_result_frames(&set, 9, u32::MAX).unwrap();
        assert_eq!(one.len(), 3); // schema + 1 chunk + completion
    }

    #[test]
    fn empty_row_set_yields_schema_and_completion_without_chunks() {
        let set = message::ResultSet {
            columns: vec![],
            rows: vec![],
            rows_affected: 0,
            last_insert_rowid: 0,
        };
        let frames = build_result_frames(&set, 1, 1024).unwrap();
        let types: Vec<_> = frames.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            types,
            vec![
                message::MessageType::ResultSchema,
                message::MessageType::QueryComplete,
            ]
        );
    }

    /// B10: the completion frame mirrors the result's mutation count
    /// (`rows_affected`), so DML acks carry what the engine committed.
    #[test]
    fn build_result_frames_reports_rows_affected_in_completion() {
        let set = message::ResultSet {
            columns: vec![],
            rows: vec![],
            rows_affected: 7,
            last_insert_rowid: 0,
        };
        let frames = build_result_frames(&set, 3, 1024).unwrap();
        let done = frames.last().unwrap();
        assert_eq!(done.0, message::MessageType::QueryComplete);
        let complete = message::decode_query_complete(&done.1).unwrap();
        assert_eq!(complete.request_id, 3);
        assert_eq!(complete.rows_affected, 7);
    }

    /// B5 invariant enforced by B10: one row whose encoded body exceeds the
    /// chunk budget can never be streamed — chunk_rows fails with a clear
    /// WireEncode error instead of emitting an over-budget frame.
    #[test]
    fn oversized_single_row_is_rejected_with_wire_encode_error() {
        let rows = vec![vec![Value::Text("x".repeat(200))]];
        let err = chunk_rows(1, rows, 64).unwrap_err();
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x000A)); // WireEncode
        assert!(err.to_string().contains("max_chunk_len"), "{}", err);
    }

    /// B10 error discipline: an unstreamable result is answered as an
    /// ErrorResponse echoing the correlation id, and the same session keeps
    /// serving further requests.
    #[test]
    fn oversized_result_gets_error_frame_and_session_survives() {
        let huge_row: SqlExecutor = Box::new(|_| {
            Ok(message::ResultSet {
                columns: vec![message::ColumnDesc {
                    name: "v".to_string(),
                    decl_type: None,
                }],
                rows: vec![vec![Value::Text("x".repeat(4096))]],
                rows_affected: 0,
                last_insert_rowid: 0,
            })
        });

        let raw = proto::encode_frame(
            message::MessageType::SqlRequest as u16,
            &message::encode_sql_request(&message::SqlRequest {
                request_id: 11,
                sql: "select big".to_string(),
            }),
            u32::MAX,
        )
        .unwrap();
        let (frame, _) = proto::decode_frame(&raw, u32::MAX).unwrap().unwrap();
        // Budget far below the single 4 KiB row: no chunk can ever hold it.
        let replies = handle_frame(frame, &huge_row, 64).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, message::MessageType::ErrorResponse);
        let err = message::decode_error_response(&replies[0].1).unwrap();
        assert_eq!(err.request_id, 11);
        assert_eq!(err.code_pair(), (crate::error::DOMAIN, 0x000A));

        // The session-level handler returned Ok, so the loop continues; a
        // follow-up request against the same connection is served normally.
        let raw = proto::encode_frame(
            message::MessageType::SqlRequest as u16,
            &message::encode_sql_request(&message::SqlRequest {
                request_id: 12,
                sql: "select small".to_string(),
            }),
            u32::MAX,
        )
        .unwrap();
        let (frame, _) = proto::decode_frame(&raw, u32::MAX).unwrap().unwrap();
        let replies = handle_frame(frame, &huge_row, u32::MAX).unwrap();
        assert_eq!(replies[0].0, message::MessageType::ResultSchema);
    }

    /// Full session over in-memory pipes: handshake then one exchange, then
    /// clean EOF closes the session without error.
    #[test]
    fn run_session_speaks_handshake_then_exchange_in_memory() {
        struct Pipe {
            input: Cursor<Vec<u8>>,
            output: Vec<u8>,
        }
        impl std::io::Read for Pipe {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.input.read(buf)
            }
        }
        impl std::io::Write for Pipe {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.output.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let hs =
            proto::encode_handshake_request(&proto::HandshakeRequest::exact(proto::VERSION_V1));
        let req = proto::encode_frame(
            message::MessageType::SqlRequest as u16,
            &message::encode_sql_request(&message::SqlRequest {
                request_id: 1,
                sql: "select 'x'".to_string(),
            }),
            u32::MAX,
        )
        .unwrap();
        let mut wire = Vec::new();
        wire.extend_from_slice(&hs);
        wire.extend_from_slice(&req);

        let shutdown = AtomicBool::new(false);
        let mut pipe = Pipe {
            input: Cursor::new(wire),
            output: Vec::new(),
        };
        run_session(
            &mut pipe,
            &shutdown,
            proto::DEFAULT_MAX_FRAME_LEN,
            proto::DEFAULT_CHUNK_LEN,
            &executor(),
        )
        .unwrap();

        // Reply prefix: 6-byte accepted handshake (version 1, no caps).
        assert_eq!(&pipe.output[..6], &[0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
        // Then exactly three well-formed reply frames.
        let mut rest = &pipe.output[6..];
        for expected in [
            message::MessageType::ResultSchema,
            message::MessageType::RowsChunk,
            message::MessageType::QueryComplete,
        ] {
            let (frame, used) = proto::decode_frame(rest, u32::MAX)
                .unwrap()
                .expect("complete reply frame");
            assert_eq!(frame.message_type, expected as u16);
            rest = &rest[used..];
        }
        assert!(rest.is_empty(), "no trailing garbage after replies");
    }
}
