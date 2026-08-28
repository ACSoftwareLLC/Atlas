//! The SQLite-backed row sources (ADR-0010) with keyset pagination.
//!
//! Per controller ruling: [`SqliteRowSource`] **owns** its `Connection`
//! (`Connection` is `Send`, so sources are `Send + 'static` with no unsafe
//! and no escaping borrows). Every [`RowSource::next_batch`] call prepares
//! a *fresh* statement entirely inside the call, using keyset pagination —
//! `WHERE rowid > ?last ORDER BY rowid LIMIT ?n` — so progress survives
//! across batches without holding statement borrows. A zero-row batch is
//! EOF (`Ok(None)`).
//!
//! NOTE(rowid): keyset pagination relies on plain rowid tables, which is
//! all the typed API creates in M2.
//!
//! NOTE(consistency): a plain [`SqliteRowSource`] reads outside any pinned
//! transaction (each prepared statement is its own read); consistent
//! multi-batch reads go through [`SqliteSnapshotSource`], which begins a
//! deferred read transaction on its *own* connection and keeps it until
//! drop ([`crate::Engine::snapshot`]). M2 tests exercise quiescent data
//! through the plain source.
//!
//! Milestone: 2.5 (backend), 2.1 (trait boundary), per ADR-0010.

use crate::Result;
use crate::engine::{Column, RowBatch, RowSource};
use crate::error::Error;
use crate::sqlite::convert::from_rusqlite;

use rusqlite::{Connection, params_from_iter};

/// Batch size used by scans opened through the engine trait.
///
/// A fixed default keeps the M2 trait surface minimal; making it a tuning
/// knob belongs to the executor's memory-cap work (milestone 4.9).
pub(crate) const SCAN_BATCH_SIZE: usize = 256;

/// SQL fragments shared by both source kinds: the projection pins `rowid`
/// as column 0 (the pagination cursor), followed by the schema columns.
pub(crate) struct ScanSql {
    /// Statement for the first batch: no `rowid > ?` predicate.
    pub first: String,
    /// Statement for subsequent batches: keyset predicate on `rowid`.
    pub next: String,
}

/// Builds [`ScanSql`] for a quoted table, projected column list, and
/// optional rendered predicate (already parenthesized; its bound literals
/// ride alongside in parameter order).
pub(crate) fn build_scan_sql(
    table_quoted: &str,
    column_list: &str,
    pred_sql: Option<&str>,
) -> ScanSql {
    let projection = if column_list.is_empty() {
        format!("SELECT rowid FROM {table_quoted}")
    } else {
        format!("SELECT rowid, {column_list} FROM {table_quoted}")
    };
    let where_clause = |cursor: bool| match (pred_sql, cursor) {
        // `pred_sql` arrives pre-parenthesized (every rendered Predicate
        // node wraps itself), so no extra parens are added here.
        (Some(p), true) => format!(" WHERE {p} AND rowid > ?"),
        (Some(p), false) => format!(" WHERE {p}"),
        (None, true) => " WHERE rowid > ?".to_string(),
        (None, false) => String::new(),
    };
    ScanSql {
        first: format!(
            "{}{} ORDER BY rowid LIMIT ?",
            projection,
            where_clause(false)
        ),
        next: format!(
            "{}{} ORDER BY rowid LIMIT ?",
            projection,
            where_clause(true)
        ),
    }
}

/// Pulls one batch from an open statement, updating the keyset cursor.
///
/// Column 0 of the projection is the rowid cursor; it is stripped from the
/// returned rows so callers see exactly the source schema's columns.
fn fetch_batch(
    stmt: &mut rusqlite::Statement<'_>,
    params: &[rusqlite::types::Value],
    cursor_plus_columns: usize,
    last_rowid: &mut Option<i64>,
) -> Result<Vec<Vec<crate::value::Value>>> {
    let mut rows = stmt
        .query(params_from_iter(params.iter()))
        .map_err(|e| Error::QueryFailed(format!("scan execute: {e}")))?;
    let mut out: Vec<Vec<crate::value::Value>> = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| Error::QueryFailed(format!("scan fetch: {e}")))?
    {
        let rid: i64 = row
            .get(0)
            .map_err(|e| Error::ValueConversion(format!("rowid cursor: {e}")))?;
        let mut vals = Vec::with_capacity(cursor_plus_columns - 1);
        for i in 1..cursor_plus_columns {
            vals.push(from_rusqlite(row.get(i).map_err(|e| {
                Error::ValueConversion(format!("column {i}: {e}"))
            })?));
        }
        out.push(vals);
        *last_rowid = Some(rid);
    }
    Ok(out)
}

/// Shared state for both source kinds, exactly the controller-ruling
/// shape: an owned `Box<Connection>` plus SQL text, batch size, and the
/// keyset cursor `last_rowid`.
struct ScanCore {
    conn: Box<Connection>,
    columns: Vec<Column>,
    sql: ScanSql,
    /// Bound literals of the pushed-down predicate, in render order; fixed
    /// across batches (only the keyset cursor and limit vary per call).
    pred_params: Vec<rusqlite::types::Value>,
    batch_size: usize,
    last_rowid: Option<i64>,
}

impl ScanCore {
    /// Assembles a core over an already-open, pragma-initialized
    /// connection. `table_quoted` must be the quoted table identifier.
    fn new(
        conn: Connection,
        table_quoted: &str,
        columns: Vec<Column>,
        pred_sql: Option<String>,
        pred_params: Vec<rusqlite::types::Value>,
    ) -> Self {
        let column_list = columns
            .iter()
            .map(|c| crate::sqlite::ident::quote_ident(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = build_scan_sql(table_quoted, &column_list, pred_sql.as_deref());
        Self {
            conn: Box::new(conn),
            columns,
            sql,
            pred_params,
            batch_size: SCAN_BATCH_SIZE,
            last_rowid: None,
        }
    }

    fn schema(&self) -> &[Column] {
        &self.columns
    }

    /// Runs one keyset-paginated batch against a freshly prepared
    /// statement (controller ruling): the statement lives only inside this
    /// call; no borrows escape, no unsafe.
    fn pull(&mut self) -> Result<Option<RowBatch>> {
        let paginated = self.last_rowid.is_some();
        let sql = if paginated {
            self.sql.next.as_str()
        } else {
            self.sql.first.as_str()
        };
        let mut params = self.pred_params.clone();
        if let Some(rid) = self.last_rowid {
            params.push(rusqlite::types::Value::Integer(rid));
        }
        params.push(rusqlite::types::Value::Integer(self.batch_size as i64));

        let mut last_rowid = self.last_rowid;
        let width = self.columns.len() + 1; // cursor column included
        let rows = {
            let mut stmt = self
                .conn
                .prepare(sql)
                .map_err(|e| Error::QueryFailed(format!("scan prepare: {e}")))?;
            fetch_batch(&mut stmt, &params, width, &mut last_rowid)?
        };
        self.last_rowid = last_rowid;
        if rows.is_empty() {
            Ok(None)
        } else {
            Ok(Some(RowBatch { rows }))
        }
    }
}

/// A batch-grain scan over one table partition, owning its connection.
///
/// Constructed by [`crate::sqlite::SqliteEngine::scan`]; see the module
/// docs for the ownership/pagination contract.
pub struct SqliteRowSource {
    core: ScanCore,
}

impl SqliteRowSource {
    /// Opens a scan over `table_quoted`, projecting `columns` and
    /// filtering by the rendered predicate when present.
    pub(crate) fn new(
        conn: Connection,
        table_quoted: &str,
        columns: Vec<Column>,
        pred_sql: Option<String>,
        pred_params: Vec<rusqlite::types::Value>,
    ) -> Self {
        Self {
            core: ScanCore::new(conn, table_quoted, columns, pred_sql, pred_params),
        }
    }
}

impl RowSource for SqliteRowSource {
    fn schema(&self) -> &[Column] {
        self.core.schema()
    }

    fn next_batch(&mut self) -> Result<Option<RowBatch>> {
        self.core.pull()
    }
}

/// A snapshot-pinned variant of the scan source ([ADR-0003](
/// ../../../docs/adr/0003-consistency-model.md)).
///
/// Construction begins a deferred read transaction **on the same owned
/// connection** the batches will use and primes it with one read of the
/// target table, pinning SQLite's read snapshot; every batch subsequently
/// pulled observes that same cut even as writers commit. Dropping the
/// source rolls the read transaction back (either end is equivalent for
/// reads). Multi-partition / cluster-wide snapshot semantics arrive with
/// distribution (milestone 7.7).
pub struct SqliteSnapshotSource {
    core: ScanCore,
}

impl SqliteSnapshotSource {
    /// Opens the pinned snapshot: begins a deferred transaction and primes
    /// it with a one-row read of `table_quoted`.
    pub(crate) fn open(conn: Connection, table_quoted: &str, columns: Vec<Column>) -> Result<Self> {
        conn.execute_batch("BEGIN DEFERRED")
            .map_err(|e| Error::QueryFailed(format!("begin snapshot read txn: {e}")))?;
        // Prime the snapshot: any successful read inside the transaction
        // fixes the WAL cut every later read in it will observe.
        conn.prepare(&format!(
            "SELECT rowid FROM {table_quoted} ORDER BY rowid LIMIT 1"
        ))
        .and_then(|mut stmt| stmt.query([])?.next().map(|_| ()))
        .map_err(|e| Error::QueryFailed(format!("prime snapshot: {e}")))?;
        Ok(Self {
            core: ScanCore::new(conn, table_quoted, columns, None, Vec::new()),
        })
    }
}

impl RowSource for SqliteSnapshotSource {
    fn schema(&self) -> &[Column] {
        self.core.schema()
    }

    fn next_batch(&mut self) -> Result<Option<RowBatch>> {
        self.core.pull()
    }
}

impl Drop for SqliteSnapshotSource {
    fn drop(&mut self) {
        // End of the consistent-read window; best effort (a read
        // transaction needs no durability on close).
        let _ = self.core.conn.execute_batch("ROLLBACK");
    }
}

// Compile-time proof of the ADR-0010 resource-ownership bound: concrete
// sources and boxed trait objects must be `Send + 'static`.
const _: () = {
    const fn assert_send_static<T: Send + 'static>() {}
    assert_send_static::<SqliteRowSource>();
    assert_send_static::<SqliteSnapshotSource>();
    assert_send_static::<Box<dyn RowSource>>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_rows_is_eof_and_leaves_cursor_untouched() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (a);").unwrap();
        let mut stmt = conn
            .prepare("SELECT rowid, \"a\" FROM \"t\" WHERE rowid > ? ORDER BY rowid LIMIT ?")
            .unwrap();
        let mut last = None;
        let batch = fetch_batch(
            &mut stmt,
            &[
                rusqlite::types::Value::Integer(0),
                rusqlite::types::Value::Integer(10),
            ],
            2,
            &mut last,
        )
        .unwrap();
        assert!(batch.is_empty());
        assert_eq!(last, None);
    }

    #[test]
    fn cursor_column_stripped_and_keyset_advances() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1),(2);")
            .unwrap();
        let mut stmt = conn
            .prepare("SELECT rowid, \"a\" FROM \"t\" WHERE rowid > ? ORDER BY rowid LIMIT ?")
            .unwrap();
        let mut last = None;
        let batch = fetch_batch(
            &mut stmt,
            &[
                rusqlite::types::Value::Integer(0),
                rusqlite::types::Value::Integer(10),
            ],
            2,
            &mut last,
        )
        .unwrap();
        assert_eq!(batch.len(), 2);
        assert!(batch.iter().all(|r| r.len() == 1));
        assert_eq!(last, Some(2));
    }

    #[test]
    fn scan_sql_shapes_first_and_next_statements() {
        let sql = build_scan_sql("\"t\"", "\"a\", \"b\"", Some("(\"a\" > ?)"));
        assert_eq!(
            sql.first,
            "SELECT rowid, \"a\", \"b\" FROM \"t\" WHERE (\"a\" > ?) ORDER BY rowid LIMIT ?"
        );
        assert_eq!(
            sql.next,
            "SELECT rowid, \"a\", \"b\" FROM \"t\" WHERE (\"a\" > ?) AND rowid > ? ORDER BY rowid LIMIT ?"
        );
        let plain = build_scan_sql("\"t\"", "\"a\"", None);
        assert_eq!(
            plain.first,
            "SELECT rowid, \"a\" FROM \"t\" ORDER BY rowid LIMIT ?"
        );
        assert!(plain.next.contains("WHERE rowid > ?"));
    }

    #[test]
    fn keyset_pagination_walks_a_table_across_batches() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE t (a INTEGER);
             INSERT INTO t VALUES (10),(20),(30),(40),(50);",
        )
        .unwrap();
        // Small batch size via direct core construction (engine default is
        // 256; the mechanism is identical).
        let mut core = ScanCore::new(
            conn,
            "\"t\"",
            vec![Column {
                name: "a".to_owned(),
                decl_type: "INTEGER".to_owned(),
                affinity: crate::value::Affinity::Integer,
                not_null: false,
                primary_key: false,
                default_sql: None,
            }],
            None,
            Vec::new(),
        );
        core.batch_size = 2;

        let first = core.pull().unwrap().expect("first batch");
        assert_eq!(
            first.rows,
            vec![
                vec![crate::value::Value::Integer(10)],
                vec![crate::value::Value::Integer(20)]
            ]
        );
        let second = core.pull().unwrap().expect("second batch");
        assert_eq!(second.rows.len(), 2);
        let third = core.pull().unwrap().expect("third batch");
        assert_eq!(third.rows.len(), 1);
        assert!(core.pull().unwrap().is_none(), "EOF after exhaustion");
        assert!(core.pull().unwrap().is_none(), "EOF is stable");
    }
}
