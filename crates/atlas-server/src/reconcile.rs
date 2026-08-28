//! Startup reconciliation of the catalog projection against engine truth
//! ([ADR-0009](../../../docs/adr/0009-catalog-truth-and-ddl-atomicity.md),
//! milestone steps 2.10 + 2.14 session side).
//!
//! At node boot — before any session is accepted — the persisted catalog
//! (`atlas_catalog::persist`) is diffed against the tables each logical
//! database actually holds on disk, using `atlas_catalog::reconcile`. The
//! report is logged and the **M2 adoption policy** applied:
//!
//! - **Engine truth wins for managed-table facts** (ADR-0009 §3): tables
//!   present on disk but missing from the projection are registered;
//!   projection rows whose partition files are gone are dropped; schema
//!   drift adopts the engine's definition. A crash between the engine DDL
//!   commit and the catalog write (or vice versa) is repaired here.
//! - **Databases stay catalog-authoritative** (ADR-0009 §2): database rows
//!   are never added or removed by reconciliation, only their table
//!   projections refreshed.
//!
//! Deeper policy (interactive repair, backup cross-checks) is post-M2.
//!
//! Discovery mirrors the storage layout documented on
//! [`atlas_storage::sqlite`](atlas_storage) — `<data_dir>/<database>/` holds
//! one directory per database, each containing `<table>/p000.sqlite`
//! partitions — so databases are enumerated from the filesystem while table
//! *schemas* always come from the engine trait itself (`Engine::scan`),
//! never from reading SQLite files directly. Since B13.5 the directory
//! components are percent-encoded forms of the logical names; discovery
//! decodes them here ([`decode_storage_name`]).
//!
//! Milestone: 2.10, 2.14 (batch B10).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use atlas_catalog::model::{Catalog, ColumnDef, TableDef};
use atlas_catalog::reconcile::{ReconcileMode, reconcile};
use atlas_catalog::{Error as CatalogError, persist};
use atlas_storage::engine::{Engine, TableSchema};
use atlas_storage::{decode_name, encode_name};

use crate::{Error, Result};

/// File name of a managed table's first partition inside its table
/// directory. Mirrors the storage backend's documented layout constant
/// (`atlas_storage::sqlite`, M2 = exactly one partition per table).
const PARTITION_FILE: &str = "p000.sqlite";

/// What one startup reconciliation pass did, for logging and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReconciliationSummary {
    /// Logical databases examined (disk ∪ catalog).
    pub databases: usize,
    /// Engine-only tables registered into the projection.
    pub registered: usize,
    /// Stale projection rows dropped (table absent from the engine).
    pub dropped: usize,
    /// Drifted projections replaced with the engine definition.
    pub adopted: usize,
}

impl ReconciliationSummary {
    /// True when no drift was repaired.
    pub fn is_clean(&self) -> bool {
        self.registered == 0 && self.dropped == 0 && self.adopted == 0
    }
}

/// Runs startup reconciliation for `data_dir` and persists any repairs.
///
/// Fails fast (per config conventions) when engine truth cannot be read —
/// an unreadable partition means the node must not serve until investigated.
pub(crate) fn run(
    data_dir: &Path,
    engine: &mut dyn Engine,
    catalog: &mut Catalog,
) -> Result<ReconciliationSummary> {
    let mut summary = ReconciliationSummary::default();

    // Union of databases seen on disk and known to the projection; sorted
    // for deterministic logs across runs.
    let mut databases: Vec<String> = disk_databases(data_dir);
    for db in catalog.list_databases() {
        if !databases.iter().any(|d| d == db) {
            databases.push(db.to_string());
        }
    }
    summary.databases = databases.len();
    let mut dirty = false;

    for db in &databases {
        // Engine truth: every on-disk table's authoritative schema, read
        // through the engine trait. `created_at` is not an engine fact; it
        // is inherited from the existing projection row when present so a
        // mere restart never reports spurious schema "changes".
        let mut engine_tables = Vec::new();
        for name in disk_tables(data_dir, db) {
            let schema = engine_schema(engine, db, &name)?;
            let created_at = catalog
                .database(db)
                .and_then(|d| d.table(&name))
                .map(|t| t.created_at)
                .ok()
                .unwrap_or_else(unix_now);
            engine_tables.push(table_def_from_schema(&name, &schema, created_at));
        }

        let report = reconcile(catalog, db, engine_tables.clone(), ReconcileMode::Startup);
        if report.is_empty() {
            continue;
        }

        // Policy (documented at module level): adopt engine truth.
        let by_name: BTreeMap<String, TableDef> = engine_tables
            .into_iter()
            .map(|t| (t.name.clone(), t))
            .collect();

        if !report.engine_only.is_empty() {
            // The projection may not know the database yet even though its
            // directory exists (empty databases are only recorded once they
            // gain a table).
            match catalog.create_database(db) {
                Ok(()) | Err(CatalogError::DuplicateDatabase(_)) => {}
                Err(e) => return Err(Error::Catalog(e.to_string())),
            }
        }
        for name in &report.engine_only {
            let def = by_name
                .get(name)
                .expect("engine_only names come from engine_tables");
            catalog
                .create_table(db, def.clone())
                .map_err(|e| Error::Catalog(e.to_string()))?;
            summary.registered += 1;
        }
        for name in &report.catalog_only {
            // Engine has no such table: drop the stale projection row
            // (crash-after-catalog-write direction of ADR-0009 §3).
            catalog
                .drop_table(db, name)
                .map_err(|e| Error::Catalog(e.to_string()))?;
            summary.dropped += 1;
        }
        for change in &report.changed {
            catalog
                .drop_table(db, &change.table)
                .map_err(|e| Error::Catalog(e.to_string()))?;
            let mut def = change.engine.clone();
            def.created_at = change.catalog.created_at; // creation time is preserved metadata
            catalog
                .create_table(db, def)
                .map_err(|e| Error::Catalog(e.to_string()))?;
            summary.adopted += 1;
        }
        dirty = true;

        tracing::info!(
            database = %db,
            registered = report.engine_only.len(),
            dropped = report.catalog_only.len(),
            adopted = report.changed.len(),
            "startup reconciliation: adopted engine truth for managed tables"
        );
    }

    if dirty {
        persist::store(data_dir, catalog).map_err(|e| Error::Catalog(e.to_string()))?;
    }
    Ok(summary)
}

/// Databases = direct subdirectories of `data_dir` whose names decode to
/// engine-owned logical names (percent-encoding, B13.5). Names that do not
/// decode are foreign to this node and skipped, mirroring the engine's own
/// discovery (same shared `decode_name` seam — no mirrored constants since
/// B13.5). Returns LOGICAL names.
fn disk_databases(data_dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir()
                && let Some(dir) = entry.file_name().to_str()
                && let Some(name) = decode_name(dir)
            {
                names.push(name);
            }
        }
    }
    names.sort();
    names
}

/// Tables of `db` = subdirectories holding a first partition file, again
/// mirroring the engine's discovery rule (foreign names skipped). Returns
/// LOGICAL names; `db` is the logical database name and its directory
/// carries the encoded form (B13.5).
fn disk_tables(data_dir: &Path, db: &str) -> Vec<String> {
    // A name the engine would reject cannot have a directory, so treat
    // encoding failure as "no tables".
    let Ok(db_dir) = encode_name(db) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(data_dir.join(db_dir)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && path.join(PARTITION_FILE).is_file()
                && let Some(dir) = entry.file_name().to_str()
                && let Some(name) = decode_name(dir)
            {
                names.push(name);
            }
        }
    }
    names.sort();
    names
}

/// Reads a table's authoritative schema through the engine trait (never by
/// touching the SQLite file directly — the engine owns its format).
fn engine_schema(engine: &mut dyn Engine, db: &str, table: &str) -> Result<TableSchema> {
    // The scan source owns its connection; dropping it closes the read.
    let source = engine
        .scan(db, table, None)
        .map_err(|e| Error::Storage(e.to_string()))?;
    Ok(TableSchema {
        columns: source.schema().to_vec(),
    })
}

/// Projects an engine schema onto a catalog [`TableDef`] (the reconciled
/// projection shape). Shared with the CREATE TABLE path in
/// [`crate::executor`] so both write the same projection.
///
/// `rowid_alias` follows SQLite's rule: exactly one single-column PRIMARY
/// KEY declared plain `INTEGER` aliases the rowid. `created_at` is not an
/// engine fact — callers inherit it from any existing projection row.
pub(crate) fn table_def_from_schema(name: &str, schema: &TableSchema, created_at: i64) -> TableDef {
    let pk_count = schema.columns.iter().filter(|c| c.primary_key).count();
    TableDef {
        name: name.to_owned(),
        created_at,
        columns: schema
            .columns
            .iter()
            .map(|c| ColumnDef {
                name: c.name.clone(),
                affinity: c.affinity,
                not_null: c.not_null,
                primary_key: c.primary_key,
                default_sql: c.default_sql.clone(),
                rowid_alias: c.primary_key
                    && pk_count == 1
                    && c.decl_type.trim().eq_ignore_ascii_case("INTEGER"),
            })
            .collect(),
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_storage::engine::Column;
    use atlas_storage::sqlite::SqliteEngine;

    /// Builds a real engine-backed tree: `main.people(id INTEGER PRIMARY KEY, name TEXT)`
    /// plus `main.events(ts INTEGER)` under `data_dir`.
    fn seed_engine(data_dir: &Path) -> SqliteEngine {
        let mut engine = SqliteEngine::open(data_dir).unwrap();
        let people = TableSchema {
            columns: vec![
                Column {
                    name: "id".into(),
                    decl_type: "INTEGER".into(),
                    affinity: atlas_storage::value::Affinity::Integer,
                    not_null: false,
                    primary_key: true,
                    default_sql: None,
                },
                Column {
                    name: "name".into(),
                    decl_type: "TEXT".into(),
                    affinity: atlas_storage::value::Affinity::Text,
                    not_null: false,
                    primary_key: false,
                    default_sql: None,
                },
            ],
        };
        let events = TableSchema {
            columns: vec![Column {
                name: "ts".into(),
                decl_type: "INTEGER".into(),
                default_sql: None,
                affinity: atlas_storage::value::Affinity::Integer,
                not_null: false,
                primary_key: false,
            }],
        };
        engine.create_table("main", "people", &people).unwrap();
        engine.create_table("main", "events", &events).unwrap();
        engine
    }

    #[test]
    fn clean_tree_needs_no_repairs_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = SqliteEngine::open(dir.path()).unwrap();
        let mut catalog = Catalog::new();

        // An empty data dir holds no databases: nothing to reconcile, and
        // nothing worth persisting either.
        let summary = run(dir.path(), &mut engine, &mut catalog).unwrap();
        assert!(summary.is_clean());
        assert_eq!(summary.databases, 0);
        assert!(!dir.path().join(persist::CATALOG_FILE).exists());
    }

    /// A projection already in sync with the engine reports no drift and
    /// leaves the persisted file untouched (idempotent startup).
    #[test]
    fn synced_projection_stays_clean_and_unrewritten() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = seed_engine(dir.path());
        let mut catalog = Catalog::new();

        // First boot adopts the engine truth into an empty projection.
        let summary = run(dir.path(), &mut engine, &mut catalog).unwrap();
        assert_eq!(summary.registered, 2);

        // Second boot sees no drift and rewrites nothing (mtime unchanged).
        let before = std::fs::read(dir.path().join(persist::CATALOG_FILE)).unwrap();
        let summary = run(dir.path(), &mut engine, &mut catalog).unwrap();
        assert!(summary.is_clean());
        assert_eq!(summary.databases, 1);
        let after = std::fs::read(dir.path().join(persist::CATALOG_FILE)).unwrap();
        assert_eq!(before, after, "clean reconciliation must not rewrite");
    }

    /// Crash-between-phases, engine-ahead direction: committed tables absent
    /// from the projection are registered and persisted.
    #[test]
    fn registers_engine_only_tables_and_persists_projection() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = seed_engine(dir.path());
        let mut catalog = Catalog::new();

        let summary = run(dir.path(), &mut engine, &mut catalog).unwrap();
        assert_eq!(summary.registered, 2);

        let reloaded = persist::load(dir.path()).unwrap();
        let people = reloaded.database("main").unwrap().table("people").unwrap();
        assert_eq!(people.list_columns(), vec!["id", "name"]);
        assert!(people.column("id").unwrap().rowid_alias);
        assert!(!people.column("name").unwrap().rowid_alias);
    }

    /// Crash-between-phases, catalog-ahead direction: projection rows whose
    /// partitions vanished are dropped; the database record itself survives
    /// (catalog-authoritative per ADR-0009 §2).
    #[test]
    fn drops_stale_projection_rows_but_keeps_database_record() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut engine = seed_engine(dir.path());
            let mut catalog = Catalog::new();
            run(dir.path(), &mut engine, &mut catalog).unwrap();
        }
        // Simulate losing both engine partitions behind the projection's back.
        fs::remove_dir_all(dir.path().join("main").join("people")).unwrap();
        fs::remove_dir_all(dir.path().join("main").join("events")).unwrap();

        let mut engine = SqliteEngine::open(dir.path()).unwrap();
        let mut catalog = persist::load(dir.path()).unwrap();
        assert!(catalog.database("main").unwrap().list_tables().len() == 2);

        let summary = run(dir.path(), &mut engine, &mut catalog).unwrap();
        assert_eq!(summary.dropped, 2);
        let main = catalog.database("main").unwrap();
        assert!(main.list_tables().is_empty(), "tables dropped");
        assert!(
            persist::load(dir.path()).unwrap().database("main").is_ok(),
            "database record survives"
        );
    }

    /// Schema drift adopts the engine definition while preserving the
    /// projection's original `created_at`.
    #[test]
    fn adopts_engine_schema_on_drift_preserving_created_at() {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::new();
        catalog.create_database("main").unwrap();
        catalog
            .create_table(
                "main",
                TableDef {
                    name: "people".to_string(),
                    created_at: 1234,
                    columns: vec![ColumnDef {
                        name: "old_col".to_string(),
                        affinity: atlas_storage::value::Affinity::Blob,
                        not_null: false,
                        primary_key: false,
                        rowid_alias: false,
                        default_sql: None,
                    }],
                },
            )
            .unwrap();
        persist::store(dir.path(), &catalog).unwrap();

        // Engine holds the drifted truth.
        fs::create_dir_all(dir.path().join("main")).unwrap();
        let mut engine = SqliteEngine::open(dir.path()).unwrap();
        engine
            .create_table(
                "main",
                "people",
                &TableSchema {
                    columns: vec![Column {
                        name: "id".into(),
                        decl_type: "INTEGER".into(),
                        default_sql: None,
                        affinity: atlas_storage::value::Affinity::Integer,
                        not_null: true,
                        primary_key: true,
                    }],
                },
            )
            .unwrap();

        let mut catalog = persist::load(dir.path()).unwrap();
        let summary = run(dir.path(), &mut engine, &mut catalog).unwrap();
        assert_eq!(summary.adopted, 1);
        let persisted = persist::load(dir.path()).unwrap();
        let people = persisted.database("main").unwrap().table("people").unwrap();
        assert_eq!(people.list_columns(), vec!["id"]);
        assert_eq!(people.created_at, 1234, "creation time preserved");
    }

    /// Foreign directories (names outside the storage charset or without a
    /// first partition) are invisible to reconciliation.
    #[test]
    fn ignores_foreign_directories() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("not a db")).unwrap();
        fs::create_dir_all(dir.path().join("main")).unwrap();
        fs::create_dir_all(dir.path().join("main").join("junk dir")).unwrap();
        fs::write(
            dir.path()
                .join("main")
                .join("junk dir")
                .join("other.sqlite"),
            b"",
        )
        .unwrap();

        let mut engine = SqliteEngine::open(dir.path()).unwrap();
        let mut catalog = Catalog::new();
        let summary = run(dir.path(), &mut engine, &mut catalog).unwrap();
        // Only "main" counts as a database, and it holds no valid tables.
        assert_eq!(summary.databases, 1);
        assert!(summary.is_clean());
    }
}
