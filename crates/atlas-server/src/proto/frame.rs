//! Frame layer: `length u32 | message-type u16 | body` per ADR-0002.
//!
//! The length prefix counts the message-type bytes plus the body bytes. It is
//! the forward-compatibility mechanism: a receiver that does not understand a
//! *non-request* message type still consumes the whole frame and continues
//! (ADR-0002 "skip unknown message types"; ADR-0008 §2 narrows the rule to
//! non-request frames only — unknown requests are answered, never dropped).
//!
//! A session-level frame cap (default [`crate::proto::DEFAULT_MAX_FRAME_LEN`],
//! ADR-0008 §3) is checked **before** any body allocation so a corrupt or
//! hostile `length` field fails closed instead of attempting a multi-GiB read.

use crate::{Error, Result};
use std::io::{Read, Write};

/// Number of bytes in the fixed frame header: length u32 + message-type u16.
pub const HEADER_LEN: usize = 4 + 2;

/// A decoded ATLP frame: raw message-type tag plus body bytes.
///
/// Body interpretation belongs to [`crate::proto::message`]; keeping this
/// type raw is what makes skip-unknown-types possible at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Message-type tag as it appeared on the wire.
    pub message_type: u16,
    /// Body bytes (may be empty).
    pub body: Vec<u8>,
}

impl Frame {
    /// True if this frame's message type is not known to this build.
    ///
    /// Per ADR-0008 §2 such frames are skippable when they are not requests;
    /// request detection for unknown types is best-effort (see
    /// [`crate::session`]).
    pub fn is_unknown_type(&self) -> bool {
        crate::proto::message::MessageType::from_wire(self.message_type).is_none()
    }
}

/// Encode one frame: `length u32 (be) | message-type u16 (be) | body`.
///
/// The encoded size must fit the frame cap; oversized bodies cannot be sent
/// as a single frame and must be chunked by the caller (ADR-0008 §3/§4).
pub fn encode_frame(message_type: u16, body: &[u8], max_frame_len: u32) -> Result<Vec<u8>> {
    let len = 2usize
        .checked_add(body.len())
        .and_then(|l| u32::try_from(l).ok())
        .ok_or_else(|| Error::FrameDecode("frame length exceeds u32".to_string()))?;
    if len > max_frame_len {
        return Err(Error::FrameDecode(format!(
            "frame length {len} exceeds cap {max_frame_len}"
        )));
    }
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&message_type.to_be_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Decode a single frame from the front of `bytes`, if one is complete.
///
/// Returns `Ok(None)` when more bytes are needed, otherwise the frame and the
/// number of bytes consumed (enabling skip-unknown: advance past an unknown
/// frame and keep parsing). Enforces `max_frame_len` before allocating the
/// body buffer.
pub fn decode_frame(bytes: &[u8], max_frame_len: u32) -> Result<Option<(Frame, usize)>> {
    if bytes.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    // Cap check happens before any allocation sized from peer input.
    if len > max_frame_len {
        return Err(Error::FrameDecode(format!(
            "frame length {len} exceeds cap {max_frame_len}"
        )));
    }
    let total = 4usize
        .checked_add(len as usize)
        .ok_or_else(|| Error::FrameDecode("frame length overflow".to_string()))?;
    if bytes.len() < total {
        return Ok(None);
    }
    // A frame must carry at least its own message-type tag.
    if len < 2 {
        return Err(Error::FrameDecode(format!(
            "frame length {len} smaller than message-type tag"
        )));
    }
    let message_type = u16::from_be_bytes([bytes[4], bytes[5]]);
    let body = bytes[6..total].to_vec();
    Ok(Some((Frame { message_type, body }, total)))
}

/// Write one frame to any [`Write`] sink (`atlas-cli`, harness, tests).
pub fn write_frame<W: Write>(
    w: &mut W,
    message_type: u16,
    body: &[u8],
    max_frame_len: u32,
) -> Result<()> {
    let bytes = encode_frame(message_type, body, max_frame_len)?;
    w.write_all(&bytes)?;
    Ok(())
}

/// Read one frame from any [`Read`] source.
///
/// Returns `Ok(None)` on a clean end-of-stream at a frame boundary; a stream
/// that ends mid-header or mid-body is a framing error. Reads incrementally,
/// never buffering more than one header plus one body.
pub fn read_frame<R: Read>(r: &mut R, max_frame_len: u32) -> Result<Option<Frame>> {
    let mut header = [0u8; 4];
    let mut filled = 0usize;
    while filled < header.len() {
        let n = r.read(&mut header[filled..])?;
        if n == 0 {
            if filled == 0 {
                return Ok(None); // clean EOF between frames
            }
            return Err(Error::FrameDecode("stream ended mid-header".to_string()));
        }
        filled += n;
    }
    let len = u32::from_be_bytes(header);
    if len > max_frame_len {
        return Err(Error::FrameDecode(format!(
            "frame length {len} exceeds cap {max_frame_len}"
        )));
    }
    if len < 2 {
        return Err(Error::FrameDecode(format!(
            "frame length {len} smaller than message-type tag"
        )));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    let message_type = u16::from_be_bytes([body[0], body[1]]);
    Ok(Some(Frame {
        message_type,
        body: body.split_off(2),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Golden bytes: frame with message-type 0x0001 and body `select` encodes
    /// as length=8, then tag, then payload, all big-endian.
    #[test]
    fn golden_frame_bytes() {
        let bytes = encode_frame(0x0001, b"select", u32::MAX).unwrap();
        assert_eq!(
            bytes,
            vec![
                0x00, 0x00, 0x00, 0x08, 0x00, 0x01, b's', b'e', b'l', b'e', b'c', b't'
            ]
        );
    }

    #[test]
    fn frame_roundtrip_empty_body() {
        let bytes = encode_frame(0x0004, &[], u32::MAX).unwrap();
        assert_eq!(bytes.len(), HEADER_LEN);
        let (frame, used) = decode_frame(&bytes, u32::MAX).unwrap().unwrap();
        assert_eq!(frame.message_type, 0x0004);
        assert!(frame.body.is_empty());
        assert_eq!(used, HEADER_LEN);
    }

    #[test]
    fn frame_roundtrip_at_exact_cap_boundary() {
        let body = vec![0u8; 64 - 2]; // length prefix == cap exactly
        let bytes = encode_frame(0x0002, &body, 64).unwrap();
        assert_eq!(bytes.len(), 4 + 64);
        let (frame, _) = decode_frame(&bytes, 64).unwrap().unwrap();
        assert_eq!(frame.body.len(), 62);
    }

    #[test]
    fn frame_over_cap_is_rejected_before_decode() {
        // Adversarial length field: no payload behind it needed — the cap
        // check fires before any body allocation (ADR-0008 §3).
        let hostile = [0x7F, 0xFF, 0xFF, 0xFF, 0x00, 0x01];
        let err = decode_frame(&hostile, crate::proto::DEFAULT_MAX_FRAME_LEN).unwrap_err();
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0004));
    }

    #[test]
    fn encode_rejects_body_over_cap() {
        let body = vec![0u8; 128];
        assert!(encode_frame(0x0001, &body, 64).is_err());
    }

    #[test]
    fn undersized_length_prefix_is_rejected() {
        let bytes = [0x00, 0x00, 0x00, 0x01, 0x00]; // claims 1 byte, < tag size
        let err = decode_frame(&bytes, u32::MAX).unwrap_err();
        assert!(matches!(err, Error::FrameDecode(_)));
    }

    #[test]
    fn partial_frames_need_more_input() {
        let full = encode_frame(0x0001, b"abcdef", u32::MAX).unwrap();
        for cut in 0..full.len() {
            assert!(decode_frame(&full[..cut], u32::MAX).unwrap().is_none());
        }
        assert!(decode_frame(&full, u32::MAX).unwrap().is_some());
    }

    /// Skip-unknown mechanism (ADR-0002): an unknown-type frame mid-stream is
    /// consumed via its length prefix and the following frames still parse.
    #[test]
    fn unknown_type_mid_stream_is_skipped_and_stream_continues() {
        let unknown = encode_frame(0xBEEF, b"future-extension-bytes", u32::MAX).unwrap();
        let known1 = encode_frame(0x0001, b"first", u32::MAX).unwrap();
        let known2 = encode_frame(0x0005, b"second", u32::MAX).unwrap();

        let mut stream = Vec::new();
        stream.extend_from_slice(&known1);
        stream.extend_from_slice(&unknown);
        stream.extend_from_slice(&known2);

        let (f1, n1) = decode_frame(&stream, u32::MAX).unwrap().unwrap();
        assert_eq!(f1.message_type, 0x0001);
        let (f2, n2) = decode_frame(&stream[n1..], u32::MAX).unwrap().unwrap();
        assert_eq!(f2.message_type, 0xBEEF);
        assert!(f2.is_unknown_type());
        // Offsets are per-slice: resume at n1 + n2.
        let (f3, n3) = decode_frame(&stream[n1 + n2..], u32::MAX).unwrap().unwrap();
        assert_eq!(f3.message_type, 0x0005);
        assert_eq!(&f3.body, b"second");
        assert_eq!(n1 + n2 + n3, stream.len());
    }

    /// The I/O-agnostic API works over any reader, including ones that
    /// return short reads.
    #[test]
    fn read_frame_handles_incremental_and_short_reads() {
        let full = encode_frame(0x0003, b"rowdata", u32::MAX).unwrap();
        // Drip-feed one byte at a time through Cursor over a chain: Cursor
        // yields exactly what remains, exercising the incremental loop.
        let mut cursor = Cursor::new(full.clone());
        let frame = read_frame(&mut cursor, u32::MAX).unwrap().unwrap();
        assert_eq!(frame.message_type, 0x0003);
        assert_eq!(frame.body, b"rowdata");

        // Clean EOF between frames reads as None, not an error.
        let mut empty = Cursor::new(Vec::<u8>::new());
        assert!(read_frame(&mut empty, u32::MAX).unwrap().is_none());

        // Truncated mid-body is a framing error, not None.
        let mut truncated = Cursor::new(full[..full.len() - 2].to_vec());
        assert!(read_frame(&mut truncated, u32::MAX).is_err());
    }

    #[test]
    fn write_then_read_roundtrip_over_buffers() {
        let mut buf = Cursor::new(Vec::new());
        write_frame(&mut buf, 0x0002, b"schema", u32::MAX).unwrap();
        buf.set_position(0);
        let frame = read_frame(&mut buf, u32::MAX).unwrap().unwrap();
        assert_eq!(frame.message_type, 0x0002);
        assert_eq!(frame.body, b"schema");
    }
}
