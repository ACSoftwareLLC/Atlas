//! `Value` ↔ rusqlite conversion for the SQLite backend.
//!
//! Both directions are total: C1 [`Value`] and rusqlite's
//! [`types::Value`](rusqlite::types::Value) cover the same five storage
//! classes, so no conversion can fail (any semantic coercion — affinity on
//! insert, comparison ordering in predicates — is SQLite's own, keeping the
//! embedded engine the oracle per ADR-0001).
//!
//! Milestone: 2.5.

use crate::value::Value;

use rusqlite::types::Value as SqliteValue;

/// Converts a C1 [`Value`] to a bindable rusqlite value.
pub fn to_rusqlite(value: &Value) -> SqliteValue {
    match value {
        Value::Null => SqliteValue::Null,
        Value::Integer(v) => SqliteValue::Integer(*v),
        Value::Real(v) => SqliteValue::Real(*v),
        Value::Text(s) => SqliteValue::Text(s.clone()),
        Value::Blob(b) => SqliteValue::Blob(b.clone()),
    }
}

/// Converts a fetched rusqlite value back into the C1 vocabulary.
pub fn from_rusqlite(value: SqliteValue) -> Value {
    match value {
        SqliteValue::Null => Value::Null,
        SqliteValue::Integer(v) => Value::Integer(v),
        SqliteValue::Real(v) => Value::Real(v),
        SqliteValue::Text(s) => Value::Text(s),
        SqliteValue::Blob(b) => Value::Blob(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_all_storage_classes() {
        let values = vec![
            Value::Null,
            Value::Integer(-42),
            Value::Real(3.5),
            Value::Text("héllo".to_owned()),
            Value::Blob(vec![0x00, 0xff]),
        ];
        for v in values {
            assert_eq!(from_rusqlite(to_rusqlite(&v)), v);
        }
    }
}
