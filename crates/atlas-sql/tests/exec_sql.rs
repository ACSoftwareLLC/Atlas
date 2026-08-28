//! In-process statement execution through engine + executor (B9 DoD):
//! create → insert → select entirely inside the process against the real
//! SQLite-backed engine — **no TCP anywhere in the loop**.
//!
//! These are the acceptance tests named in `docs/BATCHES.md` §B9: NULL
//! three-valued logic, cross-storage-class comparisons, arithmetic edges,
//! concatenation, and wildcard projection, all flowing parse → plan →
//! [`ScanExec`] → [`FilterExec`] → [`ProjectExec`] over the ADR-0010 row
//! sources.
//!
//! Milestone: 2.8, 2.9 (batch B9).

use atlas_sql::parser::parse_statement;
use atlas_sql::{ExecOut, ResultSet, execute};
use atlas_storage::{SqliteEngine, Value};

use tempfile::TempDir;

/// Fresh engine rooted at its own temp dir (kept alive by the binding).
fn setup() -> (TempDir, SqliteEngine) {
    let dir = TempDir::new().expect("temp dir");
    let engine = SqliteEngine::open(dir.path()).expect("open engine");
    (dir, engine)
}

/// Parses and executes one statement, panicking on either failure.
fn run(engine: &mut SqliteEngine, sql: &str) -> ExecOut {
    let stmt = parse_statement(sql).unwrap_or_else(|e| panic!("{sql:?}: {e}"));
    execute(engine, stmt).unwrap_or_else(|e| panic!("{sql:?}: {e}"))
}

/// Executes a SELECT and unwraps the result set.
fn query(engine: &mut SqliteEngine, sql: &str) -> ResultSet {
    match run(engine, sql) {
        ExecOut::Rows(rows) => rows,
        other => panic!("{sql:?}: expected rows, got {other:?}"),
    }
}

/// Parses and executes, expecting an execution error.
fn expect_exec_err(engine: &mut SqliteEngine, sql: &str) -> atlas_sql::Error {
    let stmt = parse_statement(sql).unwrap_or_else(|e| panic!("{sql:?}: {e}"));
    execute(engine, stmt).expect_err(sql)
}

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

#[test]
fn create_insert_select_wildcard_end_to_end() {
    let (_dir, mut e) = setup();
    assert!(matches!(
        run(
            &mut e,
            "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL)"
        ),
        ExecOut::Created
    ));
    assert_eq!(
        run(
            &mut e,
            "INSERT INTO people (name, score) VALUES ('ann', 2.5), ('bob', 1.0), ('cy', 3.25)"
        ),
        ExecOut::Inserted {
            rows: 3,
            // Autoassigned rowids 1..=3; the last is 3 (SQLite
            // last_insert_rowid semantics, B13).
            last_rowid: 3
        }
    );

    let rs = query(&mut e, "SELECT * FROM people");
    // Wildcard passes engine metadata straight through, including types.
    assert_eq!(
        rs.columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["id", "name", "score"]
    );
    assert_eq!(rs.columns[0].decl_type, "INTEGER");
    assert_eq!(rs.columns[1].decl_type, "TEXT");
    assert_eq!(rs.columns[2].decl_type, "REAL");
    // INTEGER PRIMARY KEY is a rowid alias: NULL ids autoassigned 1..3.
    assert_eq!(
        rs.rows,
        vec![
            vec![Value::Integer(1), text("ann"), Value::Real(2.5)],
            vec![Value::Integer(2), text("bob"), Value::Real(1.0)],
            vec![Value::Integer(3), text("cy"), Value::Real(3.25)],
        ]
    );

    // Mixed wildcard + expression keeps expansion position-stable.
    let rs = query(&mut e, "SELECT *, name || '!' FROM people WHERE id = 2");
    assert_eq!(rs.columns.len(), 4);
    assert_eq!(
        rs.rows,
        vec![vec![
            Value::Integer(2),
            text("bob"),
            Value::Real(1.0),
            text("bob!")
        ]]
    );
}

#[test]
fn where_three_valued_logic_over_nullable_columns() {
    let (_dir, mut e) = setup();
    run(&mut e, "CREATE TABLE t (a INTEGER, b INTEGER)");
    run(
        &mut e,
        "INSERT INTO t VALUES (1, 1), (1, NULL), (0, 1), (0, NULL), (NULL, 1), (NULL, NULL)",
    );

    let rows = |rs: ResultSet| rs.rows;

    // FALSE AND anything = FALSE; NULL AND TRUE = NULL → both dropped.
    assert_eq!(
        rows(query(&mut e, "SELECT a, b FROM t WHERE a AND b")),
        vec![vec![Value::Integer(1), Value::Integer(1)]]
    );
    // TRUE OR anything = TRUE; FALSE OR NULL = NULL (dropped);
    // FALSE OR TRUE = TRUE.
    assert_eq!(
        rows(query(&mut e, "SELECT a, b FROM t WHERE a OR b")),
        vec![
            vec![Value::Integer(1), Value::Integer(1)],
            vec![Value::Integer(1), Value::Null],
            vec![Value::Integer(0), Value::Integer(1)],
            vec![Value::Null, Value::Integer(1)],
        ]
    );
    // NOT: NOT TRUE = FALSE, NOT FALSE = TRUE, NOT NULL = NULL (dropped).
    assert_eq!(
        rows(query(&mut e, "SELECT a, b FROM t WHERE NOT a")),
        vec![
            vec![Value::Integer(0), Value::Integer(1)],
            vec![Value::Integer(0), Value::Null],
        ]
    );
    // Comparison with NULL is NULL → row excluded even under OR.
    assert_eq!(
        rows(query(&mut e, "SELECT a, b FROM t WHERE b > 0")),
        vec![
            vec![Value::Integer(1), Value::Integer(1)],
            vec![Value::Integer(0), Value::Integer(1)],
            vec![Value::Null, Value::Integer(1)],
        ]
    );
}

#[test]
fn comparisons_across_storage_classes() {
    let (_dir, mut e) = setup();
    // Typeless column: BLOB affinity keeps every value's storage class,
    // exercising the cross-class comparison order.
    run(&mut e, "CREATE TABLE t (v)");
    run(
        &mut e,
        "INSERT INTO t VALUES (5), (2.5), ('abc'), (x'ff'), (NULL)",
    );
    let rows = |rs: ResultSet| rs.rows;

    // Storage classes compare by rank first: numbers < text < blob, NULL
    // compares as NULL (excluded).
    assert_eq!(
        rows(query(&mut e, "SELECT v FROM t WHERE v < 'zzz'")),
        vec![Value::Integer(5), Value::Real(2.5), text("abc")]
            .into_iter()
            .map(|v| vec![v])
            .collect::<Vec<_>>()
    );
    // Text and blobs both outrank every number.
    assert_eq!(
        rows(query(&mut e, "SELECT v FROM t WHERE v > 100")),
        vec![vec![text("abc")], vec![Value::Blob(vec![0xff])]]
    );
    // Equality never coerces across classes: 5 = '5' would be false.
    assert_eq!(
        rows(query(&mut e, "SELECT v FROM t WHERE v = 5")),
        vec![vec![Value::Integer(5)]]
    );
    // Blobs sort above text: only the blob reaches x'ff'.
    assert_eq!(
        rows(query(&mut e, "SELECT v FROM t WHERE v >= x'ff'")),
        vec![vec![Value::Blob(vec![0xff])]]
    );
}

#[test]
fn arithmetic_edges_through_projection_and_filter() {
    let (_dir, mut e) = setup();
    run(&mut e, "CREATE TABLE n (a INTEGER)");
    run(&mut e, "INSERT INTO n VALUES (7), (0)");

    // Division by zero yields NULL per SQLite — visible in projection.
    assert_eq!(
        query(&mut e, "SELECT a / 0 AS z FROM n").rows,
        vec![vec![Value::Null], vec![Value::Null]]
    );
    // Integer division truncates toward zero.
    assert_eq!(
        query(&mut e, "SELECT a % 3 FROM n").rows,
        vec![vec![Value::Integer(1)], vec![Value::Integer(0)]]
    );
    // Controller ruling B9: integer overflow promotes to REAL (the bundled
    // engine's behavior), not an error.
    assert_eq!(
        query(&mut e, "SELECT 9223372036854775807 * 2 FROM n").rows[0],
        vec![Value::Real(18_446_744_073_709_551_616.0)]
    );
    // NULL results filter out like false: only a=7 survives (10/7 = 1 > 0;
    // 10/0 is NULL, excluded).
    assert_eq!(
        query(&mut e, "SELECT a FROM n WHERE 10 / a > 0").rows,
        vec![vec![Value::Integer(7)]]
    );
}

#[test]
fn concat_renders_and_propagates_null() {
    let (_dir, mut e) = setup();
    run(&mut e, "CREATE TABLE w (s TEXT)");
    run(&mut e, "INSERT INTO w VALUES ('b'), (NULL)");
    assert_eq!(
        query(&mut e, "SELECT 'x' || s AS tagged FROM w").rows,
        vec![vec![text("xb")], vec![Value::Null]]
    );
    // Numbers render through their text coercion.
    assert_eq!(
        query(
            &mut e,
            "SELECT 2.0 || '' FROM w LIMIT 1"
                .replace("LIMIT 1", "")
                .as_str()
        )
        .rows[0],
        vec![text("2.0")]
    );
}

#[test]
fn insert_with_column_list_fills_omitted_columns_with_null() {
    let (_dir, mut e) = setup();
    run(&mut e, "CREATE TABLE t (a INT, b TEXT, c REAL)");
    run(&mut e, "INSERT INTO t (b) VALUES ('x')");
    assert_eq!(
        query(&mut e, "SELECT a, b, c FROM t").rows,
        vec![vec![Value::Null, text("x"), Value::Null]]
    );

    // Unknown target column.
    let err = expect_exec_err(&mut e, "INSERT INTO t (zzz) VALUES (1)");
    assert!(matches!(err, atlas_sql::Error::UndefinedColumn(ref m) if m == "zzz"));
    // Width mismatch between list and values.
    let err = expect_exec_err(&mut e, "INSERT INTO t (a, b) VALUES (1, 'x', 2.0)");
    assert!(matches!(err, atlas_sql::Error::Other(_)));
    // Duplicate target column.
    let err = expect_exec_err(&mut e, "INSERT INTO t (a, A) VALUES (1, 2)");
    assert!(matches!(err, atlas_sql::Error::Unsupported(ref m) if m.contains("duplicate")));
}

#[test]
fn create_table_if_not_exists_is_idempotent() {
    let (_dir, mut e) = setup();
    assert!(matches!(
        run(&mut e, "CREATE TABLE t (a INT)"),
        ExecOut::Created
    ));
    assert!(matches!(
        run(&mut e, "CREATE TABLE IF NOT EXISTS t (a INT)"),
        ExecOut::Created
    ));
    // Without the clause a repeat fails with the registered wrapper pair.
    let err = expect_exec_err(&mut e, "CREATE TABLE t (a INT)");
    assert_eq!(err.code(), (0x0200, 0x000B));
    let is_duplicate = std::error::Error::source(&err)
        .and_then(|s| s.downcast_ref::<atlas_storage::Error>())
        .is_some_and(|s| matches!(s, atlas_storage::Error::DuplicateTable(_)));
    assert!(is_duplicate);
}

#[test]
fn qualified_references_resolve_through_table_and_alias() {
    let (_dir, mut e) = setup();
    run(
        &mut e,
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
    );
    run(
        &mut e,
        "INSERT INTO people (name, score) VALUES ('ann', 2.5), ('bob', 1.0)",
    );

    // Alias qualifies; unqualified names still resolve.
    let rs = query(
        &mut e,
        "SELECT u.name FROM people AS u WHERE u.score >= 2.0",
    );
    assert_eq!(rs.rows, vec![vec![text("ann")]]);
    let rs = query(&mut e, "SELECT name FROM people WHERE score < 2.0");
    assert_eq!(rs.rows, vec![vec![text("bob")]]);

    // But the alias REPLACES the table name for the rest of the query:
    // `people.name` under `AS u` is "no such column" (verified against the
    // engine oracle).
    let err = expect_exec_err(&mut e, "SELECT people.name FROM people AS u");
    assert!(matches!(err, atlas_sql::Error::UndefinedColumn(ref m) if m == "people.name"));

    // Unknown qualifier / column surface the resolution error.
    let err = expect_exec_err(&mut e, "SELECT * FROM people AS u WHERE other.name = 'x'");
    assert!(matches!(err, atlas_sql::Error::UndefinedColumn(ref m) if m == "other.name"));
    let err = expect_exec_err(&mut e, "SELECT nope FROM people");
    assert_eq!(err.code(), (0x0200, 0x0007));
}

#[test]
fn float_results_that_would_be_nan_surface_null() {
    let (_dir, mut e) = setup();
    run(&mut e, "CREATE TABLE n (a INTEGER)");
    run(&mut e, "INSERT INTO n VALUES (7)");
    // Each side overflows to +Inf (7 * 1e308); Inf - Inf would be NaN —
    // and SQLite has no NaN: it surfaces as NULL (probe-verified against
    // the engine: SELECT (1e308*10) - (1e308*10) IS NULL → 1).
    assert_eq!(
        query(&mut e, "SELECT (a * 1e308) - (a * 1e308) FROM n").rows,
        vec![vec![Value::Null]]
    );
    // NULL results filter out like false-or-NULL.
    assert_eq!(
        query(&mut e, "SELECT a FROM n WHERE (a * 1e308) - (a * 1e308)").rows,
        Vec::<Vec<Value>>::new()
    );
}

#[test]
fn statements_on_missing_tables_surface_engine_errors() {
    let (_dir, mut e) = setup();
    // Materialize the database itself so the miss is genuinely the table
    // (a fully empty data directory yields DatabaseNotFound instead).
    run(&mut e, "CREATE TABLE seed (a)");
    for sql in ["SELECT * FROM nope", "INSERT INTO nope VALUES (1)"] {
        let err = expect_exec_err(&mut e, sql);
        assert_eq!(err.code(), (0x0200, 0x000B), "{sql}");
        let not_found = std::error::Error::source(&err)
            .and_then(|s| s.downcast_ref::<atlas_storage::Error>())
            .is_some_and(|s| matches!(s, atlas_storage::Error::TableNotFound(_)));
        assert!(not_found, "{sql}");
    }
}

#[test]
fn select_drains_multiple_engine_batches() {
    let (_dir, mut e) = setup();
    run(&mut e, "CREATE TABLE big (v INTEGER)");
    let values: Vec<String> = (0..600).map(|i| format!("({i})")).collect();
    run(
        &mut e,
        &format!("INSERT INTO big VALUES {}", values.join(", ")),
    );
    // Engine batches cap at 256 rows; the scan→project chain must drain
    // across all of them.
    let rs = query(&mut e, "SELECT v FROM big WHERE v >= 597");
    assert_eq!(
        rs.rows,
        vec![
            vec![Value::Integer(597)],
            vec![Value::Integer(598)],
            vec![Value::Integer(599)]
        ]
    );
}

/// Milestone 3.11 preview (B13, oracle-probed): omitted columns take their
/// declared DEFAULT (constant expressions evaluated at insert, affinity
/// applied); explicitly supplied values — including explicit NULL — are
/// never overwritten; columns without DEFAULT stay NULL. Also covers
/// case-insensitive table addressing (3.4) on the same insert path.
#[test]
fn insert_fills_defaults_for_omitted_columns_only() {
    let (_dir, mut e) = setup();
    run(
        &mut e,
        "CREATE TABLE defcols (a INT DEFAULT -1, b TEXT DEFAULT 'none', \
         c REAL DEFAULT 1.5, d INT DEFAULT '7', n INT)",
    );
    run(&mut e, "INSERT INTO DEFCOLS (b) VALUES ('set')");

    let rs = query(&mut e, "SELECT a, b, c, d, n FROM defcols");
    assert_eq!(
        rs.rows,
        vec![vec![
            Value::Integer(-1), // omitted → constant default
            text("set"),        // supplied
            Value::Real(1.5),   // omitted → default, REAL affinity
            Value::Integer(7),  // omitted → text default coerced by INT affinity
            Value::Null,        // no default → NULL
        ]]
    );

    // An explicit NULL stays NULL even when a DEFAULT exists (SQLite
    // distinguishes omitted from explicitly-NULL).
    run(&mut e, "INSERT INTO defcols (a, b) VALUES (NULL, 'x')");
    let rs = query(&mut e, "SELECT a FROM defcols WHERE b = 'x'");
    assert_eq!(rs.rows, vec![vec![Value::Null]]);

    // Positional (no column list) inserts are fully supplied: defaults do
    // not apply, values land as given.
    run(&mut e, "INSERT INTO defcols VALUES (5, 'pos', 2.5, 9, 1)");
    let rs = query(&mut e, "SELECT a, b FROM defcols WHERE b = 'pos'");
    assert_eq!(rs.rows, vec![vec![Value::Integer(5), text("pos")]]);

    // Default expressions may be constant sub-expressions, not just
    // literals: SQLite only accepts them parenthesized in DDL (probe:
    // `DEFAULT 1+2` is a syntax error there), so the engine schema wraps
    // non-literal defaults and the executor evaluates at insert
    // (2 + 3 * 4 = 14).
    run(
        &mut e,
        "CREATE TABLE exprdef (x INT DEFAULT 2 + 3 * 4, y INT)",
    );
    run(&mut e, "INSERT INTO exprdef (y) VALUES (0)");
    let rs = query(&mut e, "SELECT x FROM exprdef");
    assert_eq!(rs.rows, vec![vec![Value::Integer(14)]]);
    // Non-constant defaults are a clean rejection at CREATE TABLE
    // (column references are not insert-time constants).
    let err = expect_exec_err(&mut e, "CREATE TABLE baddef (a INT, b INT DEFAULT a)");
    assert!(
        matches!(err, atlas_sql::Error::Unsupported(ref m) if m.contains("DEFAULT")),
        "got {err:?}"
    );
}

/// Milestone 3.11 preview (B13): `last_insert_rowid` flows through the
/// executor outcome — the batch's final row (explicit or autoassigned),
/// per the probe (SQLite echoes the last rowid of the statement).
#[test]
fn insert_outcome_carries_last_insert_rowid() {
    let (_dir, mut e) = setup();
    run(&mut e, "CREATE TABLE t (v TEXT)");
    match run(&mut e, "INSERT INTO t VALUES ('a'), ('b'), ('c')") {
        ExecOut::Inserted { rows, last_rowid } => {
            assert_eq!(rows, 3);
            assert_eq!(last_rowid, 3);
        }
        other => panic!("expected insert outcome, got {other:?}"),
    }
    match run(&mut e, "INSERT INTO t VALUES ('d')") {
        ExecOut::Inserted { last_rowid, .. } => assert_eq!(last_rowid, 4),
        other => panic!("expected insert outcome, got {other:?}"),
    }
    // Explicit rowids echo through the same path.
    run(&mut e, "CREATE TABLE ids (id INTEGER PRIMARY KEY, v TEXT)");
    match run(&mut e, "INSERT INTO ids VALUES (10, 'x'), (2, 'y')") {
        ExecOut::Inserted { rows, last_rowid } => {
            assert_eq!(rows, 2);
            assert_eq!(last_rowid, 2);
        }
        other => panic!("expected insert outcome, got {other:?}"),
    }
}
