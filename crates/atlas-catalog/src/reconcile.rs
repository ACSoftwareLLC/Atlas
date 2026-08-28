//! Reconciliation seam between engine truth and the catalog projection.
//!
//! Per ADR-0009, managed-table schema is authoritative in the engine.
//! Batch B6 does not call the engine; instead it models reconciliation as
//! a pure diff between:
//!
//! - `engine_tables`: table definitions read from the engine (truth)
//! - `catalog_tables`: the persisted projection
//!
//! The decision of what to do with this report (adopt, drop, error) is
//! owned by later batches (B10, DDL ordering and orchestration).

use std::collections::BTreeMap;

use crate::model::{Catalog, TableDef};

/// How to interpret drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileMode {
    /// Reconciliation runs at startup to detect crash-between-phases drift.
    Startup,
    /// Reconciliation runs after a DDL statement to refresh the projection.
    PostDdl,
}

/// Diff output for reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciliationReport {
    /// Tables present in the engine but missing from the catalog projection.
    pub engine_only: Vec<String>,
    /// Tables present in the catalog projection but missing from the engine.
    pub catalog_only: Vec<String>,
    /// Tables present in both but with schema drift.
    pub changed: Vec<TableChange>,
    /// The mode this report was generated under.
    pub mode: ReconcileMode,
}

impl ReconciliationReport {
    /// Returns true if there is no drift.
    pub fn is_empty(&self) -> bool {
        self.engine_only.is_empty() && self.catalog_only.is_empty() && self.changed.is_empty()
    }
}

/// A table present in both sources but with a non-equal definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableChange {
    /// Table name.
    pub table: String,
    /// Catalog projection's definition.
    pub catalog: TableDef,
    /// Engine's authoritative definition.
    pub engine: TableDef,
}

/// Produces a reconciliation report.
///
/// `db` is the database name being reconciled.
pub fn reconcile(
    catalog: &Catalog,
    db: &str,
    engine_tables: Vec<TableDef>,
    mode: ReconcileMode,
) -> ReconciliationReport {
    let mut report = ReconciliationReport {
        engine_only: Vec::new(),
        catalog_only: Vec::new(),
        changed: Vec::new(),
        mode,
    };

    let engine_map: BTreeMap<String, TableDef> = engine_tables
        .into_iter()
        .map(|t| (t.name.clone(), t))
        .collect();

    let catalog_map: BTreeMap<String, TableDef> = catalog
        .databases
        .get(db)
        .map(|d| d.tables.clone())
        .unwrap_or_default();

    for (name, engine_def) in &engine_map {
        match catalog_map.get(name) {
            None => report.engine_only.push(name.clone()),
            Some(catalog_def) => {
                if catalog_def != engine_def {
                    report.changed.push(TableChange {
                        table: name.clone(),
                        catalog: catalog_def.clone(),
                        engine: engine_def.clone(),
                    });
                }
            }
        }
    }

    for name in catalog_map.keys() {
        if !engine_map.contains_key(name) {
            report.catalog_only.push(name.clone());
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_storage::value::Affinity;

    use crate::model::{Catalog, ColumnDef, TableDef};

    fn table(name: &str, cols: Vec<(&str, Affinity)>) -> TableDef {
        TableDef {
            name: name.to_string(),
            created_at: 0,
            columns: cols
                .into_iter()
                .map(|(n, a)| ColumnDef {
                    name: n.to_string(),
                    affinity: a,
                    not_null: false,
                    primary_key: false,
                    rowid_alias: false,

                    default_sql: None,
                })
                .collect(),
        }
    }

    #[test]
    fn engine_ahead_of_catalog_is_reported() {
        let mut c = Catalog::new();
        c.create_database("main").unwrap();

        let r = reconcile(
            &c,
            "main",
            vec![table("t", vec![("id", Affinity::Integer)])],
            ReconcileMode::Startup,
        );
        assert_eq!(r.engine_only, vec!["t".to_string()]);
        assert!(r.catalog_only.is_empty());
        assert!(r.changed.is_empty());
    }

    #[test]
    fn catalog_ahead_of_engine_crash_between_phases_is_reported() {
        let mut c = Catalog::new();
        c.create_database("main").unwrap();
        c.create_table("main", table("t", vec![("id", Affinity::Integer)]))
            .unwrap();

        // Simulate crash-after-catalog-write where the engine lost/never committed the table.
        let r = reconcile(&c, "main", vec![], ReconcileMode::Startup);
        assert!(r.engine_only.is_empty());
        assert_eq!(r.catalog_only, vec!["t".to_string()]);
        assert!(r.changed.is_empty());
    }

    #[test]
    fn changed_schema_is_reported() {
        let mut c = Catalog::new();
        c.create_database("main").unwrap();
        c.create_table("main", table("t", vec![("id", Affinity::Integer)]))
            .unwrap();

        let r = reconcile(
            &c,
            "main",
            vec![table("t", vec![("id", Affinity::Text)])],
            ReconcileMode::PostDdl,
        );
        assert!(r.engine_only.is_empty());
        assert!(r.catalog_only.is_empty());
        assert_eq!(r.changed.len(), 1);
        assert_eq!(r.changed[0].table, "t");
    }
}
