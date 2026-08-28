//! The engine trait boundary (milestone step 2.1).
//!
//! [`Engine`] is the seam distribution slots in behind (per
//! [ADR-0001](../../../docs/adr/0001-embed-sqlite-per-node-engine.md)): table
//! lifecycle, batched writes with explicit-rowid control ([ADR-0007](
//! ../../../docs/adr/0007-replication-determinism.md)), predicate scans in
//! the [`Value`] vocabulary ([ADR-0006](
//! ../../../docs/adr/0006-query-execution-boundary.md)), snapshot reads
//! ([ADR-0003](../../../docs/adr/0003-consistency-model.md)), and an
//! execute-SQL-text passthrough path. The trait is object-safe and
//! engine-agnostic: a custom engine can implement it later without
//! redesigning anything above (ADR-0001's "the engine trait is the seam").
//!
//! Row sources follow [ADR-0010](../../../docs/adr/0010-executor-concurrency-model.md)
//! exactly: sync, pull-based, batch-grain; every source is `Send + 'static`
//! and owns its resources. `RowBatch` and [`Column`] are defined in this
//! crate per contract C2 and mirrored by `atlas-sql`'s operator interface.
//!
//! Milestone: 2.1 (trait), 2.5 (SQLite backend), durability half of 2.14.

use crate::predicate::Predicate;
use crate::value::{Affinity, Value};

use crate::Result;

/// One column of a managed table's schema.
///
/// The engine is authoritative for managed-table schema (per
/// [ADR-0009](../../../docs/adr/0009-catalog-truth-and-ddl-atomicity.md));
/// the catalog holds a reconciled projection of these. `affinity` is
/// derived from `decl_type` via [`Affinity::from_decltype`] per SQLite's
/// affinity-name rules
/// (<https://sqlite.org/datatype3.html#affinity_name_examples>).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// Column name as declared (`CREATE TABLE` identifier).
    pub name: String,
    /// Declared SQLite type string (e.g. `"INTEGER"`, `"VARCHAR(255)"`);
    /// empty for typeless columns and expression results.
    pub decl_type: String,
    /// Type affinity computed from `decl_type`.
    pub affinity: Affinity,
    /// Whether the column was declared `NOT NULL`.
    pub not_null: bool,
    /// Whether the column was declared `PRIMARY KEY`.
    ///
    /// NOTE(rowid): a single-column `INTEGER PRIMARY KEY` becomes a rowid
    /// alias in SQLite; see [`Engine::create_table`].
    pub primary_key: bool,
    /// Canonical SQL text of the column's `DEFAULT` expression, when
    /// declared (milestone 3.11 preview, B13). The engine re-emits this
    /// text into the partition DDL so it survives restarts and
    /// `table_info` round-trips; the SQL layer evaluates it for OMITTED
    /// columns at INSERT time (explicit values, including explicit NULLs,
    /// are never touched). Constant expressions only — the SQL layer
    /// rejects non-constant defaults at `table_schema` time.
    pub default_sql: Option<String>,
}

/// A table schema: ordered column definitions.
///
/// Order is load-bearing — rows are column-ordered vectors matching this
/// order everywhere at the trait boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSchema {
    /// Columns in declaration order.
    pub columns: Vec<Column>,
}

/// One input row for [`Engine::insert_batch`].
///
/// Values are column-ordered per the table's [`TableSchema`]; SQLite
/// applies column affinity to coerce storage classes on insert, exactly as
/// a dialect-level `INSERT` would (the embedded engine is the oracle).
#[derive(Debug, Clone, PartialEq)]
pub struct InputRow {
    /// Explicit rowid, leader-resolved under ADR-0007's write-batch
    /// contract. `None` lets SQLite autoassign. Replication itself is out
    /// of scope until milestone 6; the field shapes the seam only.
    ///
    /// NOTE(rowid): avoid combining explicit rowids with a schema whose
    /// single `INTEGER PRIMARY KEY` column is a rowid alias (the two
    /// assignments collide); M2 schemas keep them separate.
    pub rowid: Option<i64>,
    /// Column-ordered values, one per table column.
    pub values: Vec<Value>,
}

/// A batch of rows pulled from a row source, over C1 [`Value`]s.
///
/// Batch grain is contractual from day one per
/// [ADR-0010](../../../docs/adr/0010-executor-concurrency-model.md);
/// switching row → batch later is precisely the executor-wide rewrite that
/// ADR exists to prevent. Rows are column-ordered per the source's
/// [`RowSource::schema`].
#[derive(Debug, Clone, PartialEq)]
pub struct RowBatch {
    /// Rows, each column-ordered per the source schema.
    pub rows: Vec<Vec<Value>>,
}

/// A pull-based, batch-grain row source (ADR-0010).
///
/// Sources are **`Send + 'static` and own their resources**: the rusqlite
/// borrow chain must be boxed inside the source so query fragments can move
/// to executor threads without dragging engine internals along. The SQLite
/// backend carries compile-time assertions of this bound.
pub trait RowSource: Send {
    /// The source's column schema; rows in [`RowBatch`]s match this order.
    fn schema(&self) -> &[Column];

    /// Pull the next batch of rows. Returns `Ok(None)` at end of stream
    /// (a zero-row result is EOF, not an empty batch).
    ///
    /// Blocking calls are legal only on executor-pool threads, never on
    /// async reactor threads (ADR-0010 §6).
    fn next_batch(&mut self) -> Result<Option<RowBatch>>;
}

/// The storage-engine trait (milestone step 2.1).
///
/// Object-safe and engine-agnostic. All operations address a *logical*
/// database by name; the concrete backend maps names to files (one SQLite
/// file per table partition per ADR-0001/ADR-0005). Single-writer per node
/// (`&mut self`); concurrency arrives with distribution (milestone 6+).
pub trait Engine: Send {
    /// Create a table with `schema` in logical `database`.
    ///
    /// Creates the database directory if absent (the typed API implicitly
    /// materializes databases; the passthrough path never does). Errors
    /// with [`crate::Error::DuplicateTable`] if the table already exists.
    ///
    /// NOTE(rowid): tables are plain rowid tables in M2 — keyset-paginated
    /// scans rely on `rowid`. Column named exactly `rowid`, `oid`, or
    /// `_rowid_` (any case) are rejected because they shadow the rowid
    /// aliases keyset pagination uses.
    fn create_table(&mut self, database: &str, table: &str, schema: &TableSchema) -> Result<()>;

    /// Drop `table` from logical `database`, deleting its partition file(s)
    /// and directory. Errors with [`crate::Error::TableNotFound`] if the
    /// table is unknown. In-flight row sources opened earlier remain valid
    /// (POSIX unlink semantics) but are orphaned.
    fn drop_table(&mut self, database: &str, table: &str) -> Result<()>;

    /// Insert a batch of rows into `table` inside one transaction; the
    /// returned count equals `rows.len()`.
    ///
    /// Durability half of step 2.14 lives here on the SQLite backend: the
    /// commit returns only after it is durable (`journal_mode=WAL` plus
    /// `synchronous=FULL`, per ADR-0003), so callers may ACK statements
    /// after this method returns.
    fn insert_batch(&mut self, database: &str, table: &str, rows: &[InputRow]) -> Result<usize>;

    /// SQLite `last_insert_rowid()` semantics (milestone 3.11 preview,
    /// B13): the rowid of the most recent successful `insert_batch` on
    /// this engine, per database/table connection; 0 when no insert has
    /// run. Backends without rowid semantics return the default 0.
    fn last_insert_rowid(&mut self, database: &str, table: &str) -> Result<i64> {
        let _ = (database, table);
        Ok(0)
    }

    /// Open a predicate-filtered scan over `table`, returning rows through
    /// the ADR-0010 [`RowSource`] API. The predicate is expressed in the
    /// C1 [`Value`] vocabulary, never a SQL AST (ADR-0006). `None` scans
    /// everything. Rows arrive ordered by ascending `rowid` (keyset-
    /// paginated batches; see the SQLite backend's
    /// `row_source` module, `atlas_storage::sqlite::row_source`).
    fn scan(
        &mut self,
        database: &str,
        table: &str,
        predicate: Option<&Predicate>,
    ) -> Result<Box<dyn RowSource>>;

    /// Open a consistent read handle over `table` per
    /// [ADR-0003](../../../docs/adr/0003-consistency-model.md).
    ///
    /// Milestone-2 shape: a read transaction pinned on a dedicated
    /// connection, so every batch it yields observes one stable snapshot
    /// even as concurrent writers commit. Multi-partition / cluster-wide
    /// snapshot tokens arrive with distribution (milestone 7.7); dropping
    /// the [`Snapshot`] ends its transaction.
    fn snapshot(&mut self, database: &str, table: &str) -> Result<Snapshot>;

    /// Execute raw SQL text against logical `database` (read-only) and
    /// return columns + rows as [`Value`]s (the ADR-0006 passthrough path).
    ///
    /// M2 semantics: READ-ONLY. Unqualified table names resolve across all
    /// of the database's tables (joins included); writes never succeed —
    /// durable mutation flows exclusively through the typed API above
    /// (ADR-0007 determinism + step 2.14 durability). Read-write
    /// passthrough lands in M3 routing (ADR-0006 rule of routing).
    /// Exactly one SQL statement per call.
    fn query_sql(&mut self, database: &str, sql: &str) -> Result<QueryResult>;
}

/// A consistent-read handle returned by [`Engine::snapshot`].
///
/// Wraps any backend's [`RowSource`] (engine-agnostic); reads observe one
/// stable snapshot per ADR-0003. Dropping it releases the underlying read
/// transaction.
pub struct Snapshot {
    source: Box<dyn RowSource>,
}

impl Snapshot {
    pub(crate) fn new(source: Box<dyn RowSource>) -> Self {
        Self { source }
    }

    /// The snapshotted table's schema.
    pub fn schema(&self) -> &[Column] {
        self.source.schema()
    }

    /// Pull the next batch from the pinned snapshot; `Ok(None)` at EOF.
    pub fn next_batch(&mut self) -> Result<Option<RowBatch>> {
        self.source.next_batch()
    }
}

impl RowSource for Snapshot {
    fn schema(&self) -> &[Column] {
        self.source.schema()
    }

    fn next_batch(&mut self) -> Result<Option<RowBatch>> {
        self.source.next_batch()
    }
}

/// Result of [`Engine::query_sql`]: best-effort column schema plus rows.
///
/// For passthrough SQL the column metadata is what SQLite reports for the
/// prepared statement: `name` always present, `decl_type` present only for
/// direct column references (empty string otherwise, e.g. expressions),
/// `not_null`/`primary_key` not inferred (`false`).
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    /// Result columns in order.
    pub columns: Vec<Column>,
    /// Rows, each column-ordered per `columns`.
    pub rows: Vec<Vec<Value>>,
}
