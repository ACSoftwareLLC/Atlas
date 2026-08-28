//! The two [`sqllogictest::DB`] adapters of the B12 conformance harness
//! (milestone step 3.20, first half).
//!
//! The corpus is *proof-tested against two engines*, per ADR-0001's
//! differential-oracle role for the embedded SQLite:
//!
//! * [`OracleDb`] — a plain in-memory rusqlite connection. It proves the
//!   corpus itself: every expected result in `corpus/*.test` is exactly
//!   what SQLite produces for that statement. Nothing here goes through
//!   Atlas code, so a failure means the corpus (not Atlas) is wrong.
//! * [`AtlasDb`] — the **production single-node path**: each statement is
//!   parsed by `atlas_sql::parser::parse_statement` and run by
//!   [`atlas_sql::execute_in`] over an [`atlas_storage::SqliteEngine`]
//!   rooted at a throwaway temp dir. This is byte-for-byte the pipeline the
//!   server's session executor drives (server `executor.rs` calls the same
//!   `execute_in` over `DEFAULT_DATABASE`), so the harness cannot silently
//!   bypass the executor.
//!
//! Both adapters render cell values the way the runner compares them:
//! SQL-text canonical forms (SQLite's `%!.15g`-style REAL rendering — see
//! [`render_real`] for the fidelity note — and `NULL` as the empty string,
//! which is how sqllogictest files spell NULL in query results).
//!
//! Milestone: 3.20 (batch B12).

use std::fmt::Write as _;

use atlas_sql::exec_sql::{DEFAULT_DATABASE, ExecOut};
use atlas_storage::value::Value;
use rusqlite::Connection;
use sqllogictest::{DB, DBOutput, DefaultColumnType};

/// An in-memory rusqlite connection: the oracle mode database.
///
/// Deliberately bare — no Atlas layer in the path. `journal_mode` and
/// friends are irrelevant in memory.
pub struct OracleDb {
    conn: Connection,
}

impl OracleDb {
    /// Opens a fresh in-memory oracle connection.
    pub fn new() -> Self {
        Self {
            conn: Connection::open_in_memory().expect("in-memory SQLite always opens"),
        }
    }
}

impl Default for OracleDb {
    fn default() -> Self {
        Self::new()
    }
}

/// Error type shared by both adapters: rusqlite's, Atlas's, or a harness
/// I/O failure. Implements `Send + Sync + 'static` as the sqllogictest
/// `DB::Error` bound requires (both underlying errors already do).
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// A statement failed inside the oracle connection.
    #[error("{0}")]
    Oracle(#[from] rusqlite::Error),
    /// A statement failed inside the Atlas execution path.
    #[error("{0}")]
    Atlas(#[from] atlas_sql::Error),
    /// The harness could not create its temp engine directory.
    #[error("conformance harness storage error: {0}")]
    Harness(String),
}

/// Runs one SQL statement against `conn`, returning the sqllogictest view
/// of its output: rendered rows for anything with result columns,
/// `StatementComplete(n)` for statements that only change rows.
fn run_oracle(
    conn: &mut Connection,
    sql: &str,
) -> Result<DBOutput<DefaultColumnType>, rusqlite::Error> {
    let mut stmt = conn.prepare(sql)?;
    let ncols = stmt.column_count();
    if ncols == 0 {
        // DDL/DML: step it so the side effect happens, and surface the
        // affected-row count (SQLite CLI conventions).
        let n = stmt.execute(())?;
        return Ok(DBOutput::StatementComplete(n as u64));
    }
    let mut rows = stmt.query([])?;
    let mut out: Vec<Vec<String>> = Vec::new();
    while let Some(row) = rows.next()? {
        let mut rendered = Vec::with_capacity(ncols);
        for i in 0..ncols {
            rendered.push(render_rusqlite_value(row.get_ref(i)?));
        }
        out.push(rendered);
    }
    Ok(DBOutput::Rows {
        types: Vec::new(),
        rows: out,
    })
}

fn render_rusqlite_value(value: rusqlite::types::ValueRef<'_>) -> String {
    match value {
        rusqlite::types::ValueRef::Null => String::new(),
        rusqlite::types::ValueRef::Integer(i) => i.to_string(),
        rusqlite::types::ValueRef::Real(f) => render_real(f),
        rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        rusqlite::types::ValueRef::Blob(b) => b.iter().fold(String::new(), |mut s, byte| {
            let _ = write!(s, "{byte:02x}");
            s
        }),
    }
}

impl DB for OracleDb {
    type Error = HarnessError;
    type ColumnType = DefaultColumnType;

    fn run(&mut self, sql: &str) -> Result<DBOutput<Self::ColumnType>, Self::Error> {
        run_oracle(&mut self.conn, sql).map_err(HarnessError::from)
    }

    fn engine_name(&self) -> &str {
        "sqlite"
    }
}

/// The Atlas-mode database: one `SqliteEngine` on a throwaway directory,
/// driven through `atlas_sql::execute_in` — the production path.
pub struct AtlasDb {
    _dir: tempfile::TempDir,
    engine: atlas_storage::SqliteEngine,
}

impl AtlasDb {
    /// Opens a fresh Atlas-mode database (temp dir kept alive by the
    /// binding).
    pub fn new() -> Result<Self, HarnessError> {
        let dir = tempfile::TempDir::new()
            .map_err(|e| HarnessError::Harness(format!("temp engine dir: {e}")))?;
        let engine = atlas_storage::SqliteEngine::open(dir.path())
            .map_err(|e| HarnessError::Harness(format!("open engine: {e}")))?;
        Ok(Self { _dir: dir, engine })
    }
}

impl DB for AtlasDb {
    type Error = HarnessError;
    type ColumnType = DefaultColumnType;

    fn run(&mut self, sql: &str) -> Result<DBOutput<Self::ColumnType>, Self::Error> {
        let stmt = atlas_sql::parser::parse_statement(sql).map_err(HarnessError::from)?;
        match atlas_sql::exec_sql::execute_in(&mut self.engine, DEFAULT_DATABASE, stmt)
            .map_err(HarnessError::from)?
        {
            ExecOut::Rows(rs) => {
                let mut rows: Vec<Vec<String>> = Vec::with_capacity(rs.rows.len());
                for row in &rs.rows {
                    rows.push(row.iter().map(render_value).collect());
                }
                Ok(DBOutput::Rows {
                    types: Vec::new(),
                    rows,
                })
            }
            ExecOut::Inserted { rows, .. } => Ok(DBOutput::StatementComplete(rows as u64)),
            ExecOut::Created => Ok(DBOutput::StatementComplete(0)),
        }
    }

    fn engine_name(&self) -> &str {
        "atlas"
    }
}

/// Renders one C1 [`Value`] the way sqllogictest result grids spell it:
/// NULL is the empty string, blobs are lowercase hex, REALs follow
/// SQLite's `%!.15g` shape.
///
/// NOTE(real-render): `Value::Display` uses Rust's shortest-round-trip
/// `{}` (`NOTE(real-render)` in `atlas-storage::value`), which differs
/// from SQLite's 15-significant-digit form for high-precision doubles.
/// Rendering through this SQLite-shaped formatter (shared by both
/// adapters) keeps the two modes comparable and the corpus honest about
/// where Atlas's own rendering fidelity still diverges.
fn render_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Integer(i) => i.to_string(),
        Value::Real(f) => render_real(*f),
        Value::Text(s) => s.clone(),
        Value::Blob(b) => b.iter().fold(String::new(), |mut s, byte| {
            let _ = write!(s, "{byte:02x}");
            s
        }),
        // `Value` is `#[non_exhaustive]`; later C1 classes render via their
        // Display until this formatter learns their sqllogictest spelling.
        _ => value.to_string(),
    }
}

/// Renders an `f64` in SQLite's `%!.15g` shape: 15 significant digits,
/// fixed notation for moderate exponents, `d.dddde±XX` otherwise, and
/// always at least one fractional digit (so REALs stay visibly REAL:
/// `2.0`, `1.0e+20`, `-2.5`, `0.0001`, `9.0e+15`).
///
/// Bit-exact fidelity with SQLite's dtoa for adversarial doubles is a
/// known divergence tracked in `docs/conformance.md`; this implementation
/// matches SQLite for every corpus value (verified by oracle mode
/// passing) and falls back to the closest 15-digit spelling elsewhere.
fn render_real(f: f64) -> String {
    if f == 0.0 {
        // Covers ±0: SQLite prints both as "0.0" under %!.15g.
        return "0.0".to_owned();
    }
    if f.is_nan() {
        return "NaN".to_owned(); // SQLite never produces NaN; defensive
    }
    if f.is_infinite() {
        return if f > 0.0 { "Inf" } else { "-Inf" }.to_owned();
    }
    // %!.15g: 15 SIGNIFICANT digits (1 before the point + 14 after in
    // scientific form — hence `.14e`), then the g-style notation choice.
    let formatted = format!("{f:.14e}");
    let (mantissa, exp) = formatted
        .split_once('e')
        .expect("`{:.14e}` always carries an exponent");
    let exp: i32 = exp.parse().expect("`{:.14e}` exponent is an integer");
    // Drop the 15-digit mantissa's trailing zeros (g-style), keeping at
    // least one digit; `point` is the count of digits left of ".".
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let trimmed = digits.trim_end_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    let sig = digits.len() as i32;
    let point = exp + 1; // 0 for `0.xxx`, 1 for `d.xxx`, -n for leading zeros
    // printf %g picks fixed notation when -4 <= exponent < precision(15).
    let fixed = (-4..15).contains(&exp);

    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if fixed {
        if point <= 0 {
            out.push_str("0.");
            for _ in 0..-point {
                out.push('0');
            }
            out.push_str(digits);
        } else if point >= sig {
            out.push_str(digits);
            for _ in 0..(point - sig) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            let split = point as usize;
            out.push_str(&digits[..split]);
            out.push('.');
            out.push_str(&digits[split..]);
        }
    } else {
        // Scientific: `d.ddde±XX`, exponent at least two digits.
        out.push_str(&digits[..1]);
        out.push('.');
        if sig > 1 {
            out.push_str(&digits[1..]);
        } else {
            out.push('0');
        }
        out.push('e');
        if exp < 0 {
            out.push('-');
        } else {
            out.push('+');
        }
        write!(out, "{:02}", exp.unsigned_abs()).ok();
    }
    out
}

/// Renderer self-check, run once per harness invocation from `main`:
/// these `(input, expected)` pairs were probed against the bundled
/// SQLite via `SELECT printf('%!.15g', …)` (B13's fidelity surface).
/// The harness binary is `harness = false`, so this is the executable
/// form of the renderer's unit tests — an actual divergence from
/// SQLite's rendering aborts the run before any corpus result can be
/// trusted.
pub const RENDER_REAL_PINS: &[(&str, &str)] = &[
    ("2.0", "2.0"),
    ("0.1", "0.1"),
    ("-2.5", "-2.5"),
    ("0.5", "0.5"),
    ("100.0", "100.0"),
    ("1234567.0", "1234567.0"),
    ("0.0001", "0.0001"),
    ("1e20", "1.0e+20"),
    ("1e21", "1.0e+21"),
    ("1e15", "1.0e+15"),
    ("1e16", "1.0e+16"),
    ("1e100", "1.0e+100"),
    ("1e308", "1.0e+308"),
    ("1e-5", "1.0e-05"),
    ("1e-14", "1.0e-14"),
    ("1.5e300", "1.5e+300"),
    ("3.14159265358979", "3.14159265358979"),
    ("999999999999999.0", "999999999999999.0"),
    ("123456789012345678.0", "1.23456789012346e+17"),
    ("9007199254740993.0", "9.00719925474099e+15"),
    ("5e-324", "4.94065645841247e-324"),
    ("2.0e-320", "1.99997773436537e-320"),
    ("1.7976931348623157e308", "1.79769313486232e+308"),
    ("0.000123456789012345678", "0.000123456789012346"),
    ("123456789012.34567", "123456789012.346"),
];

/// Runs [`RENDER_REAL_PINS`], returning the mismatches (empty = clean).
pub fn renderer_self_check() -> Vec<String> {
    let mut bad = Vec::new();
    for (source, expected) in RENDER_REAL_PINS {
        // Pin sources are literals written next to their expectations; a
        // parse failure means a typo in the table, reported like a mismatch.
        let Ok(input) = source.parse::<f64>() else {
            bad.push(format!("render_real pin {source:?} does not parse as f64"));
            continue;
        };
        let got = render_real(input);
        if &got != expected {
            bad.push(format!(
                "render_real({source}) = {got}, SQLite prints {expected}"
            ));
        }
    }
    bad
}
