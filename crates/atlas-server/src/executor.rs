//! Real statement execution wiring (batch B10): parse → resolve → execute →
//! stream, replacing B5's echo stub on the serving path.
//!
//! [`NodeExecutor`] owns a node's local state — the embedded SQLite engine
//! ([ADR-0001](../../../docs/adr/0001-embed-sqlite-per-node-engine.md)) and
//! the catalog projection ([ADR-0009](
//! ../../../docs/adr/0009-catalog-truth-and-ddl-atomicity.md)) — behind one
//! mutex (single-writer per node; distribution slots behind this seam in
//! milestone 6+). Its [`NodeExecutor::sql_executor`] produces the
//! [`SqlExecutor`](crate::session::SqlExecutor) closure the listener hands
//! to every session.
//!
//! # Statement routing (milestone 2.14 + session sides of 2.10–2.13)
//!
//! Per SQL text:
//!
//! - **`.tables` request** — the canned catalog-listing query sent by the
//!   CLI (B8) is served from the catalog projection (see
//!   `is_list_tables_request` below).
//! - **`CREATE TABLE`** — engine-first per ADR-0009 §3: the engine applies
//!   and durably commits the schema *first*; only then is the catalog
//!   projection refreshed from the applied schema and persisted atomically.
//!   A crash between the two phases is repaired by startup reconciliation
//!   ([`crate::reconcile`]). `IF NOT EXISTS` tolerates an existing table.
//!   The M2 grammar has no `CREATE DATABASE`; databases materialize
//!   implicitly with their first table (engine directory + catalog row).
//! - **`INSERT`** — target table and column list resolve against the
//!   catalog first (unknown table/column surface catalog error codes,
//!   contract C5); execution then flows through
//!   [`atlas_sql::exec_sql::execute_in`], whose engine call returns only
//!   after the commit is durable (`journal_mode=WAL` + `synchronous=FULL`)
//!   — the ACK is strictly post-commit (step 2.14). Autocommit only; no
//!   transactions until M3.
//! - **`SELECT`** — M2 routes through [`atlas_sql::exec_sql::execute_in`]
//!   (scan → filter → project over engine row sources per ADR-0006); rows
//!   stream to the client within the configured chunk budget.
//!
//! Parse/resolution/execution failures travel as
//! [`StatementError`] carrying each
//! subsystem's registered `(domain, subcode)` pair (contract C5).
//!
//! Milestone: 2.14 (batch B10).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use atlas_catalog::Error as CatalogError;
use atlas_catalog::model::Catalog;
use atlas_catalog::persist;
use atlas_sql::ast::{ColumnDef as AstColumnDef, Statement};
use atlas_sql::exec_sql::{self, ExecOut};
use atlas_storage::engine::Engine;
use atlas_storage::sqlite::SqliteEngine;
use atlas_storage::value::Value;

use crate::error::Error;
use crate::proto::message::{self, ColumnDesc, ResultSet};
use crate::reconcile;
use crate::session::StatementError;

/// Database all M2 statements address (unqualified names; SQLite's default
/// schema name, shared with atlas-sql's executor glue).
const SESSION_DATABASE: &str = exec_sql::DEFAULT_DATABASE;

/// The canonical `.tables` request text sent by the CLI's REPL
/// (`atlas-cli` `repl::LIST_TABLES_SQL`, batch B8). Pinned verbatim: if the
/// CLI's canned query ever changes, this matcher must change with it — the
/// end-to-end `.tables` test fails loudly otherwise.
const CLI_LIST_TABLES_SQL: &str =
    "select name from sqlite_master where type = 'table' order by name";

/// A wired node: engine + catalog projection behind one writer lock.
pub struct NodeExecutor {
    state: Arc<Mutex<NodeState>>,
}

struct NodeState {
    engine: Box<dyn Engine>,
    catalog: Catalog,
    data_dir: PathBuf,
}

/// Phase timings and counts from one node open (startup observability):
/// each phase is wall-clock elapsed, `Instant`-based. Surfaced by the
/// binary as a `loaded … in … ms` log line; embedders get it from
/// [`NodeExecutor::open_with_stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupStats {
    /// Milliseconds spent opening the engine (directory scan) and
    /// loading the catalog projection.
    pub load_ms: u128,
    /// Milliseconds spent in startup reconciliation (ADR-0009).
    pub reconcile_ms: u128,
    /// Total tables in the reconciled catalog projection across all
    /// databases (what `loaded N tables` reports).
    pub tables: usize,
    /// Databases in the projection.
    pub databases: usize,
}

impl NodeExecutor {
    /// Opens a node over `data_dir`: loads the catalog projection, runs
    /// startup reconciliation against engine truth ([`reconcile`]), and
    /// fails fast before serving if either subsystem is unusable.
    pub fn open(data_dir: impl AsRef<Path>) -> crate::Result<Self> {
        Self::open_with_stats(data_dir).map(|(node, _)| node)
    }

    /// As [`NodeExecutor::open`], also returning the [`StartupStats`] of
    /// the phases the open spent its time on (engine+catalog load,
    /// reconcile) plus the reconciled table/database counts.
    pub fn open_with_stats(data_dir: impl AsRef<Path>) -> crate::Result<(Self, StartupStats)> {
        let t0 = std::time::Instant::now();
        let data_dir = data_dir.as_ref();
        let mut engine = SqliteEngine::open(data_dir).map_err(|e| Error::Storage(e.to_string()))?;
        let mut catalog = persist::load(data_dir).map_err(|e| Error::Catalog(e.to_string()))?;
        let load_ms = t0.elapsed().as_millis();

        let t1 = std::time::Instant::now();
        // `&mut SqliteEngine` coerces to the trait object reconcile works over.
        let summary = reconcile::run(data_dir, &mut engine, &mut catalog)?;
        let reconcile_ms = t1.elapsed().as_millis();
        if !summary.is_clean() {
            tracing::info!(
                databases = summary.databases,
                registered = summary.registered,
                dropped = summary.dropped,
                adopted = summary.adopted,
                "startup reconciliation repaired catalog/engine drift"
            );
        } else {
            tracing::debug!(
                databases = summary.databases,
                "startup reconciliation clean"
            );
        }
        let tables: usize = catalog
            .list_databases()
            .iter()
            .map(|name| {
                catalog
                    .database(name)
                    .map(|db| db.tables.len())
                    .unwrap_or(0)
            })
            .sum();
        Ok((
            Self {
                state: Arc::new(Mutex::new(NodeState {
                    engine: Box::new(engine),
                    catalog,
                    data_dir: data_dir.to_path_buf(),
                })),
            },
            StartupStats {
                load_ms,
                reconcile_ms,
                tables,
                databases: summary.databases,
            },
        ))
    }

    /// The pluggable executor closure for [`crate::listener::Server::bind`].
    ///
    /// Cheap to call; clones of the underlying `Arc` share one node.
    pub fn sql_executor(&self) -> crate::session::SqlExecutor {
        let state = Arc::clone(&self.state);
        Box::new(move |sql| execute_text(&state, sql))
    }
}

/// Executes one SQL text against the node (the session-facing entry point).
fn execute_text(
    state: &Mutex<NodeState>,
    sql: &str,
) -> std::result::Result<ResultSet, StatementError> {
    if is_list_tables_request(sql) {
        return with_state(state, |s| list_tables(&s.catalog));
    }
    let stmt = parse_statement_mapped(sql)?;
    with_state(state, |s| route(s, stmt))
}

/// Locks the node state, mapping a poisoned lock to a session error (a
/// panicked writer means a node-local failure, not a statement problem).
fn with_state<T>(
    state: &Mutex<NodeState>,
    f: impl FnOnce(&mut NodeState) -> std::result::Result<T, StatementError>,
) -> std::result::Result<T, StatementError> {
    let Ok(mut guard) = state.lock() else {
        return Err(StatementError::from(Error::Session(
            "node state poisoned by a panicked writer".to_string(),
        )));
    };
    f(&mut guard)
}

/// Routes one parsed statement (module docs describe each arm's contract).
fn route(s: &mut NodeState, stmt: Statement) -> std::result::Result<ResultSet, StatementError> {
    match stmt {
        Statement::CreateTable {
            name,
            columns,
            if_not_exists,
        } => create_table(s, &name, &columns, if_not_exists),
        Statement::Insert { .. } => {
            // Catalog-first resolution (unknown table/column → C5 catalog
            // codes); execution re-resolves against authoritative engine
            // truth inside execute_in.
            if let Statement::Insert { table, columns, .. } = &stmt {
                resolve_insert_targets(&s.catalog, table, columns.as_deref())?;
            }
            match exec_sql::execute_in(s.engine.as_mut(), SESSION_DATABASE, stmt) {
                Ok(ExecOut::Inserted { rows, last_rowid }) => {
                    Ok(empty_set_with_rowid(rows as i64, last_rowid))
                }
                Ok(other) => Err(StatementError::from(Error::Session(format!(
                    "unexpected outcome for INSERT: {other:?}"
                )))),
                Err(e) => Err(sql_error(e)),
            }
        }
        Statement::Select { .. } => {
            match exec_sql::execute_in(s.engine.as_mut(), SESSION_DATABASE, stmt) {
                Ok(ExecOut::Rows(rs)) => Ok(to_message_set(&rs)),
                Ok(other) => Err(StatementError::from(Error::Session(format!(
                    "unexpected outcome for SELECT: {other:?}"
                )))),
                Err(e) => Err(sql_error(e)),
            }
        }
    }
}

/// Engine-first DDL (ADR-0009 §3): durable engine commit, then refresh the
/// catalog projection from the applied schema, then persist it atomically.
/// Only after both may the statement be acknowledged (step 2.14).
fn create_table(
    s: &mut NodeState,
    name: &str,
    defs: &[AstColumnDef],
    if_not_exists: bool,
) -> std::result::Result<ResultSet, StatementError> {
    let schema = exec_sql::table_schema(defs).map_err(sql_error)?;
    match s.engine.create_table(SESSION_DATABASE, name, &schema) {
        Ok(()) => {}
        // IF NOT EXISTS mirrors SQLite: an existing table is a no-op success
        // (same tolerance as atlas_sql's own executor path).
        Err(atlas_storage::Error::DuplicateTable(_)) if if_not_exists => return Ok(empty_set(0)),
        Err(e) => return Err(storage_error(e)),
    }

    // Projection refresh from the applied result. Post-reconciliation
    // invariant: the engine just accepted a brand-new table, so the catalog
    // must not have it yet; a duplicate here is real drift and fails loudly
    // rather than silently overwriting.
    match s.catalog.create_database(SESSION_DATABASE) {
        Ok(()) | Err(CatalogError::DuplicateDatabase(_)) => {}
        Err(e) => return Err(catalog_error(e)),
    }
    let created_at = unix_now();
    let def = reconcile::table_def_from_schema(name, &schema, created_at);
    s.catalog
        .create_table(SESSION_DATABASE, def)
        .map_err(catalog_error)?;
    persist::store(&s.data_dir, &s.catalog).map_err(catalog_error)?;

    Ok(empty_set(0))
}

/// Resolves an INSERT's target table and explicit column list against the
/// catalog, surfacing unknown names with catalog error codes (C5).
///
/// Table lookup is exact-case, matching the engine's filesystem-exact table
/// discovery; column matching is ASCII-case-insensitive like SQL name
/// resolution everywhere else.
fn resolve_insert_targets(
    catalog: &Catalog,
    table: &str,
    column_list: Option<&[String]>,
) -> std::result::Result<(), StatementError> {
    let database = match catalog.database(SESSION_DATABASE) {
        Ok(db) => db,
        // Unknown database reads as unknown table at the statement level.
        Err(CatalogError::DatabaseNotFound(_)) => {
            return Err(catalog_error(CatalogError::TableNotFound(table.to_owned())));
        }
        Err(e) => return Err(catalog_error(e)),
    };
    let def = database.table(table).map_err(catalog_error)?;
    if let Some(columns) = column_list {
        for wanted in columns {
            if !def
                .list_columns()
                .iter()
                .any(|c| c.eq_ignore_ascii_case(wanted))
            {
                return Err(catalog_error(CatalogError::ColumnNotFound(wanted.clone())));
            }
        }
    }
    Ok(())
}

/// Serves the CLI's `.tables` request from the catalog projection: one TEXT
/// column named `name`, rows in lexicographic order (`order by name`).
fn list_tables(catalog: &Catalog) -> std::result::Result<ResultSet, StatementError> {
    let names: Vec<String> = catalog
        .database(SESSION_DATABASE)
        .map(|db| db.list_tables().iter().map(|t| t.to_string()).collect())
        // A database with no tables yet (or never created) lists empty —
        // not an error, mirroring an empty SQLite master.
        .unwrap_or_default();
    Ok(ResultSet {
        columns: vec![ColumnDesc {
            name: "name".to_string(),
            decl_type: Some("TEXT".to_string()),
        }],
        rows: names
            .into_iter()
            .map(|name| vec![Value::Text(name)])
            .collect(),
        rows_affected: 0,
        last_insert_rowid: 0,
    })
}

/// True when `sql` is exactly the CLI's canned `.tables` request, compared
/// case-insensitively after collapsing whitespace runs (the REPL always
/// sends the canonical lowercase single-spaced form).
///
/// Matched pre-parse because the M2 grammar has no `ORDER BY`, so the
/// canonical text cannot survive [`atlas_sql::parser::parse_statement`].
/// Hand-written `sqlite_master` queries outside the canned shape are not
/// intercepted; they surface a plain unknown-table error (documented M2
/// limit).
fn is_list_tables_request(sql: &str) -> bool {
    let normalized: String = sql
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    normalized == CLI_LIST_TABLES_SQL
}

/// An empty result carrying a mutation count (DML/DDL outcomes): clients
/// render "(no results)" plus rows-affected from the completion frame.
fn empty_set(rows_affected: i64) -> ResultSet {
    empty_set_with_rowid(rows_affected, 0)
}

/// As [`empty_set`], carrying SQLite's `last_insert_rowid()` for INSERT
/// outcomes (milestone 3.11 preview, B13).
fn empty_set_with_rowid(rows_affected: i64, last_insert_rowid: i64) -> ResultSet {
    ResultSet {
        columns: Vec::new(),
        rows: Vec::new(),
        rows_affected,
        last_insert_rowid,
    }
}

/// Maps an [`atlas_sql`] result onto the wire shape. Declared types travel
/// verbatim when present (direct column references), absent otherwise
/// (expressions) — matching SQLite's own reporting conventions.
fn to_message_set(rs: &exec_sql::ResultSet) -> ResultSet {
    message::ResultSet {
        columns: rs
            .columns
            .iter()
            .map(|c| ColumnDesc {
                name: c.name.clone(),
                decl_type: if c.decl_type.is_empty() {
                    None
                } else {
                    Some(c.decl_type.clone())
                },
            })
            .collect(),
        rows: rs.rows.clone(),
        rows_affected: 0,
        last_insert_rowid: 0,
    }
}

fn sql_error(e: atlas_sql::Error) -> StatementError {
    let (domain, subcode) = e.code();
    StatementError::new(domain, subcode, e.to_string())
}

fn storage_error(e: atlas_storage::Error) -> StatementError {
    let (domain, subcode) = e.code();
    StatementError::new(domain, subcode, e.to_string())
}

fn catalog_error(e: CatalogError) -> StatementError {
    let (domain, subcode) = e.code();
    StatementError::new(domain, subcode, e.to_string())
}

fn parse_statement_mapped(sql: &str) -> std::result::Result<Statement, StatementError> {
    atlas_sql::parser::parse_statement(sql).map_err(|e| {
        let (domain, subcode) = e.code();
        StatementError::new(domain, subcode, e.to_string())
    })
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens a throwaway node over a fresh temp dir.
    fn open_node(dir: &Path) -> crate::session::SqlExecutor {
        NodeExecutor::open(dir).expect("node opens").sql_executor()
    }

    /// Drives the executor closure without TCP: create → insert → select,
    /// including affinity coercion of TEXT literals into INTEGER storage.
    #[test]
    fn create_insert_select_round_trip_through_executor_closure() {
        let dir = tempfile::tempdir().unwrap();
        let exec = open_node(dir.path());

        let set =
            exec("CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL)")
                .unwrap();
        assert!(set.columns.is_empty());
        assert_eq!(set.rows_affected, 0);

        let set = exec("INSERT INTO people VALUES (1, 'alice', 2.5), (2, 'bob', 0.5)").unwrap();
        assert_eq!(set.rows_affected, 2);

        let set = exec("SELECT id, name FROM people WHERE score > 1.0").unwrap();
        assert_eq!(
            set.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "name"]
        );
        assert_eq!(
            set.rows,
            vec![vec![Value::Integer(1), Value::Text("alice".to_string())]]
        );

        // Affinity coercion: '42' lands as INTEGER under INTEGER affinity.
        exec("CREATE TABLE t (a INTEGER)").unwrap();
        exec("INSERT INTO t VALUES ('42')").unwrap();
        let set = exec("SELECT a FROM t").unwrap();
        assert_eq!(set.rows, vec![vec![Value::Integer(42)]]);
    }

    /// `.tables` serves the catalog listing for the canned CLI request:
    /// empty (not an error) on a fresh node, sorted once tables exist.
    #[test]
    fn list_tables_serves_catalog_for_canned_cli_request() {
        let dir = tempfile::tempdir().unwrap();
        let exec = open_node(dir.path());

        let set = exec(super::CLI_LIST_TABLES_SQL).unwrap();
        assert_eq!(set.columns.len(), 1);
        assert_eq!(set.columns[0].name, "name");
        assert!(set.rows.is_empty(), "fresh node lists no tables");

        exec("CREATE TABLE zeta (x INT)").unwrap();
        exec("CREATE TABLE alpha (y INT)").unwrap();
        let set = exec(super::CLI_LIST_TABLES_SQL).unwrap();
        assert_eq!(
            set.rows,
            vec![
                vec![Value::Text("alpha".to_string())],
                vec![Value::Text("zeta".to_string())],
            ]
        );
    }

    /// Detection tolerates case/whitespace but nothing else. Token spacing
    /// inside the query (e.g. `type = 'table'`) must match the canonical
    /// form; only whitespace *runs* and case are normalized.
    #[test]
    fn list_tables_detection_is_exact_after_normalization() {
        assert!(is_list_tables_request(
            "select name from sqlite_master where type = 'table' order by name"
        ));
        assert!(is_list_tables_request(
            "  SELECT   NAME\n FROM   SQLITE_MASTER   WHERE TYPE = 'table' ORDER   BY NAME "
        ));
        assert!(!is_list_tables_request("select name from sqlite_master"));
        assert!(!is_list_tables_request("select * from people"));
    }

    /// Error codes per contract C5: SQL front-end, catalog, and storage
    /// pairs each arrive from their own subsystem.
    #[test]
    fn error_paths_carry_registered_code_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let exec = open_node(dir.path());

        // Malformed input that still lexes → parse error 0x0200/0x0002.
        let err = exec("SELECT * FROM").unwrap_err();
        assert_eq!(err.code_pair(), (0x0200, 0x0002), "{err}");

        // Unsupported construct → 0x0200/0x0003.
        let err = exec("SELECT DISTINCT id FROM people").unwrap_err();
        assert_eq!(err.code_pair(), (0x0200, 0x0003), "{err}");

        exec("CREATE TABLE people (id INT)").unwrap();

        // Unknown INSERT table / column → catalog codes 0x0400/0x0005, 6.
        let err = exec("INSERT INTO nobody VALUES (1)").unwrap_err();
        assert_eq!(err.code_pair(), (0x0400, 0x0005), "{err}");
        let err = exec("INSERT INTO people (ghost) VALUES (1)").unwrap_err();
        assert_eq!(err.code_pair(), (0x0400, 0x0006), "{err}");

        // Case-insensitive column resolution still succeeds.
        exec("INSERT INTO people (ID) VALUES (7)").unwrap();

        // Duplicate CREATE TABLE → storage code 0x0300/0x000C; IF NOT EXISTS succeeds.
        let err = exec("CREATE TABLE people (id INT)").unwrap_err();
        assert_eq!(err.code_pair(), (0x0300, 0x000C), "{err}");
        exec("CREATE TABLE IF NOT EXISTS people (id INT)").unwrap();

        // SELECT from an unknown table → sql Engine wrapper 0x0200/0x000B.
        let err = exec("SELECT * FROM ghost").unwrap_err();
        assert_eq!(err.code_pair(), (0x0200, 0x000B), "{err}");
    }

    /// Restart durability through the executor: committed inserts reopen
    /// from disk (step 2.14 semantics at the seam level).
    #[test]
    fn committed_state_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        {
            let exec = open_node(dir.path());
            exec("CREATE TABLE kv (k TEXT, v INT)").unwrap();
            exec("INSERT INTO kv VALUES ('a', 1), ('b', 2)").unwrap();
        }
        let exec = open_node(dir.path());
        let set = exec("SELECT k, v FROM kv").unwrap();
        let mut got = set.rows.clone();
        // Value carries no Ord (storage classes are not ordered); tests sort
        // by debug representation for deterministic comparison.
        got.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        assert_eq!(
            got,
            vec![
                vec![Value::Text("a".to_string()), Value::Integer(1)],
                vec![Value::Text("b".to_string()), Value::Integer(2)],
            ]
        );
    }
}
