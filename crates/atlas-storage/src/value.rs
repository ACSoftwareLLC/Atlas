//! SQLite storage-class vocabulary for Atlas.
//!
//! This module pins **contract C1** in code (see `docs/BATCHES.md`), shared
//! across crates: `Value` is the typed vocabulary used by predicate pushdown
//! and execution, never a SQL AST (per ADR-0006). Affinity coercions follow
//! SQLite's documented rules (<https://sqlite.org/datatype3.html>), and are
//! intended to be differential-tested against a live SQLite oracle in a later
//! batch.
//!
//! Milestone: 2.1.

use core::fmt;

/// SQLite's five storage classes.
///
/// Matches SQLite's `typeof()` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageClass {
    /// NULL storage class.
    Null,
    /// INTEGER storage class.
    Integer,
    /// REAL storage class.
    Real,
    /// TEXT storage class.
    Text,
    /// BLOB storage class.
    Blob,
}

impl fmt::Display for StorageClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageClass::Null => f.write_str("NULL"),
            StorageClass::Integer => f.write_str("INTEGER"),
            StorageClass::Real => f.write_str("REAL"),
            StorageClass::Text => f.write_str("TEXT"),
            StorageClass::Blob => f.write_str("BLOB"),
        }
    }
}

/// A SQLite value in one of the five storage classes.
///
/// Marked `#[non_exhaustive]` to preserve cross-crate evolution headroom.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    /// NULL.
    Null,
    /// INTEGER.
    Integer(i64),
    /// REAL.
    Real(f64),
    /// TEXT.
    Text(String),
    /// BLOB.
    Blob(Vec<u8>),
}

impl Value {
    /// Returns this value's storage class.
    pub fn storage_class(&self) -> StorageClass {
        match self {
            Value::Null => StorageClass::Null,
            Value::Integer(_) => StorageClass::Integer,
            Value::Real(_) => StorageClass::Real,
            Value::Text(_) => StorageClass::Text,
            Value::Blob(_) => StorageClass::Blob,
        }
    }

    /// Returns true if this value is NULL.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // NOTE(display): render NULL as "NULL" for readability in logs and
            // diagnostics. (SQLite's printf rules can render NULL as empty in
            // some contexts, but this type's `Display` is not SQL formatting.)
            Value::Null => f.write_str("NULL"),
            Value::Integer(v) => write!(f, "{v}"),
            // NOTE(real-render): we render REAL using Rust's default Display
            // (`{}`), which is a shortest-round-trip decimal representation.
            Value::Real(v) => write!(f, "{v}"),
            Value::Text(s) => f.write_str(s),
            Value::Blob(b) => {
                f.write_str("x'")?;
                for byte in b {
                    write!(f, "{:02x}", byte)?;
                }
                f.write_str("'")
            }
        }
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Value::Integer(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Value::Real(value)
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::Text(value)
    }
}

impl From<Vec<u8>> for Value {
    fn from(value: Vec<u8>) -> Self {
        Value::Blob(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::Text(value.to_owned())
    }
}

/// SQLite column affinity.
///
/// See <https://sqlite.org/datatype3.html#affinity_name_examples>.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Affinity {
    /// TEXT affinity.
    Text,
    /// INTEGER affinity.
    Integer,
    /// REAL affinity.
    Real,
    /// NUMERIC affinity.
    Numeric,
    /// BLOB affinity.
    Blob,
}

impl Affinity {
    /// Computes affinity from a declared type string, per SQLite's table.
    ///
    /// Rules (case-insensitive substring match, first match wins):
    ///
    /// 1. If the declared type contains "INT" → INTEGER.
    /// 2. Else if it contains "CHAR", "CLOB", or "TEXT" → TEXT.
    /// 3. Else if it contains "BLOB" or the type is empty → BLOB.
    /// 4. Else if it contains "REAL", "FLOA", or "DOUB" → REAL.
    /// 5. Else → NUMERIC.
    pub fn from_decltype(decl: &str) -> Self {
        let t = decl.trim();
        if t.is_empty() {
            return Affinity::Blob;
        }
        let upper = t.to_ascii_uppercase();
        if upper.contains("INT") {
            return Affinity::Integer;
        }
        if upper.contains("CHAR") || upper.contains("CLOB") || upper.contains("TEXT") {
            return Affinity::Text;
        }
        if upper.contains("BLOB") {
            return Affinity::Blob;
        }
        if upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB") {
            return Affinity::Real;
        }
        Affinity::Numeric
    }

    /// Applies this affinity to a value, performing SQLite-style coercions.
    ///
    /// This follows the datatype3.html algorithms at a contract level; any
    /// subtle mismatches are expected to be caught by later oracle testing.
    pub fn apply(&self, value: Value) -> Value {
        match self {
            Affinity::Text => apply_text_affinity(value),
            Affinity::Numeric => apply_numeric_affinity(value),
            Affinity::Integer => apply_integer_affinity(value),
            Affinity::Real => apply_real_affinity(value),
            Affinity::Blob => value,
        }
    }
}

fn apply_text_affinity(value: Value) -> Value {
    match value {
        Value::Null => Value::Null,
        Value::Text(_) => value,
        Value::Integer(v) => Value::Text(v.to_string()),
        Value::Real(v) => Value::Text(v.to_string()),
        // NOTE(affinity): SQLite does not convert BLOB to TEXT for affinity.
        Value::Blob(_) => value,
    }
}

fn apply_numeric_affinity(value: Value) -> Value {
    match value {
        Value::Null | Value::Integer(_) | Value::Real(_) | Value::Blob(_) => value,
        Value::Text(s) => text_to_numeric(&s).unwrap_or(Value::Text(s)),
    }
}

fn apply_integer_affinity(value: Value) -> Value {
    match value {
        Value::Null | Value::Integer(_) | Value::Blob(_) => value,
        Value::Real(r) => {
            if let Some(i) = real_to_integer_if_exact(r) {
                Value::Integer(i)
            } else {
                Value::Real(r)
            }
        }
        Value::Text(s) => match text_to_numeric(&s) {
            Some(Value::Integer(i)) => Value::Integer(i),
            Some(Value::Real(r)) => {
                if let Some(i) = real_to_integer_if_exact(r) {
                    Value::Integer(i)
                } else {
                    Value::Real(r)
                }
            }
            Some(other) => other,
            None => Value::Text(s),
        },
    }
}

fn apply_real_affinity(value: Value) -> Value {
    match value {
        Value::Null | Value::Real(_) | Value::Blob(_) => value,
        Value::Integer(i) => Value::Real(i as f64),
        Value::Text(s) => match text_to_numeric(&s) {
            Some(Value::Integer(i)) => Value::Real(i as f64),
            Some(Value::Real(r)) => Value::Real(r),
            Some(other) => other,
            None => Value::Text(s),
        },
    }
}

fn real_to_integer_if_exact(r: f64) -> Option<i64> {
    if !r.is_finite() {
        return None;
    }
    let i = r as i64;
    if (i as f64) == r { Some(i) } else { None }
}

fn text_to_numeric(s: &str) -> Option<Value> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }

    // SQLite accepts leading/trailing whitespace; it also supports exponent
    // notation. Rust's parsers cover both for f64.
    //
    // NOTE(affinity): SQLite's numeric parser has some corner-case behaviors
    // (hex integers, NaN/inf tokens, overflows) that are not documented in
    // datatype3.html. We intentionally follow the documented rules here and
    // leave exact acceptance to later oracle tests.

    if let Ok(i) = trimmed.parse::<i64>() {
        // Ensure the parse consumed the full trimmed string; Rust already does.
        return Some(Value::Integer(i));
    }

    if let Ok(r) = trimmed.parse::<f64>() {
        // NOTE(affinity): Do not collapse an exactly-integer REAL (e.g. "123.0")
        // to INTEGER here. SQLite's column-affinity parsing preserves REAL
        // storage class; only CAST-expression semantics may collapse REAL→INTEGER,
        // and that behavior is deferred to B3's differential oracle.
        return Some(Value::Real(r));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affinity_from_decltype_buckets() {
        // Per https://sqlite.org/datatype3.html#affinity_name_examples.
        assert_eq!(Affinity::from_decltype("INT"), Affinity::Integer);
        assert_eq!(Affinity::from_decltype("BIGINT"), Affinity::Integer);
        assert_eq!(
            Affinity::from_decltype("UNSIGNED BIG INT"),
            Affinity::Integer
        );
        assert_eq!(Affinity::from_decltype("INT2"), Affinity::Integer);

        assert_eq!(Affinity::from_decltype("CHARACTER(20)"), Affinity::Text);
        assert_eq!(Affinity::from_decltype("VARCHAR(255)"), Affinity::Text);
        assert_eq!(
            Affinity::from_decltype("VARYING CHARACTER(255)"),
            Affinity::Text
        );
        assert_eq!(Affinity::from_decltype("NCHAR(55)"), Affinity::Text);
        assert_eq!(
            Affinity::from_decltype("NATIVE CHARACTER(70)"),
            Affinity::Text
        );
        assert_eq!(Affinity::from_decltype("NVARCHAR(100)"), Affinity::Text);
        assert_eq!(Affinity::from_decltype("TEXT"), Affinity::Text);
        assert_eq!(Affinity::from_decltype("CLOB"), Affinity::Text);

        assert_eq!(Affinity::from_decltype("BLOB"), Affinity::Blob);
        assert_eq!(Affinity::from_decltype(""), Affinity::Blob);
        assert_eq!(Affinity::from_decltype("  "), Affinity::Blob);

        assert_eq!(Affinity::from_decltype("REAL"), Affinity::Real);
        assert_eq!(Affinity::from_decltype("DOUBLE"), Affinity::Real);
        assert_eq!(Affinity::from_decltype("DOUBLE PRECISION"), Affinity::Real);
        assert_eq!(Affinity::from_decltype("FLOAT"), Affinity::Real);

        assert_eq!(Affinity::from_decltype("NUMERIC"), Affinity::Numeric);
        assert_eq!(Affinity::from_decltype("DECIMAL(10,5)"), Affinity::Numeric);
        assert_eq!(Affinity::from_decltype("BOOLEAN"), Affinity::Numeric);
        assert_eq!(Affinity::from_decltype("DATE"), Affinity::Numeric);
    }

    #[test]
    fn display_and_storage_class_sanity() {
        let v = Value::Null;
        assert_eq!(v.storage_class(), StorageClass::Null);
        assert_eq!(v.to_string(), "NULL");

        let v = Value::Integer(42);
        assert_eq!(v.storage_class(), StorageClass::Integer);
        assert_eq!(v.to_string(), "42");

        let v = Value::Real(3.5);
        assert_eq!(v.storage_class(), StorageClass::Real);

        let v = Value::Text("hi".to_owned());
        assert_eq!(v.storage_class(), StorageClass::Text);
        assert_eq!(v.to_string(), "hi");

        let v = Value::Blob(vec![0, 1, 254, 255]);
        assert_eq!(v.storage_class(), StorageClass::Blob);
        assert_eq!(v.to_string(), "x'0001feff'");
    }

    #[test]
    fn coercion_spot_tests_from_docs() {
        // Mirroring examples and narrative from datatype3.html.
        assert_eq!(
            Affinity::Integer.apply(Value::Text("123".into())),
            Value::Integer(123)
        );
        assert_eq!(
            Affinity::Numeric.apply(Value::Text("123".into())),
            Value::Integer(123)
        );

        assert_eq!(
            Affinity::Numeric.apply(Value::Text("123.0".into())),
            Value::Real(123.0)
        );

        assert_eq!(
            Affinity::Real.apply(Value::Text("123".into())),
            Value::Real(123.0)
        );

        assert_eq!(Affinity::Integer.apply(Value::Real(3.0)), Value::Integer(3));
        assert_eq!(Affinity::Integer.apply(Value::Real(3.5)), Value::Real(3.5));

        assert_eq!(
            Affinity::Text.apply(Value::Integer(99)),
            Value::Text("99".to_owned())
        );
    }
}
