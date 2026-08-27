//! sqllogictest conformance harness (milestone step 3.20, batch B12).
//!
//! Runs the committed corpus in `corpus/*.test` against **both** engines
//! and fails on regression against the committed baseline JSON:
//!
//! * **Oracle mode** — plain in-memory SQLite ([`OracleDb`]). This mode is
//!   a hard 100% gate: a failure means the corpus's own expectations are
//!   wrong (or SQLite changed under us), never that Atlas is broken.
//! * **Atlas mode** — the production single-node statement path
//!   ([`AtlasDb`]: `parse_statement` → `execute_in` over a
//!   `SqliteEngine`). Failures here are recorded in the baseline and only
//!   *regressions* fail CI (see [`ratchet`]).
//!
//! Why a hand-rolled `#[test]` per mode instead of the upstream
//! `harness!` macro: the ratchet needs aggregate pass counts and named
//! failures across all files, not libtest-mimic's per-file trials; and the
//! same corpus must run twice with different `DB` implementations in one
//! process. `Runner::run` (the synchronous façade over the async runner)
//! handles one record at a time, which is exactly the hook needed to count
//! and collect.
//!
//! Environment switches (documented in `docs/conformance.md`):
//! `ATLAS_SLT_UPDATE_BASELINE=1` rewrites the baseline file from the live
//! run after asserting oracle mode is 100%.
//!
//! Milestone: 3.20 (batch B12).

mod adapters;
mod ratchet;

use std::path::{Path, PathBuf};

use sqllogictest::{DefaultColumnType, Record, Runner};

use adapters::{AtlasDb, HarnessError, OracleDb, renderer_self_check};
use ratchet::{AtlasRun, Baseline, ModeStats};

/// Corpus root, committed in-repo (controller ruling: no runtime
/// downloads; provenance in `corpus/README.md`).
const CORPUS_DIR: &str = "tests/sqllogictest/corpus";

/// Where the ratchet's committed baseline lives.
const BASELINE_FILE: &str = "tests/sqllogictest/baseline.json";

fn main() {
    // Integration-test binaries run from their crate root.
    let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(CORPUS_DIR);
    let baseline_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(BASELINE_FILE);
    let files = corpus_files(&corpus);

    let oracle = run_oracle_mode(&files);
    let atlas = run_atlas_mode(&files);

    let update = std::env::var("ATLAS_SLT_UPDATE_BASELINE").is_ok_and(|v| v == "1");
    let base = Baseline::load(&baseline_path);

    let mut failures: Vec<String> = Vec::new();

    // The shared REAL renderer is the one piece of harness code whose
    // correctness oracle mode cannot re-derive (both modes use it), so it
    // carries its own pinned self-check.
    failures.extend(renderer_self_check());

    // Oracle mode is the corpus's own proof: it must be perfect.
    if oracle.passed != oracle.records {
        failures.push(format!(
            "oracle mode: {} of {} records pass — the corpus itself is wrong (expected 100%)",
            oracle.passed, oracle.records
        ));
    }

    let mut updated = None;
    match (&base, update) {
        (Ok(base), false) => {
            if let Err(msg) = ratchet::check(&atlas, base) {
                failures.push(msg);
            } else {
                // The oracle counts are informational on the pass path too:
                // a corpus that grew without a re-baseline is still valid as
                // long as the atlas pass count did not regress.
                println!(
                    "  (baseline oracle: {}/{})",
                    base.oracle.passed, base.oracle.records
                );
            }
        }
        (Err(e), false) => {
            failures.push(format!("baseline unusable: {e}"));
        }
        (base, true) => {
            // Regenerating requires a proven corpus and records whatever
            // the Atlas path actually does — the honest number.
            let _ = base;
            if oracle.passed != oracle.records {
                failures.push(format!(
                    "refusing to re-baseline: oracle mode is {} of {} (not 100%)",
                    oracle.passed, oracle.records
                ));
            } else {
                updated = Some(Baseline::render(oracle, atlas.stats, &atlas.failures));
            }
        }
    }

    println!(
        "sqllogictest corpus: {} files, {} checkable records",
        files.len(),
        atlas.stats.records
    );
    println!(
        "  oracle mode: {}/{} passed ({}%)",
        oracle.passed,
        oracle.records,
        oracle.rate_percent()
    );
    println!(
        "  atlas  mode: {}/{} passed ({}%)",
        atlas.stats.passed,
        atlas.stats.records,
        atlas.stats.rate_percent()
    );

    if let Some(text) = updated {
        std::fs::write(&baseline_path, text).unwrap_or_else(|e| panic!("write baseline: {e}"));
        println!(
            "baseline rewritten: {} (atlas {}/{}), previously {}",
            baseline_path.display(),
            atlas.stats.passed,
            atlas.stats.records,
            base.as_ref()
                .map(|b| format!("{}/{}", b.atlas.passed, b.atlas.records))
                .unwrap_or_else(|_| "absent".to_owned())
        );
    }

    if !failures.is_empty() {
        for f in &failures {
            eprintln!("error: {f}");
        }
        std::process::exit(1);
    }
}

/// Lists corpus `.test` files in deterministic (sorted) order.
fn corpus_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read corpus dir {}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "test"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no .test files under {}", dir.display());
    files
}

/// Whether a record contributes to the pass-rate at all (statements and
/// queries carry expectations; everything else is scaffolding).
fn checkable(record: &Record<DefaultColumnType>) -> bool {
    matches!(record, Record::Statement { .. } | Record::Query { .. })
}

/// Repo-root prefix stripped from failure locations so the committed
/// baseline stays machine-independent (a checkout at a different absolute
/// path must still match its own recorded failures).
fn relative_to_workspace(path: &Path) -> String {
    // The harness binary lives in `crates/atlas-sql/tests/`, so the
    // workspace root is four levels up from this source file.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2);
    match root.and_then(|r| path.strip_prefix(r).ok()) {
        Some(rel) => rel.display().to_string(),
        None => path.display().to_string(),
    }
}

/// `file:line — sql` for a failed record.
fn locate(path: &Path, record: &Record<DefaultColumnType>) -> String {
    let (loc, sql) = match record {
        Record::Statement { loc, sql, .. } | Record::Query { loc, sql, .. } => (loc, sql),
        _ => return path.display().to_string(),
    };
    let first_line = sql.lines().next().unwrap_or_default().trim();
    // 72 chars of SQL is enough to identify a record without dumping
    // multi-line statements into a one-line failure list.
    let snippet: String = first_line.chars().take(72).collect();
    format!(
        "{}:{} — {}",
        relative_to_workspace(path),
        loc.line(),
        snippet
    )
}

/// Runs every corpus file through the SQLite oracle; failures panic
/// immediately with the runner's diff (the corpus must be right).
fn run_oracle_mode(files: &[PathBuf]) -> ModeStats {
    let mut runner = Runner::new(|| async { Ok::<_, HarnessError>(OracleDb::new()) });
    let mut stats = ModeStats {
        records: 0,
        passed: 0,
    };
    for path in files {
        let records = sqllogictest::parse_file(path).unwrap_or_else(|e| panic!("{e}"));
        for record in records {
            if !checkable(&record) {
                continue;
            }
            stats.records += 1;
            match runner.run(record) {
                Ok(_) => stats.passed += 1,
                Err(e) => panic!("oracle mode failed (corpus bug): {e}"),
            }
        }
    }
    stats
}

/// Runs every corpus file through the Atlas path, counting passes and
/// collecting failure locations instead of failing fast — the ratchet, not
/// the assertion, decides severity.
fn run_atlas_mode(files: &[PathBuf]) -> AtlasRun {
    let mut runner = Runner::new(|| async { AtlasDb::new() });
    let mut stats = ModeStats {
        records: 0,
        passed: 0,
    };
    let mut failures = Vec::new();
    for path in files {
        let records = sqllogictest::parse_file(path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
        for record in records {
            if !checkable(&record) {
                continue;
            }
            stats.records += 1;
            let located = locate(path, &record);
            match runner.run(record) {
                Ok(_) => stats.passed += 1,
                Err(e) => failures.push(format!("{located} ({})", e.display(false))),
            }
        }
    }
    AtlasRun { stats, failures }
}
