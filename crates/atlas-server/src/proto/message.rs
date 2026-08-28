//! Message layer: typed bodies carried inside ATLP frames (milestone 2.11).
//!
//! Request messages carry a sender-chosen `request_id u64`; every response,
//! chunk, completion, or error echoes it (ADR-0008 §1). SQL results stream
//! **column-schema-first** ([`ResultSchema`]), then one or more [`RowsChunk`]
//! frames, then a [`QueryComplete`] completion frame carrying rows-affected
//! and last-insert-rowid (ADR-0002). Values use the tagged primitive encoding
//! (`null | i64 | f64 | text | blob`) over [`atlas_storage::value::Value`]
//! (contract C1), preserving NaN/Inf bit patterns and BLOB bytes exactly.
//!
//! Chunked object-transfer shapes ([`ObjectDataChunk`]/[`ObjectDataEnd`]) are
//! defined now per ADR-0008 §4 so multi-GB transfers (milestone 5) need no
//! wire redesign: a transfer is a sequence of bounded data frames terminated
//! by an end frame carrying total length and checksum.
//!
//! Body evolution is **additive** per ADR-0002: decoders read their known
//! prefix and *tolerate* unknown trailing fields rather than rejecting them.
//! Encoding is fallible because [`Value`] is `#[non_exhaustive]`: a variant
//! this build cannot represent fails with [`Error::WireEncode`] instead of
//! silently corrupting the stream.

use crate::{Error, Result};
use atlas_storage::value::Value;

/// Message-type tags (u16) for protocol v1, per ADR-0002's type-tag registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum MessageType {
    /// Client → server: execute SQL text. The only v1 request type.
    SqlRequest = 0x0001,
    /// Server → client: result column schema (streams first).
    ResultSchema = 0x0002,
    /// Server → client: a chunk of result rows.
    RowsChunk = 0x0003,
    /// Server → client: terminal completion of a SQL request.
    QueryComplete = 0x0004,
    /// Server → client: error response echoing a `request_id`.
    ErrorResponse = 0x0005,
    /// Both directions: bounded object-data chunk (ADR-0008 §4; used by later
    /// milestones for PUT/GET streaming).
    ObjectDataChunk = 0x0010,
    /// Both directions: end of an object transfer with total length +
    /// checksum (ADR-0008 §4).
    ObjectDataEnd = 0x0011,
}

impl MessageType {
    /// Map a wire tag to a known message type; `None` means unknown to this
    /// build (the skip/error path of ADR-0002 / ADR-0008 §2 applies).
    pub fn from_wire(tag: u16) -> Option<Self> {
        match tag {
            0x0001 => Some(Self::SqlRequest),
            0x0002 => Some(Self::ResultSchema),
            0x0003 => Some(Self::RowsChunk),
            0x0004 => Some(Self::QueryComplete),
            0x0005 => Some(Self::ErrorResponse),
            0x0010 => Some(Self::ObjectDataChunk),
            0x0011 => Some(Self::ObjectDataEnd),
            _ => None,
        }
    }

    /// True if this is a client→server message that expects a correlated
    /// reply. Per ADR-0008 §2 unknown *request* types must never be silently
    /// dropped; only these types may be answered.
    pub fn is_request(self) -> bool {
        matches!(self, Self::SqlRequest)
    }
}

/// One result column: name plus optional declared type as written in DDL
/// (e.g. `"INTEGER"`); the engine's authoritative type text travels verbatim
/// per ADR-0009.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDesc {
    /// Column name as it should be displayed by clients.
    pub name: String,
    /// Declared type string from DDL, if any.
    pub decl_type: Option<String>,
}

/// A complete SQL result (contract shape shared with the executor seam):
/// column descriptions plus rows of C1 [`Value`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultSet {
    /// Column schema, ordered as the rows' cells are.
    pub columns: Vec<ColumnDesc>,
    /// Result rows; each row has exactly `columns.len()` cells.
    pub rows: Vec<Vec<Value>>,
    /// Rows affected by a mutating statement (DML), as reported by the
    /// engine after its durable commit (step 2.14); 0 otherwise. Mirrored
    /// into the terminal [`QueryComplete`] frame (appended by B10).
    pub rows_affected: i64,
    /// SQLite `last_insert_rowid()` for the statement, when it was an
    /// INSERT (milestone 3.11 preview, B13). Internal-only: carried into
    /// the [`QueryComplete`] frame's identically-named wire field; not
    /// itself encoded per-row.
    pub last_insert_rowid: i64,
}

/// Client → server: execute SQL text (`0x0001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlRequest {
    /// Sender-chosen correlation id echoed by the response (ADR-0008 §1).
    pub request_id: u64,
    /// SQL statement text, SQLite dialect.
    pub sql: String,
}

/// Server → client: result column schema (`0x0002`), streams before rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultSchema {
    /// Correlation id of the originating [`SqlRequest`].
    pub request_id: u64,
    /// Ordered column descriptions.
    pub columns: Vec<ColumnDesc>,
}

/// Server → client: a chunk of result rows (`0x0003`).
///
/// Large result sets stream as several `RowsChunk` frames between the schema
/// and completion frames; empty results may emit none.
#[derive(Debug, Clone, PartialEq)]
pub struct RowsChunk {
    /// Correlation id of the originating [`SqlRequest`].
    pub request_id: u64,
    /// Rows in this chunk; each row matches the schema width.
    pub rows: Vec<Vec<Value>>,
}

/// Server → client: terminal frame of a SQL exchange (`0x0004`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryComplete {
    /// Correlation id of the originating [`SqlRequest`].
    pub request_id: u64,
    /// Rows affected for mutating statements; 0 otherwise.
    pub rows_affected: i64,
    /// SQLite `last_insert_rowid()` semantics; 0 when not applicable.
    pub last_insert_rowid: i64,
}

/// Server → client: error response (`0x0005`).
///
/// Carries the stable `(domain, subcode)` pair from `docs/error-codes.md`
/// per ADR-0002's errors rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorResponse {
    /// Correlation id of the failing request (0 when none applies, e.g.
    /// handshake rejection).
    pub request_id: u64,
    /// Error domain (crate prefix), e.g. `0x0100` for `atlas-server`.
    pub domain: u16,
    /// Error subcode within the domain.
    pub subcode: u16,
    /// Human-readable detail for logs and CLI display.
    pub message: String,
}

impl ErrorResponse {
    /// The stable `(domain, subcode)` pair this error carries, for callers
    /// that want to branch on codes without unpacking fields.
    pub fn code_pair(&self) -> (u16, u16) {
        (self.domain, self.subcode)
    }
}

/// Bounded object-data chunk (`0x0010`, ADR-0008 §4). Defined now, consumed
/// by milestone-5 transfer code; never larger than the session chunk size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDataChunk {
    /// Correlation id of the transfer.
    pub request_id: u64,
    /// Opaque bytes (≤ configured chunk size).
    pub data: Vec<u8>,
}

/// Terminal frame of a chunked object transfer (`0x0011`, ADR-0008 §4).
/// The checksum covers the full transferred payload and is verified before
/// the transfer is acknowledged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDataEnd {
    /// Correlation id of the transfer.
    pub request_id: u64,
    /// Total payload length across all chunks.
    pub total_len: u64,
    /// Checksum of the full payload (algorithm pinned when object transfer
    /// lands; reserved field until then).
    pub checksum: u64,
}

// ---------------------------------------------------------------------------
// Wire encoding primitives (big-endian throughout, matching ADR-0002 frames).
// ---------------------------------------------------------------------------

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn take<'a>(buf: &mut &'a [u8], n: usize, what: &str) -> Result<&'a [u8]> {
    if buf.len() < n {
        return Err(Error::FrameDecode(format!(
            "truncated {what}: need {n} bytes, have {}",
            buf.len()
        )));
    }
    let (head, tail) = buf.split_at(n);
    *buf = tail;
    Ok(head)
}

fn take_u8(buf: &mut &[u8], what: &str) -> Result<u8> {
    Ok(take(buf, 1, what)?[0])
}

fn take_u16(buf: &mut &[u8], what: &str) -> Result<u16> {
    let b = take(buf, 2, what)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

fn take_u32(buf: &mut &[u8], what: &str) -> Result<u32> {
    let b = take(buf, 4, what)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn take_u64(buf: &mut &[u8], what: &str) -> Result<u64> {
    let b = take(buf, 8, what)?;
    Ok(u64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn take_i64(buf: &mut &[u8], what: &str) -> Result<i64> {
    Ok(take_u64(buf, what)? as i64)
}

fn take_string(buf: &mut &[u8], what: &str) -> Result<String> {
    let len = take_u32(buf, what)? as usize;
    let bytes = take(buf, len, what)?;
    String::from_utf8(bytes.to_vec())
        .map_err(|e| Error::FrameDecode(format!("{what} is not valid UTF-8: {e}")))
}

fn take_bytes(buf: &mut &[u8], what: &str) -> Result<Vec<u8>> {
    let len = take_u32(buf, what)? as usize;
    Ok(take(buf, len, what)?.to_vec())
}

/// Encode a C1 [`Value`] using ADR-0002's tagged primitive form.
///
/// Tag byte: `0x00` NULL, `0x01` INTEGER (i64 be), `0x02` REAL (IEEE-754 f64
/// bit pattern, preserving NaN payloads), `0x03` TEXT (`len u32 | utf8`),
/// `0x04` BLOB (`len u32 | bytes`). Fails with [`Error::WireEncode`] if a
/// future (non-exhaustive) `Value` variant appears that this build cannot
/// represent.
pub fn encode_value(out: &mut Vec<u8>, value: &Value) -> Result<()> {
    match value {
        Value::Null => out.push(0x00),
        Value::Integer(v) => {
            out.push(0x01);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::Real(v) => {
            out.push(0x02);
            out.extend_from_slice(&v.to_bits().to_be_bytes());
        }
        Value::Text(s) => {
            out.push(0x03);
            push_str(out, s);
        }
        Value::Blob(b) => {
            out.push(0x04);
            push_u32(out, b.len() as u32);
            out.extend_from_slice(b);
        }
        other => {
            return Err(Error::WireEncode(format!(
                "value variant {other:?} has no ATLP v1 encoding"
            )));
        }
    }
    Ok(())
}

/// Decode one tagged [`Value`]; tolerates unknown trailing fields per
/// ADR-0002 (callers stop at their known prefix).
pub fn decode_value(buf: &mut &[u8]) -> Result<Value> {
    match take_u8(buf, "value tag")? {
        0x00 => Ok(Value::Null),
        0x01 => Ok(Value::Integer(take_i64(buf, "integer value")?)),
        // IEEE-754 bits travel verbatim so NaN payloads survive the trip.
        0x02 => Ok(Value::Real(f64::from_bits(take_u64(buf, "real value")?))),
        0x03 => Ok(Value::Text(take_string(buf, "text value")?)),
        0x04 => Ok(Value::Blob(take_bytes(buf, "blob value")?)),
        other => Err(Error::FrameDecode(format!(
            "unknown value tag {other:#04x}"
        ))),
    }
}

fn push_columns(out: &mut Vec<u8>, columns: &[ColumnDesc]) {
    push_u32(out, columns.len() as u32);
    for col in columns {
        push_str(out, &col.name);
        match &col.decl_type {
            None => out.push(0x00),
            Some(decl) => {
                out.push(0x01);
                push_str(out, decl);
            }
        }
    }
}

fn take_columns(buf: &mut &[u8], what: &str) -> Result<Vec<ColumnDesc>> {
    let count = take_u32(buf, what)? as usize;
    let mut columns = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let name = take_string(buf, what)?;
        let decl_type = match take_u8(buf, "column decl flag")? {
            0x00 => None,
            0x01 => Some(take_string(buf, what)?),
            other => {
                return Err(Error::FrameDecode(format!(
                    "unknown column decl flag {other:#04x}"
                )));
            }
        };
        columns.push(ColumnDesc { name, decl_type });
    }
    Ok(columns)
}

fn push_rows(out: &mut Vec<u8>, rows: &[Vec<Value>]) -> Result<()> {
    push_u32(out, rows.len() as u32);
    for row in rows {
        push_u32(out, row.len() as u32);
        for value in row {
            encode_value(out, value)?;
        }
    }
    Ok(())
}

fn take_rows(buf: &mut &[u8], what: &str) -> Result<Vec<Vec<Value>>> {
    let count = take_u32(buf, what)? as usize;
    let mut rows = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let width = take_u32(buf, what)? as usize;
        let mut row = Vec::with_capacity(width.min(1024));
        for _ in 0..width {
            row.push(decode_value(buf)?);
        }
        rows.push(row);
    }
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Per-message encode/decode pairs.
// ---------------------------------------------------------------------------

/// Encode a [`SqlRequest`] body.
pub fn encode_sql_request(req: &SqlRequest) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + req.sql.len());
    out.extend_from_slice(&req.request_id.to_be_bytes());
    push_str(&mut out, &req.sql);
    out
}

/// Decode a [`SqlRequest`] body; tolerates unknown trailing fields.
pub fn decode_sql_request(mut buf: &[u8]) -> Result<SqlRequest> {
    Ok(SqlRequest {
        request_id: take_u64(&mut buf, "sql request")?,
        sql: take_string(&mut buf, "sql request")?,
    })
}

/// Encode a [`ResultSchema`] body.
pub fn encode_result_schema(msg: &ResultSchema) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&msg.request_id.to_be_bytes());
    push_columns(&mut out, &msg.columns);
    out
}

/// Decode a [`ResultSchema`] body; tolerates unknown trailing fields.
pub fn decode_result_schema(mut buf: &[u8]) -> Result<ResultSchema> {
    Ok(ResultSchema {
        request_id: take_u64(&mut buf, "result schema")?,
        columns: take_columns(&mut buf, "result schema")?,
    })
}

/// Encode a [`RowsChunk`] body; fails if any cell cannot be represented on
/// the wire ([`Error::WireEncode`]).
pub fn encode_rows_chunk(msg: &RowsChunk) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(&msg.request_id.to_be_bytes());
    push_rows(&mut out, &msg.rows)?;
    Ok(out)
}

/// Decode a [`RowsChunk`] body; tolerates unknown trailing fields.
pub fn decode_rows_chunk(mut buf: &[u8]) -> Result<RowsChunk> {
    Ok(RowsChunk {
        request_id: take_u64(&mut buf, "rows chunk")?,
        rows: take_rows(&mut buf, "rows chunk")?,
    })
}

/// Encode a [`QueryComplete`] body.
pub fn encode_query_complete(msg: &QueryComplete) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&msg.request_id.to_be_bytes());
    out.extend_from_slice(&msg.rows_affected.to_be_bytes());
    out.extend_from_slice(&msg.last_insert_rowid.to_be_bytes());
    out
}

/// Decode a [`QueryComplete`] body; tolerates unknown trailing fields.
pub fn decode_query_complete(mut buf: &[u8]) -> Result<QueryComplete> {
    Ok(QueryComplete {
        request_id: take_u64(&mut buf, "query complete")?,
        rows_affected: take_i64(&mut buf, "query complete")?,
        last_insert_rowid: take_i64(&mut buf, "query complete")?,
    })
}

/// Encode an [`ErrorResponse`] body.
pub fn encode_error_response(msg: &ErrorResponse) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&msg.request_id.to_be_bytes());
    out.extend_from_slice(&msg.domain.to_be_bytes());
    out.extend_from_slice(&msg.subcode.to_be_bytes());
    push_str(&mut out, &msg.message);
    out
}

/// Decode an [`ErrorResponse`] body; tolerates unknown trailing fields.
pub fn decode_error_response(mut buf: &[u8]) -> Result<ErrorResponse> {
    Ok(ErrorResponse {
        request_id: take_u64(&mut buf, "error response")?,
        domain: take_u16(&mut buf, "error response")?,
        subcode: take_u16(&mut buf, "error response")?,
        message: take_string(&mut buf, "error response")?,
    })
}

/// Encode an [`ObjectDataChunk`] body.
pub fn encode_object_data_chunk(msg: &ObjectDataChunk) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + msg.data.len());
    out.extend_from_slice(&msg.request_id.to_be_bytes());
    push_u32(&mut out, msg.data.len() as u32);
    out.extend_from_slice(&msg.data);
    out
}

/// Decode an [`ObjectDataChunk`] body; tolerates unknown trailing fields.
pub fn decode_object_data_chunk(mut buf: &[u8]) -> Result<ObjectDataChunk> {
    Ok(ObjectDataChunk {
        request_id: take_u64(&mut buf, "object data chunk")?,
        data: take_bytes(&mut buf, "object data chunk")?,
    })
}

/// Encode an [`ObjectDataEnd`] body.
pub fn encode_object_data_end(msg: &ObjectDataEnd) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&msg.request_id.to_be_bytes());
    out.extend_from_slice(&msg.total_len.to_be_bytes());
    out.extend_from_slice(&msg.checksum.to_be_bytes());
    out
}

/// Decode an [`ObjectDataEnd`] body; tolerates unknown trailing fields.
pub fn decode_object_data_end(mut buf: &[u8]) -> Result<ObjectDataEnd> {
    Ok(ObjectDataEnd {
        request_id: take_u64(&mut buf, "object data end")?,
        total_len: take_u64(&mut buf, "object data end")?,
        checksum: take_u64(&mut buf, "object data end")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden bytes for `SqlRequest { request_id: 7, sql: "select 1" }`.
    #[test]
    fn golden_sql_request_bytes() {
        let body = encode_sql_request(&SqlRequest {
            request_id: 7,
            sql: "select 1".to_string(),
        });
        assert_eq!(
            body,
            vec![
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, // request_id
                0x00, 0x00, 0x00, 0x08, // sql length
                b's', b'e', b'l', b'e', b'c', b't', b' ', b'1',
            ]
        );
        assert_eq!(decode_sql_request(&body).unwrap().sql, "select 1");
    }

    /// Golden bytes for `ErrorResponse` echoing request 7 with code
    /// `0x0100/0x0004` and message `boom`.
    #[test]
    fn golden_error_response_bytes() {
        let msg = ErrorResponse {
            request_id: 7,
            domain: 0x0100,
            subcode: 0x0004,
            message: "boom".to_string(),
        };
        assert_eq!(
            encode_error_response(&msg),
            vec![
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, // request_id
                0x01, 0x00, // domain
                0x00, 0x04, // subcode
                0x00, 0x00, 0x00, 0x04, // message length
                b'b', b'o', b'o', b'm',
            ]
        );
        assert_eq!(
            decode_error_response(&encode_error_response(&msg)).unwrap(),
            msg
        );
        assert_eq!(msg.code_pair(), (0x0100, 0x0004));
    }

    /// Every storage class survives the tagged encoding exactly; REAL keeps
    /// its NaN bit pattern (ADR-0002's exactness requirement).
    #[test]
    fn values_roundtrip_exactly_including_nan() {
        let nan = f64::from_bits(0x7FF8_0000_DEAD_BEEF);
        let values = vec![
            Value::Null,
            Value::Integer(i64::MIN),
            Value::Integer(-1),
            Value::Real(nan),
            Value::Real(f64::NEG_INFINITY),
            Value::Real(-0.0),
            Value::Text("héllo 🦀".to_string()),
            Value::Text(String::new()),
            Value::Blob(vec![0x00, 0xFF, 0xDE, 0xAD]),
            Value::Blob(Vec::new()),
        ];
        let mut buf = Vec::new();
        push_rows(&mut buf, std::slice::from_ref(&values)).unwrap();
        let decoded = take_rows(&mut &buf[..], "test").unwrap();
        assert_eq!(decoded.len(), 1);
        // IEEE equality never holds for NaN (NaN != NaN), so REAL cells are
        // compared by bit pattern and everything else structurally.
        for (i, (got, want)) in decoded[0].iter().zip(values.iter()).enumerate() {
            match (got, want) {
                (Value::Real(g), Value::Real(w)) => {
                    assert_eq!(g.to_bits(), w.to_bits(), "cell {i}");
                }
                _ => assert_eq!(got, want, "cell {i}"),
            }
        }
        // The payload NaN survived exactly, bits and all (ADR-0002 exactness).
        match &decoded[0][3] {
            Value::Real(r) => assert_eq!(r.to_bits(), 0x7FF8_0000_DEAD_BEEF),
            other => panic!("cell 3 should be REAL, got {other:?}"),
        }
    }

    /// Golden bytes for NULL / INTEGER / TEXT value encodings.
    #[test]
    fn golden_value_encodings() {
        let mut buf = Vec::new();
        encode_value(&mut buf, &Value::Null).unwrap();
        assert_eq!(buf, [0x00]);

        buf.clear();
        encode_value(&mut buf, &Value::Integer(258)).unwrap();
        assert_eq!(buf, [0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02]);

        buf.clear();
        encode_value(&mut buf, &Value::Text("hi".to_string())).unwrap();
        assert_eq!(buf, [0x03, 0x00, 0x00, 0x00, 0x02, b'h', b'i']);
    }

    #[test]
    fn unknown_value_tag_is_rejected() {
        let err = decode_value(&mut &[0x7F][..]).unwrap_err();
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0004));
    }

    /// Schema → rows-chunk → completion round-trip over one result set,
    /// matching the streaming order ADR-0002 mandates.
    #[test]
    fn schema_rows_completion_roundtrip_with_column_descriptions() {
        let set = ResultSet {
            columns: vec![
                ColumnDesc {
                    name: "id".to_string(),
                    decl_type: Some("INTEGER".to_string()),
                },
                ColumnDesc {
                    name: "note".to_string(),
                    decl_type: None,
                },
            ],
            rows: vec![
                vec![Value::Integer(1), Value::Text("a".to_string())],
                vec![Value::Null, Value::Blob(vec![1, 2, 3])],
            ],
            rows_affected: 0,
            last_insert_rowid: 0,
        };

        let schema_body = encode_result_schema(&ResultSchema {
            request_id: 42,
            columns: set.columns.clone(),
        });
        let schema = decode_result_schema(&schema_body).unwrap();
        assert_eq!(schema.request_id, 42);
        assert_eq!(schema.columns, set.columns);

        let rows_body = encode_rows_chunk(&RowsChunk {
            request_id: 42,
            rows: set.rows.clone(),
        })
        .unwrap();
        let rows = decode_rows_chunk(&rows_body).unwrap();
        assert_eq!(rows.request_id, 42);
        assert_eq!(rows.rows, set.rows);

        let done_body = encode_query_complete(&QueryComplete {
            request_id: 42,
            rows_affected: 0,
            last_insert_rowid: 0,
        });
        let done = decode_query_complete(&done_body).unwrap();
        assert_eq!(done.request_id, 42);

        // B10: the shared result shape carries the mutation count that the
        // completion frame mirrors.
        let set = ResultSet {
            columns: vec![],
            rows: vec![],
            rows_affected: 3,
            last_insert_rowid: 0,
        };
        assert_eq!(set.rows_affected, 3);
    }

    /// Additive evolution rule (ADR-0002): unknown trailing fields after a
    /// known prefix must be tolerated by readers.
    #[test]
    fn decoders_tolerate_unknown_trailing_fields() {
        let mut body = encode_sql_request(&SqlRequest {
            request_id: 9,
            sql: "select 1".to_string(),
        });
        body.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let req = decode_sql_request(&body).unwrap();
        assert_eq!(req.request_id, 9);
        assert_eq!(req.sql, "select 1");
    }

    #[test]
    fn truncated_bodies_are_framing_errors() {
        let body = encode_error_response(&ErrorResponse {
            request_id: 1,
            domain: 0x0100,
            subcode: 0x0001,
            message: "x".to_string(),
        });
        for cut in 0..body.len() {
            assert!(
                decode_error_response(&body[..cut]).is_err(),
                "cut={cut} should not decode"
            );
        }
    }

    #[test]
    fn chunked_object_transfer_shapes_roundtrip() {
        let chunk = ObjectDataChunk {
            request_id: 77,
            data: vec![0xAB; 16],
        };
        assert_eq!(
            decode_object_data_chunk(&encode_object_data_chunk(&chunk)).unwrap(),
            chunk
        );

        let end = ObjectDataEnd {
            request_id: 77,
            total_len: 0x1234_5678_9ABC_DEF0,
            checksum: 0x0102_0304_0506_0708,
        };
        assert_eq!(
            decode_object_data_end(&encode_object_data_end(&end)).unwrap(),
            end
        );
    }

    #[test]
    fn message_type_tags_are_stable_and_classified() {
        assert_eq!(MessageType::SqlRequest as u16, 0x0001);
        assert_eq!(MessageType::ErrorResponse as u16, 0x0005);
        for tag in [0x0001u16, 0x0002, 0x0003, 0x0004, 0x0005, 0x0010, 0x0011] {
            assert!(MessageType::from_wire(tag).is_some(), "{tag:#06x}");
        }
        assert!(MessageType::from_wire(0xBEEF).is_none());
        assert!(MessageType::SqlRequest.is_request());
        // Only request types classify as requests; responses/streams do not.
        for response_tag in [0x0002u16, 0x0003, 0x0004, 0x0005, 0x0010, 0x0011] {
            let ty = MessageType::from_wire(response_tag).unwrap();
            assert!(!ty.is_request(), "{ty:?} must not be a request type");
        }
    }
}
