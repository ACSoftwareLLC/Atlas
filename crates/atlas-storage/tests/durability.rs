//! Kill-9 durability test at engine level (B3 DoD; feeds milestone 2.16).
//!
//! A child process loads batches into a real SQLite-backed engine; the
//! parent `kill -9`s it mid-load and reopens the data directory. The
//! marker/commit protocol is controlled entirely by this test: the child
//! writes a filesystem marker **only after** [`Engine::insert_batch`]
//! returns (which is only after the commit is durable under WAL +
//! `synchronous=FULL`, per ADR-0003 / the durability half of step 2.14).
//!
//! Assertions after the kill:
//! - every marked batch is fully present (all rows),
//! - the in-flight batch is absent-or-complete — never partial,
//! - no batch beyond the in-flight one exists.
//!
//! Unix-only: relies on `SIGKILL` semantics via `std::process::Child::kill`.
//! The child runs as a re-invocation of this same test binary with an env
//! gate, so no extra binary or manifest target is needed.

use atlas_storage::{Engine, InputRow, Predicate, SqliteEngine};

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Rows per inserted batch.
const BATCH_ROWS: i64 = 25;
/// Upper bound on child batches; the kill normally lands far earlier.
const CHILD_MAX_BATCHES: i64 = 400;
/// Marker file prefix inside the markers dir; `done_<n>` = batch n durable.
const MARKER_PREFIX: &str = "done_";

fn env_data() -> String {
    "ATLAS_B3_DURABILITY_DATA".to_string()
}

fn env_markers() -> String {
    "ATLAS_B3_DURABILITY_MARKERS".to_string()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("atlas-b3-dur-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp root");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn schema_batches() -> atlas_storage::TableSchema {
    let col = |name: &str| atlas_storage::Column {
        name: name.to_owned(),
        decl_type: "INTEGER".to_owned(),
        affinity: atlas_storage::Affinity::from_decltype("INTEGER"),
        not_null: true,
        primary_key: false,
        default_sql: None,
    };
    atlas_storage::TableSchema {
        columns: vec![col("batch_no"), col("seq")],
    }
}

fn batch_rows(batch_no: i64) -> Vec<InputRow> {
    (0..BATCH_ROWS)
        .map(|seq| InputRow {
            rowid: None,
            values: vec![
                atlas_storage::Value::Integer(batch_no),
                atlas_storage::Value::Integer(seq),
            ],
        })
        .collect()
}

fn marker_path(markers: &Path, batch: i64) -> PathBuf {
    markers.join(format!("{MARKER_PREFIX}{batch}"))
}

/// Child mode: load batches until killed. Each marker is written strictly
/// after its batch's durable commit returns.
fn child_main(data: &str, markers: &str) {
    let mut engine = SqliteEngine::open(data).expect("child open");
    for batch in 0..CHILD_MAX_BATCHES {
        let inserted = engine
            .insert_batch("d", "batches", &batch_rows(batch))
            .expect("child insert");
        assert_eq!(inserted, BATCH_ROWS as usize);
        fs::write(marker_path(Path::new(markers), batch), b"committed")
            .expect("child marker write");
        // Widen the in-flight window so the kill lands mid-batch often.
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// No-op unless re-invoked as the child loader by
/// [`kill9_mid_load_committed_survive_inflight_never_partial`].
#[test]
fn durability_child_load_runner() {
    let Ok(data) = std::env::var(env_data()) else {
        return; // normal `cargo test` path: do nothing.
    };
    let Ok(markers) = std::env::var(env_markers()) else {
        return;
    };
    child_main(&data, &markers);
}

fn wait_for_marker_at_least(markers: &Path, min_batch: i64, deadline: Duration) -> Option<i64> {
    let start = Instant::now();
    loop {
        if let Ok(entries) = fs::read_dir(markers) {
            let mut best: Option<i64> = None;
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(n) = name
                    .strip_prefix(MARKER_PREFIX)
                    .and_then(|s| s.parse::<i64>().ok())
                    && best.is_none_or(|b| n > b)
                {
                    best = Some(n);
                }
            }
            if best.is_some_and(|b| b >= min_batch) {
                return best;
            }
        }
        if start.elapsed() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The B3 durability deliverable: committed batches survive `kill -9`; the
/// in-flight batch never appears partially committed.
#[test]
#[cfg(unix)]
fn kill9_mid_load_committed_survive_inflight_never_partial() {
    let tmp = TempDir::new("kill9");
    let data = tmp.0.join("data");
    let markers = tmp.0.join("markers");
    fs::create_dir_all(&markers).expect("markers dir");

    // Parent creates the table, then releases all handles so the child owns
    // the database exclusively.
    {
        let mut setup = SqliteEngine::open(&data).expect("setup open");
        setup
            .create_table("d", "batches", &schema_batches())
            .expect("create");
    }

    // Spawn this same test binary as the child loader (libtest filtered to
    // just the runner).
    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Command::new(exe)
        .args([
            "durability_child_load_runner",
            "--exact",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(env_data(), &data)
        .env(env_markers(), &markers)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn child loader");

    // Wait for the first durable commit…
    let first = wait_for_marker_at_least(&markers, 0, Duration::from_secs(30));
    let Some(first) = first else {
        let _ = child.kill();
        let mut stderr_bytes = Vec::new();
        if let Some(mut pipe) = child.stderr.take() {
            use std::io::Read;
            let _ = pipe.read_to_end(&mut stderr_bytes);
        }
        let status = child.wait().expect("wait after failed kill");
        panic!(
            "child never committed a batch within 30s; status {status:?}; stderr: {}",
            String::from_utf8_lossy(&stderr_bytes)
        );
    };
    assert_eq!(first, 0, "first commit is batch 0");

    // …then give it one more window so a batch can be mid-flight when the
    // SIGKILL arrives (the assertion tolerates either outcome for that one).
    wait_for_marker_at_least(&markers, 1, Duration::from_secs(10));

    child.kill().expect("SIGKILL child");
    let status = child.wait().expect("reap killed child");
    assert!(
        !status.success(),
        "child should have died by signal, not exited cleanly"
    );

    // Highest marker present after the kill defines the guaranteed prefix.
    let max_committed = wait_for_marker_at_least(&markers, 0, Duration::from_secs(1))
        .expect("at least batch 0 was committed");

    // Reopen from files alone: discovery must recover table + rows.
    let mut engine = SqliteEngine::open(&data).expect("reopen after kill -9");

    // Full scan once; group counts by batch number.
    let mut scan = engine
        .scan("d", "batches", None)
        .expect("scan after reopen");
    let mut counts: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();
    while let Some(batch) = scan.next_batch().expect("next_batch") {
        for r in batch.rows {
            let b = match r[0] {
                atlas_storage::Value::Integer(v) => v,
                ref other => panic!("integer batch_no, got {other:?}"),
            };
            *counts.entry(b).or_insert(0) += 1;
        }
    }

    // Every marked (durably committed) batch is fully present.
    for b in 0..=max_committed {
        assert_eq!(
            counts.get(&b).copied(),
            Some(BATCH_ROWS),
            "batch {b} was committed (marked) but is missing/partial after kill -9"
        );
    }
    // In-flight batch m+1: absent-or-complete, never partial.
    if let Some(inflight) = counts.get(&(max_committed + 1)) {
        assert_eq!(
            *inflight,
            BATCH_ROWS,
            "batch {} is partially visible ({inflight}/{} rows) — torn commit!",
            max_committed + 1,
            BATCH_ROWS
        );
    }
    // Nothing beyond the in-flight batch may exist.
    if let Some((&later, _)) = counts.range(max_committed + 2..).next() {
        panic!("batch {later} exists beyond the in-flight window");
    }

    // Spot-check the predicate-scan path over recovered data (feeds C2):
    // a pushed-down equality must agree with the full-scan grouping.
    let batch0_full = counts.get(&0).copied().unwrap_or(0);
    let mut scan = engine
        .scan(
            "d",
            "batches",
            Some(&Predicate::cmp(0, atlas_storage::Cmp::Eq, 0_i64)),
        )
        .expect("predicate scan after reopen");
    let mut batch0_pred = 0;
    while let Some(batch) = scan.next_batch().expect("next_batch") {
        batch0_pred += batch.rows.len() as i64;
    }
    assert_eq!(batch0_pred, batch0_full);
    assert_eq!(batch0_pred, BATCH_ROWS, "batch 0 was marked committed");
}
