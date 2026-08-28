//! Pass-rate ratchet for the B12 conformance harness (milestone 3.20).
//!
//! The baseline is a committed JSON file recording, per mode, how many
//! checkable corpus records each mode passes today. The ratchet is
//! **fail-on-regression only**: a lower Atlas-mode pass count than the
//! recorded baseline fails CI; a higher one passes (and the harness prints
//! a note to re-baseline). The absolute number is not a gate — recording it
//! honestly is the deliverable (controller ruling for B12).
//!
//! Modes are the two corpus executions of ADR-0001's differential-oracle
//! scheme: `oracle` (plain SQLite, proving the corpus) and `atlas` (the
//! production `execute_in`-over-engine path). Per ADR-0006 the ratchet is
//! reported **per execution path**; in milestone 3 as of B12 every corpus
//! query runs in the Atlas executor (the passthrough route arrives with
//! B17), so the Atlas bucket currently measures exactly one path.
//!
//! Milestone: 3.20 (batch B12).

use std::fmt::Write as _;
use std::path::Path;

/// Pass counts for one mode over the whole corpus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeStats {
    /// Checkable records (`statement`/`query`) seen in that mode.
    pub records: usize,
    /// Records whose expectation matched.
    pub passed: usize,
}

impl ModeStats {
    /// Pass rate rounded to whole percent, for the failure message.
    pub fn rate_percent(self) -> u64 {
        if self.records == 0 {
            return 100;
        }
        (self.passed as u64 * 100 + self.records as u64 / 2) / self.records as u64
    }
}

/// One corpus file's outcome in Atlas mode: counts plus the failing
/// records' locations, so regressions name their records.
#[derive(Debug, Clone)]
pub struct AtlasRun {
    /// Aggregated counts over every corpus file.
    pub stats: ModeStats,
    /// `file:line — sql` for every failed record, in run order.
    pub failures: Vec<String>,
}

/// The committed baseline document.
#[derive(Debug, Clone)]
pub struct Baseline {
    /// Aggregated oracle-mode counts recorded when the baseline was cut.
    pub oracle: ModeStats,
    /// Aggregated Atlas-mode counts recorded when the baseline was cut.
    pub atlas: ModeStats,
    /// Failure locations recorded at baseline time (the known gap list).
    pub atlas_failures: Vec<String>,
}

impl Baseline {
    /// Loads the baseline from `path`, which must exist and parse.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read baseline {}: {e}", path.display()))?;
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("parse baseline: {e}"))?;
        if v.get("schema") != Some(&serde_json::json!(1)) {
            return Err(format!(
                "baseline {} carries unknown schema {:?} — regenerate it",
                path.display(),
                v.get("schema")
            ));
        }
        let stats = |key: &str| -> Result<ModeStats, String> {
            let m = v
                .get(key)
                .ok_or_else(|| format!("baseline lacks `{key}` block"))?;
            Ok(ModeStats {
                records: m
                    .get("records")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or("records must be a non-negative integer")?
                    as usize,
                passed: m
                    .get("passed")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or("passed must be a non-negative integer")?
                    as usize,
            })
        };
        let atlas_failures = v
            .get("atlas_failures")
            .and_then(serde_json::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            oracle: stats("oracle")?,
            atlas: stats("atlas")?,
            atlas_failures,
        })
    }

    /// Serializes a freshly measured baseline (schema 1) as pretty JSON.
    pub fn render(oracle: ModeStats, atlas: ModeStats, atlas_failures: &[String]) -> String {
        let mut out = String::new();
        out.push_str("{\n");
        out.push_str("  \"schema\": 1,\n");
        out.push_str(
            "  \"note\": \"B12 conformance baseline; regenerate with \
             ATLAS_SLT_UPDATE_BASELINE=1 cargo test -p atlas-sql --test sqllogictest\",\n",
        );
        for (key, s) in [("oracle", oracle), ("atlas", atlas)] {
            out.push_str(&format!(
                "  \"{key}\": {{ \"records\": {}, \"passed\": {} }},\n",
                s.records, s.passed
            ));
        }
        let failures: Vec<String> = atlas_failures
            .iter()
            .map(|f| serde_json::to_string(f).unwrap_or_default())
            .collect();
        out.push_str(&format!(
            "  \"atlas_failures\": [{}]\n",
            failures.join(", ")
        ));
        out.push_str("}\n");
        out
    }
}

/// Compares a live Atlas run against the baseline; `Ok(())` when the
/// ratchet holds. The message names the regressed records (or the gain, so
/// the next run can re-baseline).
pub fn check(run: &AtlasRun, base: &Baseline) -> Result<(), String> {
    // Denominator integrity (B13 / review I1): a corpus that SHRANK would
    // keep `passed` flat while the rate silently "improves". Shrinkage
    // must fail loudly and force an explicit re-baseline; growth stays
    // tolerated (new records may fail until implemented).
    if run.stats.records < base.atlas.records {
        return Err(format!(
            "sqllogictest ratchet: corpus record count shrank {} -> {}; \
             removing records is not a fix — re-baseline explicitly with \
             ATLAS_SLT_UPDATE_BASELINE=1 only if the removal is justified",
            base.atlas.records, run.stats.records
        ));
    }
    if run.stats.passed < base.atlas.passed {
        let mut msg = format!(
            "sqllogictest ratchet: Atlas-mode pass count regressed {} -> {} of {} records\n",
            base.atlas.passed, run.stats.passed, run.stats.records
        );
        // Records that fail now but did not fail at baseline time are the
        // regression; everything else is pre-known.
        let known: std::collections::HashSet<&str> =
            base.atlas_failures.iter().map(String::as_str).collect();
        for f in &run.failures {
            if !known.contains(f.as_str()) {
                writeln!(msg, "  NEW failure: {f}").ok();
            }
        }
        return Err(msg);
    }
    if run.stats.passed > base.atlas.passed {
        println!(
            "sqllogictest ratchet: Atlas-mode pass count improved {} -> {} of {} \
             (re-baseline with ATLAS_SLT_UPDATE_BASELINE=1)",
            base.atlas.passed, run.stats.passed, run.stats.records
        );
    }
    Ok(())
}
