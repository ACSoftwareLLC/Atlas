//! Versioned handshake per ADR-0002.
//!
//! On connect the client sends exactly 12 bytes:
//! `magic "ATLP" | min-proto-version u16 | max-proto-version u16 |
//! capability bitset u32` (all big-endian). The server replies with the
//! highest mutually supported version and its own capability bitset
//! (`negotiated-version u16 | capabilities u32`, 6 bytes), or — when no
//! version overlaps — a clean `unsupported-version` error frame carrying the
//! versions it does support, then closes (ADR-0002; error shape per ADR-0008).

use crate::proto::MAGIC;
use crate::{Error, Result};

/// Wire size of the client handshake preamble: magic + min + max + caps.
pub const HANDSHAKE_REQUEST_LEN: usize = 12;

/// Wire size of an accepted handshake reply: negotiated version + caps.
pub const HANDSHAKE_REPLY_LEN: usize = 6;

/// The client half of the versioned handshake (milestone 2.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeRequest {
    /// Minimum protocol version the client can speak.
    pub min_version: u16,
    /// Maximum protocol version the client can speak.
    pub max_version: u16,
    /// Capability bitset per ADR-0002 §Decision (auth bit reserved for
    /// milestone 6.1 per ADR-0008 §5; compression bit reserved, unused in v1).
    pub capabilities: u32,
}

impl HandshakeRequest {
    /// A request speaking exactly one protocol version with no capabilities.
    pub fn exact(version: u16) -> Self {
        Self {
            min_version: version,
            max_version: version,
            capabilities: 0,
        }
    }
}

/// The server's handshake verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeResponse {
    /// Versions overlap; the server selected `version` (highest mutual).
    Accepted {
        /// Negotiated protocol version.
        version: u16,
        /// Server capability bitset.
        capabilities: u32,
    },
    /// No mutually supported version; carries the range the server *does*
    /// support so the client can report or retry meaningfully.
    UnsupportedVersion {
        /// Minimum version the server supports.
        min_version: u16,
        /// Maximum version the server supports.
        max_version: u16,
    },
}

impl HandshakeResponse {
    /// The negotiated version if the handshake succeeded.
    pub fn negotiated_version(&self) -> Option<u16> {
        match self {
            Self::Accepted { version, .. } => Some(*version),
            Self::UnsupportedVersion { .. } => None,
        }
    }
}

/// Encode a client handshake request into its exact 12-byte wire form.
pub fn encode_handshake_request(req: &HandshakeRequest) -> [u8; HANDSHAKE_REQUEST_LEN] {
    let mut out = [0u8; HANDSHAKE_REQUEST_LEN];
    out[0..4].copy_from_slice(&MAGIC);
    out[4..6].copy_from_slice(&req.min_version.to_be_bytes());
    out[6..8].copy_from_slice(&req.max_version.to_be_bytes());
    out[8..12].copy_from_slice(&req.capabilities.to_be_bytes());
    out
}

/// Decode a client handshake request from its 12-byte wire form.
pub fn decode_handshake_request(bytes: &[u8]) -> Result<HandshakeRequest> {
    if bytes.len() != HANDSHAKE_REQUEST_LEN {
        return Err(Error::Handshake(format!(
            "handshake request must be {HANDSHAKE_REQUEST_LEN} bytes, got {}",
            bytes.len()
        )));
    }
    if bytes[0..4] != MAGIC {
        return Err(Error::Handshake("bad magic, expected ATLP".to_string()));
    }
    let req = HandshakeRequest {
        min_version: u16::from_be_bytes([bytes[4], bytes[5]]),
        max_version: u16::from_be_bytes([bytes[6], bytes[7]]),
        capabilities: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
    };
    if req.min_version > req.max_version {
        return Err(Error::Handshake(format!(
            "min_version {} > max_version {}",
            req.min_version, req.max_version
        )));
    }
    Ok(req)
}

/// Encode an accepted handshake reply: `negotiated-version u16 | caps u32`.
///
/// A rejection travels as a standard [`crate::proto::frame`] ErrorResponse
/// frame instead (see [`crate::session`]); the two reply shapes are
/// distinguishable by their leading length prefix.
pub fn encode_handshake_reply(response: &HandshakeResponse) -> Result<[u8; HANDSHAKE_REPLY_LEN]> {
    let HandshakeResponse::Accepted {
        version,
        capabilities,
    } = response
    else {
        return Err(Error::Handshake(
            "unsupported-version replies travel as error frames, not raw replies".to_string(),
        ));
    };
    let mut out = [0u8; HANDSHAKE_REPLY_LEN];
    out[0..2].copy_from_slice(&version.to_be_bytes());
    out[2..6].copy_from_slice(&capabilities.to_be_bytes());
    Ok(out)
}

/// Negotiate the highest mutually supported protocol version (ADR-0002).
///
/// `server_min..=server_max` is this build's supported range; v1 speaks
/// exactly `VERSION_V1..=VERSION_V1`.
pub fn negotiate_version(
    client: &HandshakeRequest,
    server_min: u16,
    server_max: u16,
) -> Result<HandshakeResponse> {
    if server_min > server_max {
        return Err(Error::Handshake(format!(
            "server version range {server_min}..={server_max} is inverted"
        )));
    }
    let overlap_min = client.min_version.max(server_min);
    let overlap_max = client.max_version.min(server_max);
    if overlap_min > overlap_max {
        return Ok(HandshakeResponse::UnsupportedVersion {
            min_version: server_min,
            max_version: server_max,
        });
    }
    Ok(HandshakeResponse::Accepted {
        version: overlap_max,
        capabilities: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden bytes for the client preamble:
    /// `ATLP | min=1 | max=3 | caps=0xAABBCCDD`.
    #[test]
    fn golden_handshake_request_bytes() {
        let req = HandshakeRequest {
            min_version: 1,
            max_version: 3,
            capabilities: 0xAABB_CCDD,
        };
        assert_eq!(
            encode_handshake_request(&req),
            [
                b'A', b'T', b'L', b'P', //
                0x00, 0x01, // min
                0x00, 0x03, // max
                0xAA, 0xBB, 0xCC, 0xDD, // caps
            ]
        );
    }

    #[test]
    fn handshake_request_roundtrip() {
        let req = HandshakeRequest {
            min_version: 1,
            max_version: 9,
            capabilities: 0x01020304,
        };
        let decoded = decode_handshake_request(&encode_handshake_request(&req)).unwrap();
        assert_eq!(decoded, req);
    }

    #[test]
    fn bad_magic_is_rejected() {
        let mut bytes = encode_handshake_request(&HandshakeRequest::exact(1));
        bytes[0] = b'X';
        let err = decode_handshake_request(&bytes).unwrap_err();
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0005));
    }

    #[test]
    fn wrong_length_and_inverted_range_are_rejected() {
        assert!(decode_handshake_request(&[0u8; 11]).is_err());
        let mut bytes = encode_handshake_request(&HandshakeRequest::exact(1));
        bytes[4..6].copy_from_slice(&5u16.to_be_bytes()); // min=5
        bytes[6..8].copy_from_slice(&2u16.to_be_bytes()); // max=2
        assert!(decode_handshake_request(&bytes).is_err());
    }

    /// Overlapping ranges negotiate the highest mutual version (client newer
    /// than server and vice versa).
    #[test]
    fn negotiation_picks_highest_mutual_from_both_sides() {
        let client_newer = HandshakeRequest {
            min_version: 1,
            max_version: 7,
            capabilities: 0,
        };
        let resp = negotiate_version(&client_newer, 1, 3).unwrap();
        assert_eq!(resp.negotiated_version(), Some(3));

        let client_older = HandshakeRequest {
            min_version: 2,
            max_version: 2,
            capabilities: 0,
        };
        let resp = negotiate_version(&client_older, 2, 5).unwrap();
        assert_eq!(resp.negotiated_version(), Some(2));
    }

    /// Client entirely above the server range: refused with the supported
    /// range reported back (the wire precondition for the mismatch test).
    #[test]
    fn negotiation_refuses_disjoint_higher_client() {
        let client = HandshakeRequest {
            min_version: 5,
            max_version: 6,
            capabilities: 0,
        };
        let resp = negotiate_version(&client, 1, 1).unwrap();
        assert_eq!(
            resp,
            HandshakeResponse::UnsupportedVersion {
                min_version: 1,
                max_version: 1
            }
        );
    }

    /// Client entirely below the server range is likewise refused.
    #[test]
    fn negotiation_refuses_disjoint_lower_client() {
        let client = HandshakeRequest {
            min_version: 0,
            max_version: 0,
            capabilities: 0,
        };
        let resp = negotiate_version(&client, 1, 2).unwrap();
        assert!(matches!(resp, HandshakeResponse::UnsupportedVersion { .. }));
    }

    /// Golden bytes for an accepted reply: version 1, no capabilities.
    #[test]
    fn golden_accepted_reply_bytes() {
        let reply = encode_handshake_reply(&HandshakeResponse::Accepted {
            version: 1,
            capabilities: 0,
        })
        .unwrap();
        assert_eq!(reply, [0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn unsupported_version_has_no_raw_reply_form() {
        let resp = HandshakeResponse::UnsupportedVersion {
            min_version: 1,
            max_version: 1,
        };
        assert!(encode_handshake_reply(&resp).is_err());
        assert_eq!(resp.negotiated_version(), None);
    }
}
