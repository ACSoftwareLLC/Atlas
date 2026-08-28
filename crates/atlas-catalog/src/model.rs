//! In-memory catalog model (databases → tables → columns).
//!
//! Milestone 2.10 / batch B6 defines the first persisted catalog.
//! Per ADR-0009, managed-table *schema* is authoritative in the engine;
//! the catalog holds a reconciled projection (this crate provides a pure
//! reconciliation seam in `reconcile.rs`). Mutating APIs take `&mut self`
//! (no interior mutability); callers serialize catalog access.

use std::collections::BTreeMap;

use atlas_storage::value::Affinity;

use crate::error::{Error, Result};

/// Root catalog: the set of databases known to this node.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Catalog {
    /// Databases by name.
    pub databases: BTreeMap<String, Database>,
}

impl Catalog {
    /// Creates an empty catalog.
    pub fn new() -> Self {
        Self {
            databases: BTreeMap::new(),
        }
    }

    /// Returns true if there are no databases.
    pub fn is_empty(&self) -> bool {
        self.databases.is_empty()
    }

    /// Lists all database names in lexicographic order.
    pub fn list_databases(&self) -> Vec<&str> {
        self.databases.keys().map(|s| s.as_str()).collect()
    }

    /// Inserts a new database.
    pub fn create_database(&mut self, name: impl Into<String>) -> Result<()> {
        let name = name.into();
        validate_name(&name)?;
        // Case-insensitive duplicate detection per SQLite (milestone 3.4).
        if let Some(existing) = self
            .databases
            .keys()
            .find(|k| k.eq_ignore_ascii_case(&name))
        {
            return Err(Error::DuplicateDatabase(existing.clone()));
        }
        self.databases.insert(name.clone(), Database::new(name));
        Ok(())
    }

    /// Drops a database and all tables within it.
    ///
    /// Case-insensitive lookup per milestone 3.4.
    pub fn drop_database(&mut self, name: &str) -> Result<Database> {
        let folded = name.to_ascii_lowercase();
        let key = self
            .databases
            .keys()
            .find(|k| k.to_ascii_lowercase() == folded)
            .cloned()
            .ok_or_else(|| Error::DatabaseNotFound(name.to_owned()))?;
        self.databases
            .remove(&key)
            .ok_or_else(|| Error::DatabaseNotFound(name.to_owned()))
    }

    /// Returns a reference to a database.
    ///
    /// Case-insensitive lookup per milestone 3.4.
    pub fn database(&self, name: &str) -> Result<&Database> {
        let folded = name.to_ascii_lowercase();
        self.databases
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == folded)
            .map(|(_, v)| v)
            .ok_or_else(|| Error::DatabaseNotFound(name.to_owned()))
    }

    /// Returns a mutable reference to a database.
    ///
    /// Case-insensitive lookup per milestone 3.4.
    pub fn database_mut(&mut self, name: &str) -> Result<&mut Database> {
        let folded = name.to_ascii_lowercase();
        let key = self
            .databases
            .keys()
            .find(|k| k.to_ascii_lowercase() == folded)
            .cloned()
            .ok_or_else(|| Error::DatabaseNotFound(name.to_owned()))?;
        self.databases
            .get_mut(&key)
            .ok_or_else(|| Error::DatabaseNotFound(name.to_owned()))
    }

    /// Creates a table in an existing database.
    pub fn create_table(&mut self, db: &str, table: TableDef) -> Result<()> {
        self.database_mut(db)?.create_table(table)
    }

    /// Drops a table from an existing database.
    pub fn drop_table(&mut self, db: &str, table: &str) -> Result<TableDef> {
        self.database_mut(db)?.drop_table(table)
    }
}

impl Default for Catalog {
    fn default() -> Self {
        Self::new()
    }
}

/// A database namespace containing tables.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Database {
    /// Database name.
    pub name: String,
    /// Tables by name.
    pub tables: BTreeMap<String, TableDef>,
}

impl Database {
    /// Creates an empty database record.
    pub fn new(name: String) -> Self {
        Self {
            name,
            tables: BTreeMap::new(),
        }
    }

    /// Lists all table names in lexicographic order.
    pub fn list_tables(&self) -> Vec<&str> {
        self.tables.keys().map(|s| s.as_str()).collect()
    }

    /// Returns a reference to a table.
    ///
    /// Identifier matching is ASCII case-insensitive, matching SQLite
    /// (milestone 3.4): a hit on any case-variant spelling returns the
    /// table stored under its declared spelling.
    pub fn table(&self, name: &str) -> Result<&TableDef> {
        let folded = name.to_ascii_lowercase();
        self.tables
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == folded)
            .map(|(_, v)| v)
            .ok_or_else(|| Error::TableNotFound(name.to_owned()))
    }

    /// Creates a table in this database.
    ///
    /// Duplicate detection is ASCII case-insensitive per SQLite
    /// (milestone 3.4): `case_t` collides with an existing `CASE_T`.
    pub fn create_table(&mut self, table: TableDef) -> Result<()> {
        validate_name(&table.name)?;
        if let Some(existing) = self
            .tables
            .keys()
            .find(|k| k.eq_ignore_ascii_case(&table.name))
        {
            return Err(Error::DuplicateTable(existing.clone()));
        }
        table.validate()?;
        self.tables.insert(table.name.clone(), table);
        Ok(())
    }

    /// Drops a table from this database.
    ///
    /// Case-insensitive lookup per milestone 3.4; removes and returns
    /// the entry stored under its declared spelling.
    pub fn drop_table(&mut self, table: &str) -> Result<TableDef> {
        let folded = table.to_ascii_lowercase();
        let key = self
            .tables
            .keys()
            .find(|k| k.to_ascii_lowercase() == folded)
            .cloned()
            .ok_or_else(|| Error::TableNotFound(table.to_owned()))?;
        self.tables
            .remove(&key)
            .ok_or_else(|| Error::TableNotFound(table.to_owned()))
    }
}

/// A managed table definition projection.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TableDef {
    /// Table name.
    pub name: String,
    /// Column definitions in the engine's order.
    pub columns: Vec<ColumnDef>,
    /// Creation time as a unix timestamp (seconds).
    pub created_at: i64,
}

impl TableDef {
    /// Validates a table definition.
    pub fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        if self.columns.is_empty() {
            return Err(Error::InvalidName(format!(
                "table has no columns: {}",
                self.name
            )));
        }

        let mut seen = std::collections::BTreeSet::new();
        for col in &self.columns {
            col.validate()?;
            if !seen.insert(col.name.as_str()) {
                return Err(Error::DuplicateColumn(col.name.clone()));
            }
        }
        Ok(())
    }

    /// Lists column names in their defined order.
    pub fn list_columns(&self) -> Vec<&str> {
        self.columns.iter().map(|c| c.name.as_str()).collect()
    }

    /// Returns a reference to a column.
    pub fn column(&self, name: &str) -> Result<&ColumnDef> {
        self.columns
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| Error::ColumnNotFound(name.to_owned()))
    }
}

/// Column definition.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ColumnDef {
    /// Column name.
    pub name: String,
    /// SQLite affinity.
    pub affinity: Affinity,
    /// NOT NULL constraint.
    pub not_null: bool,
    /// PRIMARY KEY constraint.
    pub primary_key: bool,
    /// Whether this column is an alias of the table's rowid (SQLite's
    /// `INTEGER PRIMARY KEY`).
    pub rowid_alias: bool,
    /// Canonical SQL text of the column's `DEFAULT` expression, when
    /// declared (mirrors the engine schema; milestone 3.11 preview, B13).
    /// `#[serde(default)]` keeps catalogs persisted by pre-B13 builds
    /// (which lack the key) loadable — reconciliation adopts engine truth
    /// after load per ADR-0009.
    #[serde(default)]
    pub default_sql: Option<String>,
}

impl ColumnDef {
    /// Validates a column definition.
    pub fn validate(&self) -> Result<()> {
        validate_name(&self.name)
    }
}

fn validate_name(name: &str) -> Result<()> {
    // B13.5: the catalog is a *projection* of engine truth (ADR-0009 §2),
    // so its name policy mirrors the engine's logical-name policy exactly
    // — anything the engine can hold, the projection must be able to hold
    // (percent-encoding made path safety the encoder's job, B13 ruling
    // Option A). One shared validator via `atlas_storage` keeps catalog
    // ⊆ engine in lockstep; B6's conservative ASCII charset existed for
    // path safety and migrated with it.
    atlas_storage::validate_logical_name(name).map_err(|_| Error::InvalidName(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_def() -> TableDef {
        TableDef {
            name: "t".to_string(),
            columns: vec![
                ColumnDef {
                    name: "id".to_string(),
                    affinity: Affinity::Integer,
                    not_null: true,
                    primary_key: true,
                    rowid_alias: true,
                    default_sql: None,
                },
                ColumnDef {
                    name: "name".to_string(),
                    affinity: Affinity::Text,
                    not_null: false,
                    primary_key: false,
                    rowid_alias: false,
                    default_sql: None,
                },
            ],
            created_at: 123,
        }
    }

    #[test]
    fn create_database_duplicate_rejected() {
        let mut c = Catalog::new();
        c.create_database("main").unwrap();
        let err = c.create_database("main").unwrap_err();
        assert!(matches!(err, Error::DuplicateDatabase(_)));
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0001));
    }

    #[test]
    fn create_table_duplicate_rejected() {
        let mut c = Catalog::new();
        c.create_database("main").unwrap();
        c.create_table("main", table_def()).unwrap();
        let err = c.create_table("main", table_def()).unwrap_err();
        assert!(matches!(err, Error::DuplicateTable(_)));
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0002));
    }

    #[test]
    fn table_duplicate_columns_rejected() {
        let mut t = table_def();
        t.columns.push(t.columns[0].clone());
        let err = t.validate().unwrap_err();
        assert!(matches!(err, Error::DuplicateColumn(_)));
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0003));
    }
}
