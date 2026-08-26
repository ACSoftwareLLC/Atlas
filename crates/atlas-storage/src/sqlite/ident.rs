//! Name validation and SQLite identifier quoting for the engine backend.
//!
//! M2 storage layout maps logical names to filesystem paths
//! (`<data_dir>/<database>/<table>/<partition>.sqlite`), so database and
//! table names must be path-safe: `[A-Za-z0-9_-]+` only. This is a storage-
//! layer constraint, not the general SQL identifier policy (which is the
//! catalog's/SQL layer's concern); it exists to make path traversal
//! structurally impossible. Column names get the same charset so that one
//! spelling of "name" applies everywhere; SQL quoting below would otherwise
//! allow more.
//!
//! Milestone: 2.5.

use crate::Result;
use crate::error::Error;

use std::path::Path;

/// Validates a logical name (database, table, or column) for the M2
/// storage layout: non-empty, `[A-Za-z0-9_-]` only.
///
/// Rejects path traversal attempts (`..`, separators) structurally since
/// `.` and `/` are outside the charset.
pub fn validate_logical_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidName(format!(
            "{name:?}: expected non-empty [A-Za-z0-9_-]"
        )))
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
    fn logical_name_charset() {
        assert!(validate_logical_name("metrics").is_ok());
        assert!(validate_logical_name("t-1_x").is_ok());
        assert!(validate_logical_name("").is_err());
        assert!(validate_logical_name("..").is_err());
        assert!(validate_logical_name("a/b").is_err());
        assert!(validate_logical_name("a\\b").is_err());
        assert!(validate_logical_name("a b").is_err());
        // Non-ASCII rejected: layout names are ASCII-only in M2.
        assert!(validate_logical_name("café").is_err());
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
