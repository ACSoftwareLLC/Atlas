//! Read-only SQL-text passthrough per database (controller ruling for M2).
//!
//! One lazy connection per logical database: its main store is ephemeral
//! (`:memory:`), every table partition file is ATTACHed **read-only** via a
//! `file:<path>?mode=ro` URI under the private alias `_atlas_<table>`, and
//! a `TEMP VIEW <table>` over that alias makes unqualified names resolve —
//! so joins across attached tables work. Aliases carry the LOGICAL table
//! name (quoted per SQLite identifier rules); the attachment *path* is the
//! percent-encoded layout directory (B13.5), so quoted identifiers with
//! spaces/quotes resolve end-to-end. After building views the
//! connection is pinned with `PRAGMA query_only=ON`; combined with the
//! read-only attachments and unwritable temp views, writes through this
//! path cannot succeed: durable mutation flows exclusively through the
//! typed engine API ([ADR-0007](../../../docs/adr/0007-replication-determinism.md)
//! determinism + step 2.14 durability). Read-write passthrough lands in M3
//! routing ([ADR-0006](../../../docs/adr/0006-query-execution-boundary.md)).
//!
//! The handle is discarded wholesale when typed DDL mutates a database's
//! schema (`create_table`/`drop_table`), so the next query rebuilds
//! attachments/views from the current table set.
//!
//! Milestone: 2.5.

use crate::Result;
use crate::engine::{Column, QueryResult};
use crate::error::Error;
use crate::sqlite::convert::from_rusqlite;
use crate::sqlite::ident::{encode_name, file_uri, quote_ident};
use crate::value::Affinity;

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

/// A rebuilt-on-invalidation passthrough handle for one database.
pub(crate) struct SqlitePassthrough {
    conn: Box<Connection>,
}

/// Runs a PRAGMA statement tolerating both echo-row and no-row forms.
///
/// Some pragmas (`journal_mode=WAL`) return their resulting value as a row,
/// others return nothing; both are success here. Any other error surfaces
/// to the caller.
fn exec_pragma(conn: &Connection, text: &str) -> Result<()> {
    match conn.query_row(text, [], |_| Ok(())) {
        Ok(()) => Ok(()),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(()),
        Err(e) => Err(Error::OpenFailed(format!("{text}: {e}"))),
    }
}

impl SqlitePassthrough {
    /// Builds the handle: attaches every current partition file of
    /// `database` read-only and creates its temp view.
    ///
    /// `tables` are `(validated logical name, schema columns)` pairs for
    /// everything currently on disk; the caller re-invokes after
    /// invalidation to rebuild.
    pub(crate) fn build(
        data_dir: &Path,
        database: &str,
        tables: &[(String, Vec<Column>)],
    ) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            // URI handling must be on for `file:…?mode=ro` attachments.
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(":memory:", flags)
            .map_err(|e| Error::OpenFailed(format!("passthrough connection: {e}")))?;

        for (table, columns) in tables {
            let alias = format!("_atlas_{table}");
            let path = data_dir
                .join(encode_name(database)?)
                .join(encode_name(table)?)
                .join("p000.sqlite");
            // Read-only attachment: SQLite itself refuses any write to the
            // file through this alias.
            let uri = format!("{}?mode=ro", file_uri(&path));
            conn.prepare(&format!("ATTACH DATABASE ? AS {}", quote_ident(&alias)))
                .and_then(|mut stmt| stmt.execute([&uri]))
                .map_err(|e| Error::OpenFailed(format!("attach {path:?}: {e}")))?;
            // Unqualified names resolve through the temp schema first, so
            // plain `FROM <table>` (joins included) hits the attachment.
            // Two body rules:
            // - the alias reference must be DATABASE-QUALIFIED: SQLite
            //   resolves unqualified names inside view bodies against
            //   main/temp only, never other attached databases;
            // - `rowid` is projected explicitly under that name, since a
            //   bare `SELECT *` view would hide the rowid cursor entirely.
            //   (Only the `rowid` spelling is exposed; `_rowid_`/`oid`
            //   aliases stay hidden behind the view.)
            let col_list = columns
                .iter()
                .map(|c| quote_ident(&c.name))
                .collect::<Vec<_>>()
                .join(", ");
            let view_sql = format!(
                "CREATE TEMP VIEW {} (\"rowid\", {col_list}) \
                 AS SELECT rowid, {col_list} FROM {}.{}",
                quote_ident(table),
                quote_ident(&alias),
                quote_ident(table)
            );
            conn.execute_batch(&view_sql)
                .map_err(|e| Error::OpenFailed(format!("{view_sql}: {e}")))?;
        }

        exec_pragma(&conn, "PRAGMA query_only=ON")?;
        Ok(Self {
            conn: Box::new(conn),
        })
    }

    /// Prepares and runs one SQL statement; returns column metadata plus
    /// rows converted into C1 [`Value`]s.
    ///
    /// Exactly one statement per call (M2 contract — callers send single
    /// statements; trailing statements would be ignored by `prepare`).
    pub(crate) fn query(&self, sql: &str) -> Result<QueryResult> {
        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|e| Error::QueryFailed(format!("passthrough prepare: {e}")))?;

        let columns: Vec<Column> = stmt
            .columns()
            .iter()
            .map(|c| {
                let decl_type = c.decl_type().unwrap_or("").trim().to_owned();
                Column {
                    name: c.name().to_owned(),
                    affinity: Affinity::from_decltype(&decl_type),
                    decl_type,
                    // Expression results carry no constraint metadata;
                    // best-effort schema only.
                    not_null: false,
                    primary_key: false,
                    default_sql: None,
                }
            })
            .collect();

        let mut rows = stmt
            .query([])
            .map_err(|e| Error::QueryFailed(format!("passthrough execute: {e}")))?;
        let mut out: Vec<Vec<crate::value::Value>> = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|e| Error::QueryFailed(format!("passthrough fetch: {e}")))?
        {
            let mut vals = Vec::with_capacity(columns.len());
            for i in 0..columns.len() {
                let raw: rusqlite::types::Value = row
                    .get(i)
                    .map_err(|e| Error::ValueConversion(format!("column {i}: {e}")))?;
                vals.push(from_rusqlite(raw));
            }
            out.push(vals);
        }
        Ok(QueryResult { columns, rows: out })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, TableSchema};
    use crate::sqlite::SqliteEngine;
    use crate::value::Value;

    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Shorthand for an autoassigned-rowid input row.
    fn input_row(values: Vec<Value>) -> crate::engine::InputRow {
        crate::engine::InputRow {
            rowid: None,
            values,
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("atlas-pt-{tag}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&path).expect("temp dir");
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn col(name: &str, decl: &str) -> Column {
        Column {
            name: name.to_owned(),
            decl_type: decl.to_owned(),
            affinity: Affinity::from_decltype(decl),
            not_null: false,
            primary_key: false,
            default_sql: None,
        }
    }

    #[test]
    fn unqualified_selects_and_cross_table_joins_resolve() {
        let tmp = TempDir::new("join");
        let data = tmp.0.join("data");
        let mut engine = SqliteEngine::open(&data).unwrap();
        engine
            .create_table(
                "d",
                "sites",
                &TableSchema {
                    columns: vec![col("id", "INTEGER"), col("name", "TEXT")],
                },
            )
            .unwrap();
        engine
            .create_table(
                "d",
                "readings",
                &TableSchema {
                    columns: vec![col("site_id", "INTEGER"), col("val", "INTEGER")],
                },
            )
            .unwrap();
        engine
            .insert_batch(
                "d",
                "sites",
                &[
                    input_row(vec![Value::Integer(1), Value::Text("alpha".into())]),
                    input_row(vec![Value::Integer(2), Value::Text("beta".into())]),
                ],
            )
            .unwrap();
        engine
            .insert_batch(
                "d",
                "readings",
                &[
                    input_row(vec![Value::Integer(1), Value::Integer(100)]),
                    input_row(vec![Value::Integer(2), Value::Integer(200)]),
                ],
            )
            .unwrap();

        let result = engine
            .query_sql(
                "d",
                "SELECT s.name, r.val FROM readings r JOIN sites s ON s.id = r.site_id \
                 WHERE r.val > 150 ORDER BY r.val",
            )
            .unwrap();
        assert_eq!(result.columns.len(), 2);
        assert_eq!(result.columns[0].name, "name");
        assert_eq!(
            result.rows,
            vec![vec![Value::Text("beta".into()), Value::Integer(200)]]
        );
    }

    #[test]
    fn write_attempts_fail_through_the_read_only_path() {
        let tmp = TempDir::new("readonly");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).unwrap();
        engine
            .create_table(
                "d",
                "t",
                &TableSchema {
                    columns: vec![col("a", "INTEGER")],
                },
            )
            .unwrap();

        assert!(engine.query_sql("d", "INSERT INTO t VALUES (1)").is_err());
        assert!(engine.query_sql("d", "UPDATE t SET a = 2").is_err());
        assert!(engine.query_sql("d", "DELETE FROM t").is_err());
        // DDL against real storage fails too (attachments are ro).
        assert!(engine.query_sql("d", "DROP TABLE t").is_err());

        // Nothing leaked: the typed scan still sees an empty table and the
        // file was never mutated.
        let result = engine.query_sql("d", "SELECT COUNT(*) FROM t").unwrap();
        assert_eq!(result.rows, vec![vec![Value::Integer(0)]]);
    }

    #[test]
    fn passthrough_sees_tables_created_by_typed_ddl_after_invalidation() {
        let tmp = TempDir::new("invalidate");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).unwrap();
        engine
            .create_table(
                "d",
                "a",
                &TableSchema {
                    columns: vec![col("x", "INTEGER")],
                },
            )
            .unwrap();
        // Warm the cache so it exists before the DDL below.
        engine.query_sql("d", "SELECT COUNT(*) FROM a").unwrap();

        engine
            .create_table(
                "d",
                "b",
                &TableSchema {
                    columns: vec![col("y", "INTEGER")],
                },
            )
            .unwrap();
        engine.query_sql("d", "SELECT COUNT(*) FROM b").unwrap();

        engine.drop_table("d", "a").unwrap();
        assert!(engine.query_sql("d", "SELECT COUNT(*) FROM b").is_ok());
        // `a` no longer resolves after the drop-triggered rebuild.
        assert!(engine.query_sql("d", "SELECT COUNT(*) FROM a").is_err());
    }
}
