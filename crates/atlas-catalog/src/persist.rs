//! Persistence for the catalog projection.
//!
//! Batch B6 (milestone 2.10): the JSON file is the node-local catalog
//! projection governed by
//! [ADR-0009](../../../docs/adr/0009-catalog-truth-and-ddl-atomicity.md).
//!
//! The catalog is stored as JSON at `<data_dir>/catalog.json`.
//! Writes are atomic (temp file + rename) to avoid torn state; corrupt
//! persisted state fails fast with [`Error::Corrupt`].

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::model::Catalog;

/// The on-disk catalog file name.
pub const CATALOG_FILE: &str = "catalog.json";

/// Loads the catalog from `data_dir`.
///
/// Missing file returns an empty catalog.
pub fn load(data_dir: &Path) -> Result<Catalog> {
    let path = data_dir.join(CATALOG_FILE);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Catalog>(&bytes)
            .map_err(|e| Error::Corrupt(format!("{path}: {e}", path = path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Catalog::new()),
        Err(e) => Err(Error::PersistenceFailed(e)),
    }
}

/// Persists the catalog to `data_dir` using an atomic write.
pub fn store(data_dir: &Path, catalog: &Catalog) -> Result<()> {
    fs::create_dir_all(data_dir).map_err(Error::PersistenceFailed)?;

    let path = data_dir.join(CATALOG_FILE);

    let bytes = serde_json::to_vec_pretty(catalog)
        .map_err(|e| Error::Corrupt(format!("serialize catalog: {e}")))?;

    atomic_write(&path, &bytes).map_err(Error::PersistenceFailed)
}

fn atomic_write(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = tmp_path(dest);

    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }

    fs::rename(&tmp, dest)?;

    // Best-effort directory fsync for durability of rename.
    if let Some(parent) = dest.parent() {
        let dir = fs::File::open(parent)?;
        let _ = dir.sync_all();
    }

    Ok(())
}

// Deterministic temp name (`<dest>.tmp`, i.e. `catalog.json.tmp`) assumes a
// single writer per data_dir (the node process owns catalog writes); two
// concurrent writers would collide on this path.
fn tmp_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".tmp");
    PathBuf::from(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_storage::value::Affinity;

    use crate::model::{Catalog, ColumnDef, TableDef};

    fn build_catalog() -> Catalog {
        let mut c = Catalog::new();
        c.create_database("main").unwrap();
        c.create_database("analytics").unwrap();

        c.create_table(
            "main",
            TableDef {
                name: "users".to_string(),
                created_at: 1,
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
                        name: "email".to_string(),
                        affinity: Affinity::Text,
                        not_null: true,
                        primary_key: false,
                        rowid_alias: false,
                        default_sql: None,
                    },
                ],
            },
        )
        .unwrap();

        c.create_table(
            "analytics",
            TableDef {
                name: "events".to_string(),
                created_at: 2,
                columns: vec![
                    ColumnDef {
                        name: "ts".to_string(),
                        affinity: Affinity::Numeric,
                        not_null: true,
                        primary_key: false,
                        rowid_alias: false,
                        default_sql: None,
                    },
                    ColumnDef {
                        name: "kind".to_string(),
                        affinity: Affinity::Text,
                        not_null: false,
                        primary_key: false,
                        rowid_alias: false,
                        default_sql: None,
                    },
                    ColumnDef {
                        name: "value".to_string(),
                        affinity: Affinity::Real,
                        not_null: false,
                        primary_key: false,
                        rowid_alias: false,
                        default_sql: None,
                    },
                    ColumnDef {
                        name: "payload".to_string(),
                        affinity: Affinity::Blob,
                        not_null: false,
                        primary_key: false,
                        rowid_alias: false,
                        default_sql: None,
                    },
                ],
            },
        )
        .unwrap();

        c
    }

    #[test]
    fn round_trip_persist_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let c1 = build_catalog();
        store(dir.path(), &c1).unwrap();
        let c2 = load(dir.path()).unwrap();
        assert_eq!(c1, c2);
    }

    #[test]
    fn legacy_catalog_without_default_sql_loads() {
        // Pre-B13 catalogs lack ColumnDef.default_sql entirely; the
        // #[serde(default)] on that field must keep them loadable so
        // startup reconciliation (ADR-0009) can adopt engine truth
        // instead of failing at persist::load (review B13-I1).
        let dir = tempfile::tempdir().unwrap();
        let c1 = build_catalog();
        store(dir.path(), &c1).unwrap();
        let path = dir.path().join(CATALOG_FILE);
        let text = fs::read_to_string(&path).unwrap();
        // Strip every serialized default_sql entry; with all defaults
        // unset it is the LAST key on each column object, so the
        // serialized form is `"rowid_alias": X,\n"default_sql": null` —
        // remove the pair including the preceding comma.
        let legacy = text.replace(",\n              \"default_sql\": null", "");
        assert_ne!(&legacy, &text, "expected serialized defaults to strip");
        fs::write(&path, legacy).unwrap();
        let c2 = load(dir.path()).unwrap();
        assert_eq!(c1, c2);
    }

    #[test]
    fn failed_write_leaves_previous_catalog_intact() {
        let dir = tempfile::tempdir().unwrap();
        let c1 = build_catalog();
        store(dir.path(), &c1).unwrap();
        let original = fs::read(dir.path().join(CATALOG_FILE)).unwrap();

        // Block the deterministic temp path (`catalog.json.tmp`) with a
        // directory so `atomic_write` fails opening its temp file. Unlike
        // permission tricks this fails even when tests run as root.
        fs::create_dir(dir.path().join("catalog.json.tmp")).unwrap();

        let mut c2 = build_catalog();
        c2.drop_database("analytics").unwrap();
        let err = store(dir.path(), &c2).unwrap_err();
        assert!(matches!(err, Error::PersistenceFailed(_)));

        // Old bytes survive untouched and still load as the original catalog.
        assert_eq!(fs::read(dir.path().join(CATALOG_FILE)).unwrap(), original);
        assert_eq!(load(dir.path()).unwrap(), c1);
    }

    #[test]
    fn corrupt_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.path().join(CATALOG_FILE), b"{not json").unwrap();
        let err = load(dir.path()).unwrap_err();
        assert!(matches!(err, Error::Corrupt(_)));
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0009));
    }
}
