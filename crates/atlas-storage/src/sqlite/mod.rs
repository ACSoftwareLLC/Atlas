//! The SQLite-backed [`Engine`] implementation.
//!
//! One SQLite database file per table partition (per
//! [ADR-0001](../../../docs/adr/0001-embed-sqlite-per-node-engine.md) and
//! [ADR-0005](../../../docs/adr/0005-table-segment-format.md)), laid out as
//!
//! ```text
//! <data_dir>/<database>/<table>/<partition>.sqlite
//! ```
//!
//! Partitions are numbered `p000.sqlite`, `p001.sqlite`, …; M2 tables have
//! exactly one partition (`p000.sqlite`) — partitioning arrives with
//! placement (milestone 6.x). Directory components are **percent-encoded
//! forms of the logical names** (batch B13.5, the B13 ruling's Option A):
//! `<data_dir>/<encoded database>/<encoded table>/p000.sqlite`, where
//! logical names may be any printable non-empty UTF-8 without separators
//! and pure-ASCII-charset names encode to themselves (pre-B13.5 data
//! directories need zero migration). The engine's registries stay keyed by
//! LOGICAL name; only paths are encoded (`sqlite::ident`).
//! SQLite's file format *is* the on-disk format,
//! so reopening a data directory recovers schemas straight from the files
//! (`PRAGMA table_info`); the engine stays authoritative for managed-table
//! schema per [ADR-0009](../../../docs/adr/0009-catalog-truth-and-ddl-atomicity.md).
//!
//! Connection lifecycle (milestone 2.5): one cached writer connection per
//! partition, opened lazily and kept until [`SqliteEngine`] drops or the
//! table is dropped; scans and snapshots open their own dedicated
//! connection each, owned inside the returned row source ([ADR-0010](
//! ../../../docs/adr/0010-executor-concurrency-model.md)). Pooling is a
//! later optimization. Every connection gets the ADR-0003 pragmas on open:
//! `journal_mode=WAL` (mandated — readers/writers-don't-block holds only
//! under WAL), `synchronous=FULL` (commit returns only after durable — the
//! engine-side half of step 2.14), and `foreign_keys=ON`.
//!
//! Writes flow exclusively through the typed batch API; the SQL-text
//! passthrough (see the `passthrough` module,
//! `atlas_storage::sqlite::passthrough`) is read-only per controller ruling
//! for M2 (ADR-0007 determinism + step 2.14 durability; read-write routing
//! lands in M3 per ADR-0006).
//!
//! Milestone: 2.1, 2.5; durability half of 2.14.

pub(crate) mod convert;
pub mod ident;
pub(crate) mod passthrough;
pub(crate) mod row_source;

use crate::Result;
use crate::engine::{Column, Engine, InputRow, QueryResult, RowSource, Snapshot, TableSchema};
use crate::error::Error;
use crate::predicate::Predicate;
use crate::sqlite::convert::to_rusqlite;
use crate::sqlite::ident::{
    decode_name, encode_name, is_rowid_alias, quote_ident, validate_logical_name,
};
use crate::sqlite::passthrough::SqlitePassthrough;
use crate::sqlite::row_source::{SqliteRowSource, SqliteSnapshotSource};
use crate::value::Affinity;

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

/// File name of a table partition within its table directory. Partitions
/// beyond the first would be `p001.sqlite`, … (see module docs).
pub(crate) const PARTITION_FILE: &str = "p000.sqlite";

/// Runs a PRAGMA statement tolerating both echo-row and no-row forms
/// (`journal_mode=WAL` echoes its result; flag setters may return none).
fn exec_pragma(conn: &Connection, text: &str) -> Result<()> {
    match conn.query_row(text, [], |_| Ok(())) {
        Ok(()) => Ok(()),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(()),
        Err(e) => Err(Error::OpenFailed(format!("{text}: {e}"))),
    }
}

/// Opens a partition connection and applies the ADR-0003 pragmas.
///
/// `journal_mode=WAL` is asserted on every open (it persists in the file,
/// but re-issuing is cheap and verifies WAL stayed engaged);
/// `synchronous=FULL` and `foreign_keys=ON` are per-connection settings.
fn open_partition(path: &Path, create: bool) -> Result<Connection> {
    let flags = if create {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI;
    let conn = Connection::open_with_flags(path, flags)
        .map_err(|e| Error::OpenFailed(format!("{}: {e}", path.display())))?;
    exec_pragma(&conn, "PRAGMA journal_mode=WAL")?;
    // ADR-0003: readers never block writers / writers never block readers
    // holds only under WAL; durability of commits needs synchronous=FULL.
    assert_wal(&conn)?;
    exec_pragma(&conn, "PRAGMA synchronous=FULL")?;
    exec_pragma(&conn, "PRAGMA foreign_keys=ON")?;
    Ok(conn)
}

/// Fail-fast guard that the WAL mandate actually held after opening.
///
/// Unconditional (not debug-only): `PRAGMA journal_mode=WAL` silently
/// returns the old mode on filesystems where WAL cannot engage (no shared
/// memory), which would void ADR-0003's readers/writers-don't-block premise
/// in release builds. A mismatch is an `OpenFailed` error.
fn assert_wal(conn: &Connection) -> Result<()> {
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(|e| Error::OpenFailed(format!("read journal_mode: {e}")))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Error::OpenFailed(format!(
            "WAL mandated by ADR-0003 but journal_mode is {mode} (filesystem may not support WAL shared memory)"
        )));
    }
    Ok(())
}

/// Reads a partition's schema from the file itself (`PRAGMA table_info`),
/// keeping the engine authoritative per ADR-0009.
fn read_schema(conn: &Connection, table_quoted: &str) -> Result<TableSchema> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table_quoted})"))
        .map_err(|e| Error::QueryFailed(format!("table_info: {e}")))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| Error::QueryFailed(format!("table_info: {e}")))?;
    let mut columns = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| Error::QueryFailed(format!("table_info: {e}")))?
    {
        let name: String = row
            .get(1)
            .map_err(|e| Error::Corrupt(format!("table_info name: {e}")))?;
        let decl_type: String = row
            .get(2)
            .map_err(|e| Error::Corrupt(format!("table_info type: {e}")))?;
        let not_null: bool = row
            .get::<_, i64>(3)
            .map_err(|e| Error::Corrupt(format!("table_info notnull: {e}")))?
            != 0;
        let pk: bool = row
            .get::<_, i64>(5)
            .map_err(|e| Error::Corrupt(format!("table_info pk: {e}")))?
            > 0;
        // dflt_value (index 4): the default's normalized SQL text, or
        // NULL when the column has none. Re-emitted verbatim in DDL.
        let dflt_sql: Option<String> = row
            .get(4)
            .map_err(|e| Error::Corrupt(format!("table_info dflt_value: {e}")))?;
        columns.push(Column {
            affinity: Affinity::from_decltype(&decl_type),
            name,
            decl_type,
            not_null,
            primary_key: pk,
            // table_info's `dflt_value` column carries the default's SQL
            // text (or NULL); echo it so schema reads round-trip.
            default_sql: dflt_sql,
        });
    }
    Ok(TableSchema { columns })
}

/// Validates a caller-supplied schema before emitting DDL.
fn validate_schema(schema: &TableSchema) -> Result<()> {
    if schema.columns.is_empty() {
        return Err(Error::InvalidSchema(
            "table needs at least one column".into(),
        ));
    }
    let mut seen = BTreeSet::new();
    for col in &schema.columns {
        validate_logical_name(&col.name)?;
        if is_rowid_alias(&col.name) {
            return Err(Error::InvalidName(format!(
                "column {:?} shadows a rowid alias; keyset scans rely on rowid",
                col.name
            )));
        }
        // Declared types feed raw DDL text; restrict them to the character
        // set real SQLite type names use (`INTEGER`, `VARCHAR(255)`,
        // `DECIMAL(10, 5)`, …) so nothing else can leak into the statement.
        let decl = col.decl_type.trim();
        if !decl.is_empty()
            && !decl
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')' | ',' | ' '))
        {
            return Err(Error::InvalidSchema(format!(
                "unsupported declared type {:?}",
                col.decl_type
            )));
        }
        if !seen.insert(col.name.as_str()) {
            return Err(Error::InvalidSchema(format!(
                "duplicate column {:?}",
                col.name
            )));
        }
    }
    Ok(())
}

/// Renders a [`Predicate`] into parameterized SQL text (ADR-0006: the C1
/// `Value` vocabulary mirrored to SQL by the backend internally). Literal
/// parameters are appended to `params` in render order.
fn render_predicate(
    pred: &Predicate,
    schema: &[Column],
    params: &mut Vec<rusqlite::types::Value>,
) -> Result<String> {
    match pred {
        Predicate::Cmp {
            column,
            op,
            literal,
        } => {
            let col = schema.get(*column).ok_or_else(|| {
                Error::InvalidSchema(format!(
                    "predicate references column {column} of a {}-column table",
                    schema.len()
                ))
            })?;
            params.push(to_rusqlite(literal));
            Ok(format!("({} {op} ?)", quote_ident(&col.name)))
        }
        Predicate::And(lhs, rhs) => Ok(format!(
            "({} AND {})",
            render_predicate(lhs, schema, params)?,
            render_predicate(rhs, schema, params)?
        )),
        Predicate::Or(lhs, rhs) => Ok(format!(
            "({} OR {})",
            render_predicate(lhs, schema, params)?,
            render_predicate(rhs, schema, params)?
        )),
        Predicate::Not(inner) => Ok(format!(
            "(NOT {})",
            render_predicate(inner, schema, params)?
        )),
        // Exhaustive within the defining crate despite #[non_exhaustive]:
        // adding a variant must update this renderer.
    }
}

/// Per-table state: schema (lazily loaded from the file) and the cached
/// writer connection (lazily opened).
struct TableState {
    schema: Option<TableSchema>,
    conn: Option<Connection>,
}

/// Per-database state: known tables plus the read-only passthrough handle.
#[derive(Default)]
struct DatabaseState {
    tables: HashMap<String, TableState>,
    passthrough: Option<SqlitePassthrough>,
}

/// The embedded-SQLite engine ([ADR-0001](../../../docs/adr/0001-embed-sqlite-per-node-engine.md)).
///
/// Single-writer per node (`&mut self` methods); distribution slots in
/// behind the [`Engine`] trait in milestone 6+. Sendable so a server shell
/// can move it between threads (compile-time assertion below).
pub struct SqliteEngine {
    /// Root directory holding one subdirectory per logical database.
    data_dir: PathBuf,
    databases: HashMap<String, DatabaseState>,
}

impl SqliteEngine {
    /// Opens (creating if necessary) the engine rooted at `data_dir`.
    ///
    /// Does not scan subdirectories eagerly; databases and tables are
    /// discovered from the filesystem on first reference, so a restarted
    /// process sees previously committed state (files are the truth,
    /// ADR-0005).
    pub fn open(data_dir: impl Into<PathBuf>) -> Result<Self> {
        let data_dir = data_dir.into();
        fs::create_dir_all(&data_dir).map_err(Error::Io)?;
        Ok(Self {
            data_dir,
            databases: HashMap::new(),
        })
    }

    /// The table directory under `data_dir`: logical names percent-encoded
    /// into directory components (B13.5). Callers pass LOGICAL names; the
    /// registry and all identifiers stay logical, only paths are encoded.
    fn table_dir(&self, database: &str, table: &str) -> Result<PathBuf> {
        Ok(self
            .data_dir
            .join(encode_name(database)?)
            .join(encode_name(table)?))
    }

    /// Resolves a database name to its canonical (declared) spelling:
    /// the registered key or on-disk directory whose decoded name matches
    /// case-insensitively, mirroring SQLite's ASCII-folding identifier
    /// comparison (milestone 3.4). Returns the input unchanged when no
    /// variant exists (callers surface their not-found errors).
    fn resolve_db_name(&self, database: &str) -> String {
        if let Some(hit) = self
            .databases
            .keys()
            .find(|k| k.eq_ignore_ascii_case(database))
        {
            return hit.clone();
        }
        if let Ok(entries) = fs::read_dir(&self.data_dir) {
            for entry in entries.flatten() {
                let Some(name) = decode_name(&entry.file_name().to_string_lossy()) else {
                    continue; // foreign / non-canonical directory
                };
                if name.eq_ignore_ascii_case(database) {
                    return name;
                }
            }
        }
        database.to_owned()
    }

    /// Resolves a table name within a database to its canonical spelling
    /// from the registry or the table directory on disk (milestone 3.4).
    /// Disk names are decoded before comparison (B13.5).
    fn resolve_table_name(&self, database: &str, table: &str) -> String {
        if let Some(hit) = self
            .databases
            .get(database)
            .and_then(|state| state.tables.keys().find(|k| k.eq_ignore_ascii_case(table)))
        {
            return hit.clone();
        }
        if let Ok(dir) = encode_name(database) {
            let db_dir = self.data_dir.join(dir);
            if let Ok(entries) = fs::read_dir(&db_dir) {
                for entry in entries.flatten() {
                    let Some(name) = decode_name(&entry.file_name().to_string_lossy()) else {
                        continue;
                    };
                    if name.eq_ignore_ascii_case(table) {
                        return name;
                    }
                }
            }
        }
        table.to_owned()
    }

    fn partition_path(&self, database: &str, table: &str) -> Result<PathBuf> {
        Ok(self.table_dir(database, table)?.join(PARTITION_FILE))
    }

    /// Registers the logical database, discovering tables from the
    /// filesystem. Creates the database directory when `create` is set
    /// (typed DDL materializes databases implicitly); read paths surface
    /// [`Error::DatabaseNotFound`] instead.
    ///
    /// Callers must resolve any needed paths from `self` **before** calling
    /// this: it takes the engine's only live borrow while registering.
    fn database_state(&mut self, database: &str, create: bool) -> Result<&mut DatabaseState> {
        validate_logical_name(database)?;
        let db_dir = self.data_dir.join(encode_name(database)?);
        if !db_dir.is_dir() {
            if !create {
                return Err(Error::DatabaseNotFound(database.to_owned()));
            }
            fs::create_dir_all(&db_dir).map_err(Error::Io)?;
        }
        let state = self.databases.entry(database.to_owned()).or_default();
        // Discover table directories containing a first partition,
        // decoding percent-encoded names back to logical form (B13.5).
        // Names that do not decode are ignored (not ours / foreign).
        if let Ok(entries) = fs::read_dir(&db_dir) {
            for entry in entries.flatten() {
                let Some(name) = decode_name(&entry.file_name().to_string_lossy()) else {
                    continue;
                };
                if entry.path().join(PARTITION_FILE).is_file() && !state.tables.contains_key(&name)
                {
                    state.tables.insert(
                        name,
                        TableState {
                            schema: None,
                            conn: None,
                        },
                    );
                }
            }
        }
        Ok(state)
    }

    /// Ensures the table's schema is loaded (opening the partition once),
    /// returning the quoted table name plus its columns.
    fn table_schema(&mut self, database: &str, table: &str) -> Result<(String, Vec<Column>)> {
        validate_logical_name(database)?;
        validate_logical_name(table)?;
        // Canonical spelling first (milestone 3.4): a case-variant request
        // resolves to the registered/on-disk name so registry and paths
        // agree regardless of the caller's casing.
        let database = &self.resolve_db_name(database);
        let table = &self.resolve_table_name(database, table);
        let path = self.partition_path(database, table)?;
        let state = self.database_state(database, false)?;
        if !state.tables.contains_key(table) {
            return Err(Error::TableNotFound(format!("{database}.{table}")));
        }
        let entry = state.tables.get_mut(table).expect("checked above");
        if entry.schema.is_none() {
            // Read from the cached writer when present; otherwise a
            // one-shot connection just for the read (the writer cache
            // seeds lazily in `writer_conn`).
            let schema = match entry.conn.as_ref() {
                Some(conn) => read_schema(conn, &quote_ident(table))?,
                None => {
                    let conn = open_partition(&path, false)?;
                    read_schema(&conn, &quote_ident(table))?
                }
            };
            entry.schema = Some(schema);
        }
        let schema = entry.schema.clone().expect("just populated");
        Ok((quote_ident(table), schema.columns))
    }

    /// Ensures the table's writer connection is open, returning it.
    fn writer_conn(&mut self, database: &str, table: &str) -> Result<&mut Connection> {
        let database = &self.resolve_db_name(database);
        let table = &self.resolve_table_name(database, table);
        let path = self.partition_path(database, table)?;
        let state = self.database_state(database, false)?;
        let entry = state
            .tables
            .get_mut(table)
            .ok_or_else(|| Error::TableNotFound(format!("{database}.{table}")))?;
        if entry.conn.is_none() {
            entry.conn = Some(open_partition(&path, false)?);
        }
        Ok(entry.conn.as_mut().expect("just populated"))
    }

    /// The current table-name set (LOGICAL names) for an existing
    /// database, merging the registry with what is on disk (used when
    /// rebuilding passthrough views). Disk names decode or are skipped
    /// as foreign.
    fn database_table_names(&self, database: &str) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = self
            .databases
            .get(database)
            .map(|s| s.tables.keys().cloned().collect())
            .unwrap_or_default();
        if let Ok(dir) = encode_name(database) {
            let db_dir = self.data_dir.join(dir);
            if let Ok(entries) = fs::read_dir(&db_dir) {
                for entry in entries.flatten() {
                    let Some(name) = decode_name(&entry.file_name().to_string_lossy()) else {
                        continue;
                    };
                    if entry.path().join(PARTITION_FILE).is_file() {
                        names.insert(name);
                    }
                }
            }
        }
        names
    }
}

impl Engine for SqliteEngine {
    fn create_table(&mut self, database: &str, table: &str, schema: &TableSchema) -> Result<()> {
        validate_logical_name(table)?;
        validate_schema(schema)?;
        // Canonical spelling first (milestone 3.4): duplicate detection is
        // case-insensitive against registry AND disk.
        let database = &self.resolve_db_name(database);
        let table_owned = self.resolve_table_name(database, table);
        let table = &table_owned;
        let path = self.partition_path(database, table)?;
        let table_dir = self.table_dir(database, table)?;
        let already_on_disk = path.is_file();
        let state = self.database_state(database, true)?;
        if state.tables.contains_key(table) || already_on_disk {
            return Err(Error::DuplicateTable(format!("{database}.{table}")));
        }
        fs::create_dir_all(&table_dir).map_err(Error::Io)?;
        let conn = open_partition(&path, true)?;

        // Emit column-level DDL: `"name" DECL [NOT NULL] [PRIMARY KEY]`.
        // NOTE(rowid): a single-column INTEGER PRIMARY KEY becomes a rowid
        // alias in SQLite — see `InputRow` docs for the interplay.
        let defs = schema
            .columns
            .iter()
            .map(|c| {
                let mut def = quote_ident(&c.name);
                let decl = c.decl_type.trim();
                if !decl.is_empty() {
                    def.push(' ');
                    def.push_str(decl);
                }
                if c.not_null {
                    def.push_str(" NOT NULL");
                }
                if c.primary_key {
                    def.push_str(" PRIMARY KEY");
                }
                // DEFAULT applies engine-side (SQLite itself fills it on
                // INSERT; milestone 3.11 preview) — the text is canonical
                // SQL produced by the parser, already SQLite-dialect.
                if let Some(default_sql) = &c.default_sql {
                    def.push_str(" DEFAULT ");
                    def.push_str(default_sql);
                }
                def
            })
            .collect::<Vec<_>>()
            .join(", ");
        let ddl = format!("CREATE TABLE {} ({})", quote_ident(table), defs);
        conn.execute_batch(&ddl)
            .map_err(|e| Error::ExecFailed(format!("{ddl}: {e}")))?;
        // Autocommit + synchronous=FULL: the DDL commit is durable before
        // this returns (step 2.14 half).

        let state = self.databases.get_mut(database).expect("registered above");
        state.tables.insert(
            table.to_owned(),
            TableState {
                schema: Some(schema.clone()),
                conn: Some(conn),
            },
        );
        state.passthrough = None;
        Ok(())
    }

    fn drop_table(&mut self, database: &str, table: &str) -> Result<()> {
        validate_logical_name(table)?;
        let database = &self.resolve_db_name(database);
        let table = &self.resolve_table_name(database, table);
        let dir = self.table_dir(database, table)?;
        let state = self.database_state(database, false)?;
        let present = state.tables.contains_key(table) || dir.join(PARTITION_FILE).is_file();
        if !present {
            return Err(Error::TableNotFound(format!("{database}.{table}")));
        }
        // Dropping the registry entry closes the cached writer connection;
        // the passthrough cache is invalidated per the controller ruling.
        state.tables.remove(table);
        state.passthrough = None;
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::Io(e)),
        }
    }

    fn insert_batch(&mut self, database: &str, table: &str, rows: &[InputRow]) -> Result<usize> {
        validate_logical_name(table)?;
        let (table_quoted, columns) = self.table_schema(database, table)?;
        let width = columns.len();
        for (i, row) in rows.iter().enumerate() {
            if row.values.len() != width {
                return Err(Error::RowArity(format!(
                    "row {i} carries {} values for a {width}-column table",
                    row.values.len()
                )));
            }
        }

        // Uniform statement shape: `rowid` is always assigned explicitly;
        // `InputRow.rowid == None` binds NULL, which makes SQLite autoassign
        // (documented rowid behavior —
        // https://www.sqlite.org/lang_createtable.html#rowid).
        let column_list = columns
            .iter()
            .map(|c| quote_ident(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = std::iter::repeat_n("?", width + 1)
            .collect::<Vec<_>>()
            .join(", ");
        let sql =
            format!("INSERT INTO {table_quoted} (rowid, {column_list}) VALUES ({placeholders})");

        let count = rows.len();
        let conn = self.writer_conn(database, table)?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| Error::ExecFailed(format!("begin insert batch: {e}")))?;
        let outcome = (|| {
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| Error::ExecFailed(format!("{sql}: {e}")))?;
            for row in rows {
                let mut params = Vec::with_capacity(width + 1);
                params.push(match row.rowid {
                    Some(rid) => rusqlite::types::Value::Integer(rid),
                    None => rusqlite::types::Value::Null,
                });
                params.extend(row.values.iter().map(to_rusqlite));
                stmt.execute(rusqlite::params_from_iter(params.iter()))
                    .map_err(|e| Error::ExecFailed(format!("{sql}: {e}")))?;
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => conn
                .execute_batch("COMMIT")
                .map_err(|e| Error::ExecFailed(format!("commit insert batch: {e}")))?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        // With synchronous=FULL (set at every open) COMMIT returns only
        // after the WAL frame is durable — the engine-side half of 2.14.
        Ok(count)
    }

    fn scan(
        &mut self,
        database: &str,
        table: &str,
        predicate: Option<&Predicate>,
    ) -> Result<Box<dyn RowSource>> {
        validate_logical_name(table)?;
        // Canonical spelling first (milestone 3.4): paths and registry
        // keys must agree before any resolution downstream.
        let database = &self.resolve_db_name(database);
        let table = &self.resolve_table_name(database, table);
        let (table_quoted, columns) = self.table_schema(database, table)?;
        let mut pred_params = Vec::new();
        let pred_sql = match predicate {
            Some(p) => Some(render_predicate(p, &columns, &mut pred_params)?),
            None => None,
        };
        let path = self.partition_path(database, table)?;
        let conn = open_partition(&path, false)?;
        Ok(Box::new(SqliteRowSource::new(
            conn,
            &table_quoted,
            columns,
            pred_sql,
            pred_params,
        )))
    }

    fn snapshot(&mut self, database: &str, table: &str) -> Result<Snapshot> {
        validate_logical_name(table)?;
        // Canonical spelling first (milestone 3.4).
        let database = &self.resolve_db_name(database);
        let table = &self.resolve_table_name(database, table);
        let (table_quoted, columns) = self.table_schema(database, table)?;
        let path = self.partition_path(database, table)?;
        let conn = open_partition(&path, false)?;
        let source = SqliteSnapshotSource::open(conn, &table_quoted, columns)?;
        Ok(Snapshot::new(Box::new(source)))
    }

    fn last_insert_rowid(&mut self, database: &str, table: &str) -> Result<i64> {
        // Canonical spelling first (milestone 3.4), then read from the
        // cached writer connection — the connection that performed the
        // insert — which is exactly SQLite's per-connection semantics.
        let database = &self.resolve_db_name(database);
        let table = &self.resolve_table_name(database, table);
        let conn = self.writer_conn(database, table)?;
        conn.query_row("SELECT last_insert_rowid()", [], |r| r.get(0))
            .map_err(|e| Error::QueryFailed(format!("last_insert_rowid: {e}")))
    }

    fn query_sql(&mut self, database: &str, sql: &str) -> Result<QueryResult> {
        // Canonical spelling first (milestone 3.4).
        let database = &self.resolve_db_name(database);
        // Resolved before `database_state` takes its borrow; the name set
        // merges registry + disk, so later discovery cannot add to it.
        let data_dir = self.data_dir.clone();
        let tables = self.database_table_names(database);
        let state = self.database_state(database, false)?;
        if let Some(passthrough) = state.passthrough.as_ref() {
            return passthrough.query(sql);
        }
        // Rebuild the view cache over the current table set (invalidated by
        // typed DDL; controller ruling). Schemas are loaded engine-side so
        // each temp view can project rowid + named columns. (`state`'s
        // borrow ends with the branch above.)
        let mut tables: Vec<(String, Vec<Column>)> = tables
            .into_iter()
            .map(|name| {
                let (_, columns) = self.table_schema(database, &name)?;
                Ok((name, columns))
            })
            .collect::<Result<Vec<_>>>()?;
        tables.sort_by(|a, b| a.0.cmp(&b.0));
        let passthrough = SqlitePassthrough::build(&data_dir, database, &tables)?;
        let state = self.database_state(database, false)?;
        state.passthrough = Some(passthrough);
        state.passthrough.as_ref().expect("just built").query(sql)
    }
}

// Compile-time proof of the trait bounds consumers rely on: the engine is
// movable across threads (`Engine: Send`), and boxed sources satisfy the
// ADR-0010 ownership bound (asserted alongside their definitions).
const _: () = {
    const fn assert_send_static<T: Send + 'static>() {}
    assert_send_static::<SqliteEngine>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::predicate::Cmp;
    use crate::value::{StorageClass, Value};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "atlas-storage-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("temp dir");
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn schema(cols: &[(&str, &str)]) -> TableSchema {
        TableSchema {
            columns: cols
                .iter()
                .map(|(n, t)| Column {
                    name: (*n).to_owned(),
                    decl_type: (*t).to_owned(),
                    affinity: Affinity::from_decltype(t),
                    not_null: false,
                    primary_key: false,
                    default_sql: None,
                })
                .collect(),
        }
    }

    fn drain(source: &mut dyn RowSource) -> Vec<Vec<Value>> {
        let mut out = Vec::new();
        while let Some(batch) = source.next_batch().expect("next_batch") {
            assert!(!batch.rows.is_empty(), "EOF is signaled by None");
            out.extend(batch.rows);
        }
        out
    }

    #[test]
    fn create_insert_scan_round_trip_on_real_files() {
        let tmp = TempDir::new("roundtrip");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");

        let sch = schema(&[("reading", "INTEGER NOT NULL"), ("site", "TEXT")]);
        engine
            .create_table("metrics", "readings", &sch)
            .expect("create");

        let rows: Vec<InputRow> = (0..600)
            .map(|i| InputRow {
                rowid: None,
                values: vec![
                    Value::Integer(i % 100),
                    Value::Text(format!("site-{}", i % 7)),
                ],
            })
            .collect();
        let inserted = engine
            .insert_batch("metrics", "readings", &rows)
            .expect("insert");
        assert_eq!(inserted, 600);

        // Predicate scan crossing several batches, exercising keyset
        // pagination (256-row default batch size).
        let pred = Predicate::and(
            Predicate::cmp(0, Cmp::Ge, 50_i64),
            Predicate::cmp(1, Cmp::Ne, "site-3"),
        );
        let mut scan = engine
            .scan("metrics", "readings", Some(&pred))
            .expect("scan");
        assert_eq!(scan.schema().len(), 2);
        let got = drain(scan.as_mut());
        let expected = rows
            .iter()
            .filter(|r| {
                matches!(&r.values[0], Value::Integer(v) if *v >= 50)
                    && r.values[1] != Value::Text("site-3".into())
            })
            .count();
        assert_eq!(got.len(), expected);
        // Rows arrive in ascending rowid order; first match is i = 50
        // (reading 0-based i%100 hits 50, 50 % 7 == 1 → site-1).
        assert_eq!(got[0][1], Value::Text("site-1".into()));

        // Unfiltered scan returns everything.
        let mut scan = engine.scan("metrics", "readings", None).expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), 600);
    }

    #[test]
    fn reopen_after_engine_drop_recovers_schema_and_rows() {
        let tmp = TempDir::new("reopen");
        let root = tmp.0.join("data");
        {
            let mut engine = SqliteEngine::open(&root).expect("open");
            engine
                .create_table("db", "items", &schema(&[("label", "TEXT")]))
                .expect("create");
            engine
                .insert_batch(
                    "db",
                    "items",
                    &[
                        InputRow {
                            rowid: None,
                            values: vec![Value::Text("a".into())],
                        },
                        InputRow {
                            rowid: None,
                            values: vec![Value::Text("b".into())],
                        },
                    ],
                )
                .expect("insert");
        } // engine dropped; only files remain.

        let mut engine = SqliteEngine::open(&root).expect("reopen");
        let mut scan = engine.scan("db", "items", None).expect("scan after reopen");
        let rows = drain(scan.as_mut());
        assert_eq!(
            rows,
            vec![vec![Value::Text("a".into())], vec![Value::Text("b".into())]]
        );

        // Passthrough also sees reopened databases (discovery from disk).
        let result = engine
            .query_sql("db", "SELECT COUNT(*) FROM items")
            .expect("passthrough after reopen");
        assert_eq!(result.rows, vec![vec![Value::Integer(2)]]);
    }

    #[test]
    fn explicit_rowids_are_honored_and_autoassignment_fills_gaps() {
        let tmp = TempDir::new("rowids");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table("d", "t", &schema(&[("v", "INTEGER")]))
            .expect("create");

        engine
            .insert_batch(
                "d",
                "t",
                &[
                    InputRow {
                        rowid: Some(10),
                        values: vec![Value::Integer(1)],
                    },
                    InputRow {
                        rowid: None,
                        values: vec![Value::Integer(2)],
                    },
                    InputRow {
                        rowid: Some(500),
                        values: vec![Value::Integer(3)],
                    },
                ],
            )
            .expect("insert");

        let result = engine
            .query_sql("d", "SELECT rowid, v FROM t ORDER BY rowid")
            .expect("query");
        assert_eq!(result.rows.len(), 3);
        assert_eq!(result.rows[0][0], Value::Integer(10));
        // Autoassigned rowid sits above the max seen so far (11).
        assert_eq!(result.rows[1][0], Value::Integer(11));
        assert_eq!(result.rows[2][0], Value::Integer(500));

        // Keyset pagination resumes correctly past explicit high rowids.
        let mut scan = engine.scan("d", "t", None).expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), 3);
    }

    #[test]
    fn affinity_coercion_on_insert_matches_storage_classes() {
        let tmp = TempDir::new("affinity");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table("d", "t", &schema(&[("n", "INTEGER")]))
            .expect("create");
        engine
            .insert_batch(
                "d",
                "t",
                &[InputRow {
                    rowid: None,
                    // Text that looks numeric is coerced by the column's
                    // INTEGER affinity inside SQLite (the oracle).
                    values: vec![Value::Text("123".into())],
                }],
            )
            .expect("insert");
        let mut scan = engine.scan("d", "t", None).expect("scan");
        let rows = drain(scan.as_mut());
        assert_eq!(rows[0][0].storage_class(), StorageClass::Integer);
        assert_eq!(rows[0][0], Value::Integer(123));
    }

    #[test]
    fn null_literal_predicates_follow_sqlite_three_valued_logic() {
        let tmp = TempDir::new("nullpred");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table("d", "t", &schema(&[("a", "INTEGER")]))
            .expect("create");
        engine
            .insert_batch(
                "d",
                "t",
                &[
                    InputRow {
                        rowid: None,
                        values: vec![Value::Integer(1)],
                    },
                    InputRow {
                        rowid: None,
                        values: vec![Value::Null],
                    },
                ],
            )
            .expect("insert");

        // `a = NULL` is NULL for every row ⇒ excluded under WHERE semantics.
        let mut scan = engine
            .scan("d", "t", Some(&Predicate::cmp(0, Cmp::Eq, Value::Null)))
            .expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), 0);

        // `a <> NULL` likewise NULL everywhere ⇒ NOT keeps nothing.
        let mut scan = engine
            .scan("d", "t", Some(&!Predicate::cmp(0, Cmp::Ne, Value::Null)))
            .expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), 0);

        // OR with a NULL comparison keeps rows matching either side.
        let pred = Predicate::or(
            Predicate::cmp(0, Cmp::Eq, 1_i64),
            Predicate::cmp(0, Cmp::Gt, 99_i64),
        );
        let mut scan = engine.scan("d", "t", Some(&pred)).expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), 1);
    }

    #[test]
    fn snapshot_reads_one_stable_cut() {
        let tmp = TempDir::new("snapshot");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table("d", "t", &schema(&[("a", "INTEGER")]))
            .expect("create");
        engine
            .insert_batch(
                "d",
                "t",
                &[InputRow {
                    rowid: None,
                    values: vec![Value::Integer(1)],
                }],
            )
            .expect("seed");

        let mut snap = engine.snapshot("d", "t").expect("snapshot");
        engine
            .insert_batch(
                "d",
                "t",
                &[
                    InputRow {
                        rowid: None,
                        values: vec![Value::Integer(2)],
                    },
                    InputRow {
                        rowid: None,
                        values: vec![Value::Integer(3)],
                    },
                ],
            )
            .expect("write after snapshot");

        // The pinned cut still shows exactly the pre-write row.
        let rows = drain(&mut snap);
        assert_eq!(rows, vec![vec![Value::Integer(1)]]);

        // A fresh scan sees the writes (WAL: readers never block writers
        // and vice versa, per ADR-0003).
        let mut scan = engine.scan("d", "t", None).expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), 3);
    }

    #[test]
    fn duplicate_create_rejected_but_allowed_after_drop() {
        let tmp = TempDir::new("dupdrop");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        let sch = schema(&[("a", "INTEGER")]);
        engine.create_table("d", "t", &sch).expect("first create");
        assert_eq!(
            engine
                .create_table("d", "t", &sch)
                .err()
                .map(|e| e.code().1),
            Some(0x000C)
        );

        engine.drop_table("d", "t").expect("drop");
        let dir = tmp.0.join("data").join("d").join("t");
        assert!(!dir.exists(), "partition files removed with the table");
        assert_eq!(
            engine.drop_table("d", "t").err().map(|e| e.code().1),
            Some(0x000B)
        );
        assert_eq!(
            engine.scan("d", "t", None).err().map(|e| e.code().1),
            Some(0x000B)
        );
        engine
            .create_table("d", "t", &sch)
            .expect("recreate ok after drop");
    }

    #[test]
    fn arity_and_name_validation_reject_bad_requests_with_appended_codes() {
        let tmp = TempDir::new("validation");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table("d", "t", &schema(&[("a", "INTEGER"), ("b", "TEXT")]))
            .expect("create");

        // Row arity mismatch → 0x0300/0x000E (appended in B3).
        assert_eq!(
            engine
                .insert_batch(
                    "d",
                    "t",
                    &[InputRow {
                        rowid: None,
                        values: vec![Value::Integer(1)],
                    }],
                )
                .err()
                .map(|e| e.code().1),
            Some(0x000E)
        );

        // Path traversal via logical names is structurally impossible →
        // 0x0300/0x000A (appended in B3).
        assert_eq!(
            engine.scan("../evil", "t", None).err().map(|e| e.code().1),
            Some(0x000A)
        );
        assert_eq!(
            engine
                .query_sql("../../etc", "SELECT 1")
                .err()
                .map(|e| e.code().1),
            Some(0x000A)
        );
        assert_eq!(
            engine
                .drop_table("d", "../escape")
                .err()
                .map(|e| e.code().1),
            Some(0x000A)
        );

        // rowid aliases are reserved for keyset pagination → 0x000A.
        assert_eq!(
            engine
                .create_table("d", "bad", &schema(&[("ROWID", "")]))
                .err()
                .map(|e| e.code().1),
            Some(0x000A)
        );
        // Declared types cannot smuggle arbitrary SQL text → InvalidSchema.
        assert_eq!(
            engine
                .create_table("d", "bad", &schema(&[("a", "TEXT; DROP TABLE t")]))
                .err()
                .map(|e| e.code().1),
            Some(0x0007)
        );
        // Duplicate columns rejected.
        assert_eq!(
            engine
                .create_table("d", "bad", &schema(&[("a", ""), ("a", "")]))
                .err()
                .map(|e| e.code().1),
            Some(0x0007)
        );
    }

    #[test]
    fn unknown_database_is_reported_not_created_on_read_paths() {
        let tmp = TempDir::new("unknown-db");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        assert_eq!(
            engine.scan("ghost", "t", None).err().map(|e| e.code().1),
            Some(0x000D)
        );
        assert_eq!(
            engine
                .query_sql("ghost", "SELECT 1")
                .err()
                .map(|e| e.code().1),
            Some(0x000D)
        );
        // Typed DDL materializes the database directory implicitly.
        engine
            .create_table("fresh", "t", &schema(&[("a", "INTEGER")]))
            .expect("create");
        assert!(tmp.0.join("data").join("fresh").is_dir());
    }

    #[test]
    fn not_null_constraints_are_enforced_by_sqlite() {
        let tmp = TempDir::new("notnull");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table(
                "d",
                "t",
                &TableSchema {
                    columns: vec![Column {
                        name: "req".to_owned(),
                        decl_type: "INTEGER".to_owned(),
                        affinity: Affinity::Integer,
                        not_null: true,
                        primary_key: false,
                        default_sql: None,
                    }],
                },
            )
            .expect("create");
        // Schema recovered from the file keeps the constraint (ADR-0009:
        // engine authoritative).
        let (_, cols) = engine.table_schema("d", "t").expect("schema");
        assert!(cols[0].not_null);

        let err = engine
            .insert_batch(
                "d",
                "t",
                &[InputRow {
                    rowid: None,
                    values: vec![Value::Null],
                }],
            )
            .expect_err("NULL into NOT NULL");
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0002)); // ExecFailed
        // The failed batch left no rows (transaction rolled back cleanly).
        let result = engine.query_sql("d", "SELECT COUNT(*) FROM t").unwrap();
        assert_eq!(result.rows, vec![vec![Value::Integer(0)]]);
    }

    /// Milestone 3.4 preview (B13): table and database names resolve
    /// case-insensitively (ASCII fold, SQLite identifier rules) while the
    /// declared spelling survives in the registry, paths, and DDL.
    #[test]
    fn table_and_database_names_resolve_case_insensitively() {
        let tmp = TempDir::new("casefold");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table("metrics", "Readings", &schema(&[("label", "TEXT")]))
            .expect("create");

        // Case-variant inserts and scans hit the same partition.
        engine
            .insert_batch(
                "METRICS",
                "rEADINGS",
                &[InputRow {
                    rowid: None,
                    values: vec![Value::Text("x".into())],
                }],
            )
            .expect("insert via case variant");
        let mut scan = engine.scan("metrics", "READINGS", None).expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), 1);

        // Cross-case duplicate CREATE is a duplicate (probe: SQLite rejects
        // `CREATE TABLE case_t` when `CASE_T` exists).
        assert!(matches!(
            engine.create_table("metrics", "READINGS", &schema(&[("label", "TEXT")])),
            Err(Error::DuplicateTable(_))
        ));

        // Declared spelling is what persists: the directory and the
        // registry key stay `Readings`, and reopening rediscovers it.
        drop(engine);
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("reopen");
        let mut scan = engine
            .scan("Metrics", "readings", None)
            .expect("scan after reopen");
        assert_eq!(drain(scan.as_mut()).len(), 1);
    }

    /// Milestone 3.11 preview (B13): `DEFAULT` SQL text emitted into the
    /// partition DDL persists and `table_info` round-trips `dflt_value`
    /// back into the engine schema. The typed batch API always binds every
    /// column explicitly (an omitted column is not expressible there), so
    /// default *fill* lives in the executor (atlas-sql `insert`), which
    /// distinguishes omitted columns and evaluates their defaults; see the
    /// corpus `defcols` records and `atlas-sql` tests.
    #[test]
    fn default_sql_round_trips_through_the_partition_ddl() {
        let tmp = TempDir::new("defaults");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        let col = |name: &str, decl: &str, dflt: Option<&str>| Column {
            name: name.to_owned(),
            decl_type: decl.to_owned(),
            affinity: Affinity::from_decltype(decl),
            not_null: false,
            primary_key: false,
            default_sql: dflt.map(str::to_owned),
        };
        engine
            .create_table(
                "d",
                "defcols",
                &TableSchema {
                    columns: vec![
                        col("a", "INT", Some("-1")),
                        col("b", "TEXT", Some("'none'")),
                        col("c", "REAL", Some("1.5")),
                        col("n", "INT", None),
                    ],
                },
            )
            .expect("create");

        // table_info round-trips the default text (schema read-back).
        let (_, cols) = engine.table_schema("d", "defcols").expect("schema");
        assert_eq!(cols[0].default_sql.as_deref(), Some("-1"));
        assert_eq!(cols[1].default_sql.as_deref(), Some("'none'"));
        assert_eq!(cols[2].default_sql.as_deref(), Some("1.5"));
        assert_eq!(cols[3].default_sql, None);

        // Reopen: defaults live in the partition's DDL, so they survive.
        drop(engine);
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("reopen");
        let (_, cols) = engine.table_schema("d", "DEFCOLS").expect("schema");
        assert_eq!(cols[1].default_sql.as_deref(), Some("'none'"));
    }

    /// B13.5 (Option A percent-encoding): quoted identifiers are valid
    /// storage names end-to-end — create → insert → select → reopen →
    /// drop over a name with a space, a keyword, and quote characters,
    /// with the on-disk directory carrying the encoded form and legacy
    /// charset names staying identity-encoded.
    #[test]
    fn quoted_names_create_insert_select_reopen_drop_end_to_end() {
        let tmp = TempDir::new("quoted");
        let root = tmp.0.join("data");
        {
            let mut engine = SqliteEngine::open(&root).expect("open");
            engine
                .create_table(
                    "my db",
                    "my table",
                    &schema(&[("select", "TEXT"), ("order", "INT")]),
                )
                .expect("create with quoted spellings");
            // The directory carries the encoded form; the space escapes.
            assert!(
                root.join("my%20db")
                    .join("my%20table")
                    .join(PARTITION_FILE)
                    .is_file()
            );
            engine
                .insert_batch(
                    "my db",
                    "my table",
                    &[
                        InputRow {
                            rowid: None,
                            values: vec![Value::Text("a".into()), Value::Integer(1)],
                        },
                        InputRow {
                            rowid: None,
                            values: vec![Value::Text("b".into()), Value::Integer(2)],
                        },
                    ],
                )
                .expect("insert via quoted names");
            // Passthrough resolves quoted identifiers through the logical-name view
            // (which projects rowid explicitly, so `SELECT *` carries it).
            let result = engine
                .query_sql("my db", "SELECT * FROM \"my table\" WHERE \"order\" > 1")
                .expect("query with quoted identifiers");
            assert_eq!(
                result.rows,
                vec![vec![
                    Value::Integer(2),
                    Value::Text("b".into()),
                    Value::Integer(2)
                ]]
            );
            // Keyword-ish and quote-carrying table names too.
            engine
                .create_table("my db", "it's \"the\" [order]", &schema(&[("v", "INT")]))
                .expect("quote-laden name");
            assert!(
                root.join("my%20db")
                    .join("it%27s%20%22the%22%20%5Border%5D")
                    .is_dir()
            );
        } // engine dropped; only files remain.

        // Reopen discovers the quoted-name tables from decoded directories.
        let mut engine = SqliteEngine::open(&root).expect("reopen");
        let mut scan = engine
            .scan("my db", "my table", None)
            .expect("scan after reopen");
        assert_eq!(drain(scan.as_mut()).len(), 2);
        let (_, cols) = engine
            .table_schema("my db", "it's \"the\" [order]")
            .expect("quote-laden schema after reopen");
        assert_eq!(cols[0].name, "v");

        // Drop removes the encoded directory; traversal still rejected.
        engine.drop_table("my db", "my table").expect("drop");
        assert!(!root.join("my%20db").join("my%20table").exists());
        assert!(matches!(
            engine.drop_table("my db", "../escape"),
            Err(Error::InvalidName(_))
        ));
    }

    /// Milestone 3.11 preview (B13): `last_insert_rowid` reads from the
    /// writer connection that performed the insert — SQLite's
    /// per-connection semantics (probe: last row of the batch, explicit
    /// rowids echoed, other connections unaffected).
    #[test]
    fn last_insert_rowid_tracks_the_writer_connection() {
        let tmp = TempDir::new("lir");
        let mut engine = SqliteEngine::open(tmp.0.join("data")).expect("open");
        engine
            .create_table("d", "t", &schema(&[("v", "INTEGER")]))
            .expect("create");

        // Batch of autoassigned rows: 1..=3, last is 3.
        engine
            .insert_batch(
                "d",
                "t",
                &[
                    InputRow {
                        rowid: None,
                        values: vec![Value::Integer(1)],
                    },
                    InputRow {
                        rowid: None,
                        values: vec![Value::Integer(2)],
                    },
                    InputRow {
                        rowid: None,
                        values: vec![Value::Integer(3)],
                    },
                ],
            )
            .expect("insert");
        assert_eq!(engine.last_insert_rowid("d", "t").unwrap(), 3);

        // Explicit rowids echo back.
        engine
            .insert_batch(
                "d",
                "t",
                &[InputRow {
                    rowid: Some(55),
                    values: vec![Value::Integer(4)],
                }],
            )
            .expect("insert");
        assert_eq!(engine.last_insert_rowid("d", "T").unwrap(), 55);

        // Per-connection isolation: a scan's dedicated read connection and
        // a second table's writer do not disturb this table's value.
        engine
            .create_table("d", "u", &schema(&[("v", "INTEGER")]))
            .expect("create u");
        engine
            .insert_batch(
                "d",
                "u",
                &[InputRow {
                    rowid: None,
                    values: vec![Value::Integer(9)],
                }],
            )
            .expect("insert u");
        assert_eq!(engine.last_insert_rowid("d", "u").unwrap(), 1);
        assert_eq!(engine.last_insert_rowid("d", "t").unwrap(), 55);
    }
}
