//! Result-set rendering for the CLI (milestone 2.13, batch B8).
//!
//! Turns a wire [`ResultSet`]'s schema + rows (contract C4,
//! [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)) into an
//! aligned text table: columns are padded to their widest cell, numeric cells
//! ([`Value::Integer`]/[`Value::Real`]) are right-aligned, everything else is
//! left-aligned, NULL renders as `NULL`, and blobs render in SQLite's
//! `x'hex'` literal form via C1's [`Value`] `Display`.
//!
//! **Width model:** cell width is counted in `char`s. That is exact for
//! ASCII and Latin-script text but treats East Asian wide characters and
//! emoji as width 1, so such cells may visually overflow their column. The
//! `unicode-width` crate was deliberately skipped for v0 to keep the CLI
//! dependency tree small; swapping [`display_width`] for a Unicode-aware
//! implementation is local to this module.

use atlas_server::proto::message::{ColumnDesc, ResultSet};
use atlas_storage::value::Value;

/// Render one result set as an aligned table.
///
/// The header row uses each [`ColumnDesc::name`]; widths are the maximum
/// display width across the header and all rows of that column. Rows shorter
/// than the schema render their missing trailing cells as `NULL` rather than
/// panicking — the protocol layer enforces exact widths upstream
/// ([`crate::client::Connection::sql`]); this is a defensive default for
/// hand-built inputs. A zero-column result renders as `(no results)`.
///
/// The returned string has no trailing newline; callers print it with
/// `println!` or equivalent.
pub fn render_table(columns: &[ColumnDesc], rows: &[Vec<Value>]) -> String {
    if columns.is_empty() {
        return "(no results)".to_string();
    }

    // Column widths: header vs widest row cell (short rows count as NULL).
    let mut widths: Vec<usize> = columns.iter().map(|c| display_width(&c.name)).collect();
    for row in rows {
        for (i, width) in widths.iter_mut().enumerate() {
            let cell = format_cell(row.get(i).unwrap_or(&Value::Null));
            *width = (*width).max(display_width(&cell));
        }
    }

    let header: Vec<String> = columns
        .iter()
        .zip(&widths)
        .map(|(col, w)| pad(&col.name, *w, Alignment::Left))
        .collect();

    let separator: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();

    let mut out = Vec::with_capacity(2 + rows.len());
    out.push(header.join(" | "));
    out.push(separator.join("-+-"));
    for row in rows {
        let line: Vec<String> = columns
            .iter()
            .zip(&widths)
            .enumerate()
            .map(|(i, (_, w))| {
                let raw = format_cell(row.get(i).unwrap_or(&Value::Null));
                pad(&raw, *w, alignment_of(row.get(i).unwrap_or(&Value::Null)))
            })
            .collect();
        out.push(line.join(" | "));
    }
    out.join("\n")
}

/// Convenience wrapper rendering a whole decoded [`ResultSet`].
pub fn render_result_set(set: &ResultSet) -> String {
    render_table(&set.columns, &set.rows)
}

/// Cell alignment by storage class: numerics right-aligned per the CLI spec,
/// everything else (including NULL) left-aligned.
fn alignment_of(value: &Value) -> Alignment {
    match value {
        Value::Integer(_) | Value::Real(_) => Alignment::Right,
        _ => Alignment::Left,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alignment {
    Left,
    Right,
}

/// Pad `text` with spaces to exactly `width` display columns.
fn pad(text: &str, width: usize, alignment: Alignment) -> String {
    let gap = width.saturating_sub(display_width(text));
    match alignment {
        Alignment::Left => format!("{text}{}", " ".repeat(gap)),
        Alignment::Right => format!("{}{text}", " ".repeat(gap)),
    }
}

/// The rendered text of one cell: `NULL` for Null, SQLite's `x'hex'` blob
/// literal for BLOB (both via C1's [`Value::Display`]), plain display
/// otherwise.
fn format_cell(value: &Value) -> String {
    value.to_string()
}

/// Display width of `text` in characters (see the module-level width-model
/// note: ASCII-exact; East Asian/emoji cells may visually overflow).
fn display_width(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str) -> ColumnDesc {
        ColumnDesc {
            name: name.to_string(),
            decl_type: None,
        }
    }

    /// INTEGER/REAL right-align, TEXT left-align, widths from the widest
    /// cell (header included).
    #[test]
    fn numerics_right_aligned_text_left_aligned() {
        let columns = vec![col("id"), col("name")];
        let rows = vec![
            vec![Value::Integer(1), Value::Text("alice".to_string())],
            vec![Value::Integer(42), Value::Text("bob".to_string())],
        ];
        // Widths: id = max("id","1","42") = 2, name = max("name","alice",
        // "bob") = 5. Separator: join("-+-") adds one dash to each run.
        assert_eq!(
            render_table(&columns, &rows),
            concat!("id | name \n", "---+------\n", " 1 | alice\n", "42 | bob  ")
        );
    }

    /// NULL renders as `NULL` and BLOB as SQLite's `x'hex'` literal, both
    /// via C1's `Value` Display.
    #[test]
    fn null_and_blob_render_via_value_display() {
        let columns = vec![col("v"), col("b")];
        let rows = vec![vec![Value::Null, Value::Blob(vec![0xDE, 0xAD])]];
        // Widths: v = max(1, 4) = 4; b = max(1, len("x'dead'")=7) = 7.
        assert_eq!(
            render_table(&columns, &rows),
            concat!("v    | b      \n", "-----+--------\n", "NULL | x'dead'")
        );
    }

    #[test]
    fn real_cells_right_align_with_shortest_round_trip_form() {
        let columns = vec![col("r")];
        let rows = vec![
            vec![Value::Real(3.5)],
            vec![Value::Real(-12.25)],
            vec![Value::Integer(7)],
        ];
        // Width = max(1, 3, 6, 1) = 6.
        assert_eq!(
            render_table(&columns, &rows),
            concat!("r     \n", "------\n", "   3.5\n", "-12.25\n", "     7")
        );
    }

    /// A short row (fewer cells than the schema) renders missing cells as
    /// NULL instead of panicking (defensive default documented above).
    #[test]
    fn short_rows_pad_missing_cells_with_null() {
        let columns = vec![col("a"), col("b")];
        let rows = vec![vec![Value::Text("only".to_string())]];
        // Both widths = max(1, 4) = 4 ("only" and "NULL").
        assert_eq!(
            render_table(&columns, &rows),
            concat!("a    | b   \n", "-----+-----\n", "only | NULL")
        );
    }

    #[test]
    fn empty_row_list_renders_header_only() {
        let columns = vec![col("x"), col("y")];
        assert_eq!(render_table(&columns, &[]), "x | y\n--+--");
    }

    #[test]
    fn zero_column_result_is_no_results_placeholder() {
        assert_eq!(render_table(&[], &[]), "(no results)");
    }

    /// Width model: counted in chars, so multi-byte Latin accents align
    /// correctly; a CJK cell counts one per char (documented assumption —
    /// it will visually overflow by one terminal column per wide char).
    #[test]
    fn unicode_width_follows_the_documented_char_count_model() {
        let columns = vec![col("name"), col("n")];
        let rows = vec![
            vec![Value::Text("héllo".to_string()), Value::Integer(1)], // é = 1 char
            vec![Value::Text("世".to_string()), Value::Integer(222)],
        ];
        // Widths: name = max(4, 5, 1) = 5; n = max(1, 1, 3) = 3.
        let rendered = render_table(&columns, &rows);
        assert_eq!(
            rendered,
            concat!(
                "name  | n  \n",
                "------+----\n",
                "héllo |   1\n",
                "世     | 222"
            )
        );
    }

    /// Header wider than every cell still pads data rows correctly.
    #[test]
    fn header_drives_minimum_column_width() {
        let columns = vec![col("count")];
        let rows = vec![vec![Value::Integer(1)]];
        assert_eq!(render_table(&columns, &rows), "count\n-----\n    1");
    }
}
