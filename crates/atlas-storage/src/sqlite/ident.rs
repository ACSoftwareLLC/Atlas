//! Name validation, storage name-encoding, and SQLite identifier quoting
//! for the engine backend.
//!
//! The storage layout maps logical names to filesystem paths
//! `<data_dir>/<database>/<table>/<partition>.sqlite` (ADR-0001/0005).
//! Path safety comes from **percent-encoding** (batch B13.5, the B13
//! ruling's Option A), not a charset whitelist: logical database/table/
//! column names may be any printable non-empty UTF-8 without `/`, `\`,
//! NUL, or other control characters, and [`encode_name`] renders them as
//! directory components in which every byte outside `[A-Za-z0-9_-]`
//! becomes `%XX` (uppercase hex) and `%` itself becomes `%25`. Names over
//! the legacy ASCII charset encode to themselves byte-for-byte, so data
//! directories written before B13.5 keep working with zero migration.
//!
//! Discovery inverts the encoding: a directory component belongs to this
//! engine iff [`decode_name`] accepts it — strict `%XX` escapes whose
//! decode round-trips through [`encode_name`]. Anything else (foreign
//! directories, non-canonical escapes such as `%61bc`) yields `None` and
//! is skipped, exactly as charset mismatches were before B13.5.
//!
//! This is a storage-layer constraint, not the general SQL identifier
//! policy (the SQL layer's concern): it exists to make path traversal
//! structurally impossible while quoted identifiers like
//! `CREATE TABLE "my table"` work end-to-end. Column names get the same
//! policy so one spelling of "name" applies everywhere.
//!
//! Milestone: 2.5; percent-encoding per batch B13.5.

use crate::Result;
use crate::error::Error;

use std::fmt::Write as _;
use std::path::Path;

/// Longest *encoded* directory component an engine name may produce
/// (bytes). Common filesystems cap components at 255 bytes; 200 leaves
/// headroom. Because encoding only grows a name (1 plain byte stays 1,
/// any other byte becomes 3), this also bounds the raw name — a name
/// longer than 200 bytes is necessarily rejected here.
pub(crate) const MAX_ENCODED_NAME_BYTES: usize = 200;

/// A byte [`encode_name`] passes through unescaped (the pre-B13.5
/// storage charset).
fn is_plain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Exact length of `name`'s encoded form, without building it.
fn encoded_len(name: &str) -> usize {
    name.bytes()
        .map(|b| if is_plain_byte(b) { 1 } else { 3 })
        .sum()
}

/// Validates a logical name (database, table, or column) for the storage
/// layout: non-empty, printable UTF-8 without path separators or control
/// characters, not `.`/`..`/absolute, and its encoded directory component
/// within [`MAX_ENCODED_NAME_BYTES`].
///
/// Path safety itself is guaranteed by the encoder (every byte outside
/// `[A-Za-z0-9_-]` escapes), so the explicit rejections below are defense
/// in depth: a request naming `..`, `/etc`, or `a/b` is malformed, not a
/// name to store.
pub fn validate_logical_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::InvalidName("empty name".into()));
    }
    if name.starts_with('/') || name == "." || name == ".." {
        return Err(Error::InvalidName(format!("{name:?}: path-like name")));
    }
    if name
        .chars()
        .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        return Err(Error::InvalidName(format!(
            "{name:?}: control characters and path separators are not allowed"
        )));
    }
    let len = encoded_len(name);
    if len > MAX_ENCODED_NAME_BYTES {
        return Err(Error::InvalidName(format!(
            "{name:?}: encodes to {len} bytes (cap {MAX_ENCODED_NAME_BYTES})"
        )));
    }
    Ok(())
}

/// Percent-encodes a logical name into a directory-component-safe form:
/// bytes outside `[A-Za-z0-9_-]` become `%XX` (uppercase hex), so ` `
/// → `%20`, `%` → `%25`, `"` → `%22`. Names over the legacy ASCII charset
/// map to themselves byte-for-byte (zero-migration invariant, B13.5).
///
/// Only names [`validate_logical_name`] accepts can be encoded; every
/// other input is a clean [`Error::InvalidName`]. This is the shared
/// layout seam: discovery (engine + server reconcile) and the catalog's
/// name policy all go through it so one spelling of "name" applies
/// everywhere (B13.5; re-exported at [`crate::sqlite`]).
pub fn encode_name(name: &str) -> Result<String> {
    validate_logical_name(name)?;
    let mut out = String::with_capacity(encoded_len(name));
    for &b in name.as_bytes() {
        if is_plain_byte(b) {
            out.push(b as char);
        } else {
            // Uppercase hex per the Option A ruling; `{b:02X}` on a u8.
            let _ = write!(out, "%{b:02X}");
        }
    }
    Ok(out)
}

/// Decodes a directory component back to its logical name, returning
/// `None` for anything this engine did not write:
///
/// - malformed escapes (a `%` not followed by two hex digits),
/// - bytes that do not decode to UTF-8,
/// - decodes that are not valid logical names (e.g. `a%2Fb` → `a/b`),
/// - non-canonical encodings (`%61bc` decodes to `abc`, which would
///   re-encode to `abc` ≠ input).
///
/// `None` means "foreign directory": discovery skips it, as charset
/// mismatches were skipped before B13.5. Shared seam with the server's
/// startup reconciliation (re-exported at [`crate::sqlite`]).
pub fn decode_name(dir: &str) -> Option<String> {
    let raw = dir.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = raw.get(i + 1..i + 3)?;
            let hi = (hex[0] as char).to_digit(16)?;
            let lo = (hex[1] as char).to_digit(16)?;
            bytes.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    let name = String::from_utf8(bytes).ok()?;
    if validate_logical_name(&name).is_err() {
        return None;
    }
    // Canonical round-trip: only components `encode_name` could have
    // produced are ours.
    match encode_name(&name) {
        Ok(enc) if enc == dir => Some(name),
        _ => None,
    }
}

/// True if the column name collides with one of SQLite's rowid aliases
/// (`rowid`, `oid`, `_rowid_`, any case). Such columns would shadow the
/// rowid that keyset-paginated scans order by.
pub fn is_rowid_alias(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "rowid" | "oid" | "_rowid_"
    )
}

/// Quotes an identifier for SQLite dialect: double quotes with internal
/// doubling (`"x"` → `"x"`, `a"b` → `"a""b"`).
pub fn quote_ident(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('"');
    for c in name.chars() {
        if c == '"' {
            out.push('"');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Renders an absolute filesystem path as a `file:` URI filename suitable
/// for ATTACH with `?mode=ro` appended by callers.
///
/// Percent-encodes the URI-hostile characters Atlas can encounter in local
/// paths (`%`, `?`, `#`) per RFC 8089 so they cannot truncate or redirect
/// the URI. Other bytes are passed through as-is (SQLite treats non-URL
/// characters literally in file: URIs).
pub fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::with_capacity(text.len() + 5);
    out.push_str("file:");
    for c in text.chars() {
        match c {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3F"),
            '#' => out.push_str("%23"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_name_policy_allows_printable_and_rejects_path_shapes() {
        // Legacy charset still valid, quoted-identifier spellings now too.
        assert!(validate_logical_name("metrics").is_ok());
        assert!(validate_logical_name("t-1_x").is_ok());
        assert!(validate_logical_name("my table").is_ok());
        assert!(validate_logical_name("order").is_ok());
        assert!(validate_logical_name("it's").is_ok());
        assert!(validate_logical_name("he said \"hi\"").is_ok());
        // Non-ASCII is printable UTF-8: allowed since B13.5 (encoded on
        // disk rather than rejected).
        assert!(validate_logical_name("café").is_ok());
        assert!(validate_logical_name("データ").is_ok());
        // Malformed/path-shaped names stay rejected (defense in depth:
        // the encoder would escape them, but naming them is malformed).
        assert!(validate_logical_name("").is_err());
        assert!(validate_logical_name(".").is_err());
        assert!(validate_logical_name("..").is_err());
        assert!(validate_logical_name("a/b").is_err());
        assert!(validate_logical_name("a\\b").is_err());
        assert!(validate_logical_name("/abs").is_err());
        assert!(validate_logical_name("a\u{0}b").is_err());
        assert!(validate_logical_name("a\nb").is_err());
        assert!(validate_logical_name("a\u{7f}").is_err());
    }

    /// The encoded-component cap (~200 bytes per the ruling) bounds the
    /// raw name too, because encoding only grows.
    #[test]
    fn encoded_length_cap_rejects_oversized_names() {
        // 66 spaces → 198 encoded bytes: fine.
        assert!(validate_logical_name(&" ".repeat(66)).is_ok());
        // 67 spaces → 201 encoded bytes: over the cap.
        assert!(validate_logical_name(&" ".repeat(67)).is_err());
        // Plain bytes are never grown: 200 of them fit exactly.
        assert!(validate_logical_name(&"a".repeat(200)).is_ok());
        assert!(validate_logical_name(&"a".repeat(201)).is_err());
    }

    #[test]
    fn encode_escapes_to_uppercase_hex_and_keeps_legacy_identity() {
        assert_eq!(encode_name("metrics").unwrap(), "metrics");
        assert_eq!(encode_name("t-1_x").unwrap(), "t-1_x");
        assert_eq!(encode_name("my table").unwrap(), "my%20table");
        assert_eq!(encode_name("a%b").unwrap(), "a%25b");
        assert_eq!(encode_name("it's").unwrap(), "it%27s");
        assert_eq!(
            encode_name("he said \"hi\"").unwrap(),
            "he%20said%20%22hi%22"
        );
        assert_eq!(encode_name("café").unwrap(), "caf%C3%A9");
        // A name that is itself a valid escape sequence must not collide
        // with the name it decodes to.
        assert_eq!(encode_name("a%25b").unwrap(), "a%2525b");
        assert_ne!(encode_name("a%b").unwrap(), encode_name("a%25b").unwrap());
    }

    #[test]
    fn decode_is_strict_and_round_trips_only_canonical_components() {
        // Round-trips.
        assert_eq!(decode_name("metrics"), Some("metrics".into()));
        assert_eq!(decode_name("my%20table"), Some("my table".into()));
        assert_eq!(decode_name("caf%C3%A9"), Some("café".into()));
        assert_eq!(decode_name("a%2525b"), Some("a%25b".into()));
        // Malformed escapes → foreign.
        assert_eq!(decode_name("a%2"), None);
        assert_eq!(decode_name("a%zz"), None);
        assert_eq!(decode_name("%"), None);
        // Valid escape, invalid logical name (separator) → foreign.
        assert_eq!(decode_name("a%2Fb"), None);
        assert_eq!(decode_name("..%2Fetc"), None);
        // Non-canonical encodings (lowercase hex, escapable plain bytes)
        // are not components the encoder produces → foreign.
        assert_eq!(decode_name("%61bc"), None);
        assert_eq!(decode_name("a%2fb"), None);
        assert_eq!(decode_name("not a db"), None);
        // A literal dot directory is not canonical either: `.` escapes
        // (`junk.dir` → `junk%2Edir`), so the raw spelling fails the
        // round-trip and reads as foreign.
        assert_eq!(decode_name("junk.dir"), None);
        assert_eq!(decode_name(""), None);
    }

    #[test]
    fn rowid_alias_detection_is_case_insensitive() {
        assert!(is_rowid_alias("rowid"));
        assert!(is_rowid_alias("ROWID"));
        assert!(is_rowid_alias("_Rowid_"));
        assert!(is_rowid_alias("oid"));
        assert!(!is_rowid_alias("row_id"));
        assert!(!is_rowid_alias("android"));
    }

    #[test]
    fn quoting_doubles_embedded_quotes() {
        assert_eq!(quote_ident("t"), "\"t\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_ident("my table"), "\"my table\"");
    }

    #[test]
    fn file_uri_percent_encodes_hostile_bytes() {
        assert_eq!(
            file_uri(Path::new("/tmp/x/p000.sqlite")),
            "file:/tmp/x/p000.sqlite"
        );
        assert_eq!(
            file_uri(Path::new("/tmp/a?b#c%p000.sqlite")),
            "file:/tmp/a%3Fb%23c%25p000.sqlite"
        );
    }
}
