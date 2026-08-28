//! Golden rendering tests (B8 DoD): fixed result sets pinned byte-for-byte,
//! including NULL/blob/unicode edges and column-width alignment.
//!
//! These complement `src/render.rs`'s unit tests with whole-table fixtures;
//! the CLI-to-stub loopback lives in `loopback.rs`.

use atlas_cli::render::{render_result_set, render_table};
use atlas_server::proto::message::{ColumnDesc, ResultSet};
use atlas_storage::value::Value;

fn col(name: &str, decl_type: Option<&str>) -> ColumnDesc {
    ColumnDesc {
        name: name.to_string(),
        decl_type: decl_type.map(str::to_string),
    }
}

/// Table 1 — every storage class in one grid: INTEGER/REAL right-align,
/// TEXT/NULL left-align, blob as `x'hex'`, widths driven by the widest cell.
#[test]
fn golden_mixed_storage_classes() {
    let columns = vec![
        col("id", Some("INTEGER")),
        col("name", Some("TEXT")),
        col("score", Some("REAL")),
        col("data", None),
    ];
    let rows = vec![
        vec![
            Value::Integer(1),
            Value::Text("alice".to_string()),
            Value::Real(3.5),
            Value::Null,
        ],
        vec![
            Value::Integer(42),
            Value::Text("bob".to_string()),
            Value::Real(-12.25),
            Value::Blob(vec![0xDE, 0xAD]),
        ],
        vec![Value::Null, Value::Null, Value::Null, Value::Null],
    ];
    // Widths: id=max(2,1,2,4)=4 · name=5 · score=6 · data=7. Headers always
    // left-align; the "-+-" joiner's dashes merge with neighboring column
    // runs, so separator runs read (5,7,8,8) here.
    assert_eq!(
        render_table(&columns, &rows),
        concat!(
            "id   | name  | score  | data   \n",
            "-----+-------+--------+--------\n",
            "   1 | alice |    3.5 | NULL   \n",
            "  42 | bob   | -12.25 | x'dead'\n",
            "NULL | NULL  | NULL   | NULL   "
        )
    );
}

/// Table 2 — the B5 stub's exact echo shape (`EchoExecutor` returns one
/// TEXT column named `result` carrying the SQL text), so this doubles as a
/// fixture for what `.tables` and every statement render against the stub.
#[test]
fn golden_stub_echo_result_set() {
    let set = ResultSet {
        columns: vec![col("result", Some("TEXT"))],
        rows: vec![vec![Value::Text("select 'hello'".to_string())]],
        rows_affected: 0,
        last_insert_rowid: 0,
    };
    // Width = max(6, 14) = 14.
    assert_eq!(
        render_result_set(&set),
        concat!("result        \n", "--------------\n", "select 'hello'")
    );
}

/// Table 3 — Unicode under the documented char-count width model:
/// multi-byte Latin accents align exactly; CJK counts one column per char
/// (so `世` pads to five char-widths but paints wider on screen).
#[test]
fn golden_unicode_char_count_model() {
    let columns = vec![col("word", None), col("n", None)];
    let rows = vec![
        vec![Value::Text("héllo".to_string()), Value::Integer(1)],
        vec![Value::Text("世界".to_string()), Value::Integer(222)],
    ];
    // Widths: word = max(4, 5, 2) = 5; n = max(1, 1, 3) = 3. Each CJK char
    // counts 1, so "世界" gets three trailing pad spaces; separator runs
    // are width+1 dashes per side (6 and 4).
    assert_eq!(
        render_table(&columns, &rows),
        concat!(
            "word  | n  \n",
            "------+----\n",
            "héllo |   1\n",
            "世界    | 222"
        )
    );
}

/// Edge fixtures: zero-column results and header-only tables.
#[test]
fn golden_edge_shapes() {
    assert_eq!(render_table(&[], &[]), "(no results)");
    assert_eq!(render_table(&[col("solo", None)], &[]), "solo\n----");
}
