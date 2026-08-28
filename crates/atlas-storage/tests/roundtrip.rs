//! Trait-level round-trip tests for `atlas-storage` (B3 DoD).
//!
//! Exercises [`Engine`] against real SQLite files: create table, batch
//! insert (auto + explicit rowids), predicate scan across many batches,
//! snapshot reads, SQL passthrough, reopen after engine drop, and drop/
//! recreate lifecycle. Complements the unit tests inside the crate by
//! driving only the public API, as a consumer crate would.
//!
//! Milestones: 2.1, 2.5; durability half of 2.14.

use atlas_storage::{
    Affinity, Cmp, Column, Engine, InputRow, Predicate, RowSource, Snapshot, SqliteEngine,
    TableSchema,
};

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

/// Hand-rolled temp dir (no dev-dependencies): unique per test invocation,
/// removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("atlas-b3-it-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp root");
        TempDir(path)
    }

    fn data(&self) -> PathBuf {
        self.0.join("data")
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

fn schema(cols: &[Column]) -> TableSchema {
    TableSchema {
        columns: cols.to_vec(),
    }
}

fn row(values: Vec<atlas_storage::Value>) -> InputRow {
    InputRow {
        rowid: None,
        values,
    }
}

fn drain(source: &mut dyn RowSource) -> Vec<Vec<atlas_storage::Value>> {
    let mut out = Vec::new();
    while let Some(batch) = source.next_batch().expect("next_batch") {
        out.extend(batch.rows);
    }
    out
}

/// Full DoD round trip on real files: create → batch insert → predicate
/// scan → reopen after drop of the engine handle → drop table.
#[test]
fn full_round_trip_create_insert_scan_reopen_drop() {
    let tmp = TempDir::new("full");
    let mut engine = SqliteEngine::open(tmp.data()).expect("open");

    engine
        .create_table(
            "metrics",
            "readings",
            &schema(&[
                col("batch_no", "INTEGER NOT NULL"),
                col("seq", "INTEGER"),
                col("site", "TEXT"),
            ]),
        )
        .expect("create readings");

    // Two tables so the passthrough can join across attached partitions.
    engine
        .create_table(
            "metrics",
            "sites",
            &schema(&[col("name", "TEXT"), col("region", "TEXT")]),
        )
        .expect("create sites");

    // Insert 700 rows: three 256-row keyset batches plus remainder.
    const N: i64 = 700;
    let rows: Vec<InputRow> = (0..N)
        .map(|i| {
            row(vec![
                atlas_storage::Value::Integer(i / 10),
                atlas_storage::Value::Integer(i),
                atlas_storage::Value::Text(format!("site-{}", i % 5)),
            ])
        })
        .collect();
    assert_eq!(
        engine
            .insert_batch("metrics", "readings", &rows)
            .expect("insert"),
        N as usize
    );

    engine
        .insert_batch(
            "metrics",
            "sites",
            &[
                row(vec![
                    atlas_storage::Value::Text("site-0".into()),
                    atlas_storage::Value::Text("eu".into()),
                ]),
                row(vec![
                    atlas_storage::Value::Text("site-1".into()),
                    atlas_storage::Value::Text("us".into()),
                ]),
                row(vec![
                    atlas_storage::Value::Text("site-2".into()),
                    atlas_storage::Value::Text("eu".into()),
                ]),
                row(vec![
                    atlas_storage::Value::Text("site-3".into()),
                    atlas_storage::Value::Text("ap".into()),
                ]),
                row(vec![
                    atlas_storage::Value::Text("site-4".into()),
                    atlas_storage::Value::Text("us".into()),
                ]),
            ],
        )
        .expect("insert sites");

    // Predicate scan: (batch_no >= 30 AND site <> 'site-3') OR seq < 5.
    let pred = Predicate::or(
        Predicate::and(
            Predicate::cmp(0, Cmp::Ge, 30_i64),
            Predicate::cmp(2, Cmp::Ne, "site-3"),
        ),
        Predicate::cmp(1, Cmp::Lt, 5_i64),
    );
    let expected = rows
        .iter()
        .filter(|r| {
            let b = match r.values[0] {
                atlas_storage::Value::Integer(v) => v,
                _ => panic!("integer column"),
            };
            let s = match &r.values[2] {
                atlas_storage::Value::Text(s) => s.as_str(),
                _ => panic!("text column"),
            };
            let q = match r.values[1] {
                atlas_storage::Value::Integer(v) => v,
                _ => panic!("integer column"),
            };
            (b >= 30 && s != "site-3") || q < 5
        })
        .count();
    {
        let mut scan = engine
            .scan("metrics", "readings", Some(&pred))
            .expect("scan");
        assert_eq!(drain(scan.as_mut()).len(), expected);
    }

    // Snapshot sees a stable cut while writes continue (ADR-0003).
    let mut snap: Snapshot = engine.snapshot("metrics", "readings").expect("snapshot");
    engine
        .insert_batch(
            "metrics",
            "readings",
            &[row(vec![
                atlas_storage::Value::Integer(999),
                atlas_storage::Value::Integer(9999),
                atlas_storage::Value::Text("late".into()),
            ])],
        )
        .expect("post-snapshot insert");
    assert_eq!(drain(&mut snap).len(), N as usize);

    // Passthrough: aggregate + join across the two attached partitions.
    let result = engine
        .query_sql(
            "metrics",
            "SELECT s.region, COUNT(*) AS n FROM readings r \
             JOIN sites s ON s.name = r.site \
             WHERE r.batch_no >= 69 GROUP BY s.region ORDER BY s.region",
        )
        .expect("passthrough join");
    let region_of = |i: i64| match i % 5 {
        0 | 2 => "eu",
        1 | 4 => "us",
        _ => "ap",
    };
    let mut want: BTreeMap<&str, i64> = BTreeMap::new();
    for i in 690..700 {
        *want.entry(region_of(i)).or_insert(0) += 1;
    }
    let got: Vec<(String, i64)> = result
        .rows
        .iter()
        .map(|r| {
            (
                match &r[0] {
                    atlas_storage::Value::Text(s) => s.clone(),
                    _ => panic!("region text"),
                },
                match r[1] {
                    atlas_storage::Value::Integer(n) => n,
                    _ => panic!("count integer"),
                },
            )
        })
        .collect();
    let want: Vec<(String, i64)> = want.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    assert_eq!(got, want);

    // Reopen after the engine handle is dropped: files are the truth.
    drop(engine);
    let mut reopened = SqliteEngine::open(tmp.data()).expect("reopen");
    {
        let mut scan = reopened.scan("metrics", "readings", None).expect("scan");
        let all = drain(scan.as_mut());
        assert_eq!(all.len(), N as usize + 1); // post-snapshot row included
        assert_eq!(
            all[N as usize][2],
            atlas_storage::Value::Text("late".into())
        );
    }

    // Drop table removes files and blocks further use; recreate is legal.
    reopened.drop_table("metrics", "sites").expect("drop sites");
    assert!(!tmp.data().join("metrics").join("sites").exists());
    assert!(reopened.scan("metrics", "sites", None).is_err());
    reopened
        .create_table(
            "metrics",
            "sites",
            &schema(&[col("name", "TEXT"), col("region", "TEXT")]),
        )
        .expect("recreate after drop");
}

/// ADR-0010 bound proven at runtime too: a boxed source moves to another
/// thread and keeps pulling (compile-time asserts live in the crate).
#[test]
fn boxed_row_source_moves_across_threads() {
    let tmp = TempDir::new("send");
    let mut engine = SqliteEngine::open(tmp.data()).expect("open");
    engine
        .create_table("d", "t", &schema(&[col("a", "INTEGER")]))
        .expect("create");
    let rows: Vec<InputRow> = (0..10)
        .map(|i| row(vec![atlas_storage::Value::Integer(i)]))
        .collect();
    engine.insert_batch("d", "t", &rows).expect("insert");

    let mut source = engine.scan("d", "t", None).expect("scan");
    let handle = thread::spawn(move || {
        let mut total = 0;
        while let Some(batch) = source.next_batch().expect("next_batch") {
            total += batch.rows.len();
        }
        total
    });
    assert_eq!(handle.join().expect("join"), 10);
}

/// Explicit rowids are honored; NULL-rowid binding autoassigns above max.
#[test]
fn explicit_rowids_and_autoassignment() {
    let tmp = TempDir::new("rowids");
    let mut engine = SqliteEngine::open(tmp.data()).expect("open");
    engine
        .create_table("d", "t", &schema(&[col("v", "INTEGER")]))
        .expect("create");
    engine
        .insert_batch(
            "d",
            "t",
            &[
                InputRow {
                    rowid: Some(100),
                    values: vec![atlas_storage::Value::Integer(1)],
                },
                InputRow {
                    rowid: None,
                    values: vec![atlas_storage::Value::Integer(2)],
                },
            ],
        )
        .expect("insert");
    let result = engine
        .query_sql("d", "SELECT rowid, v FROM t ORDER BY rowid")
        .expect("select");
    assert_eq!(
        result.rows,
        vec![
            vec![
                atlas_storage::Value::Integer(100),
                atlas_storage::Value::Integer(1)
            ],
            vec![
                atlas_storage::Value::Integer(101),
                atlas_storage::Value::Integer(2)
            ],
        ]
    );
}
