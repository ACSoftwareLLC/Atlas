//! Abstract syntax tree for the Atlas SQL subset — contract C3
//! (`docs/BATCHES.md`), built by the milestone 2.7 parser.
//!
//! The v0.1 subset covers [`Statement::CreateTable`], [`Statement::Insert`],
//! and [`Statement::Select`] with expressions shared between INSERT values
//! and WHERE clauses ([`Expr`]). Literal values reuse atlas-storage's
//! `Value` vocabulary (contract C1) rather than a parallel type, per
//! ADR-0006: engine-trait predicates are expressed in `Value`, never a SQL
//! AST, and storage never links this crate.
//!
//! # Stability
//!
//! These enums are deliberately **plain** (no `#[non_exhaustive]`): the AST
//! is internal to the atlas crate family and versioned by releases
//! (controller ruling). New statements land as new variants in later
//! milestones.
//!
//! # Parentheses
//!
//! Grouping parentheses are **desugared at parse time**: `Expr` carries no
//! `Paren` node. Operator precedence is explicit in the tree, and the
//! [`Display`](core::fmt::Display) implementations re-insert the minimal
//! parentheses needed to
//! preserve structure. This keeps parse → pretty-print → re-parse
//! AST-equal, which the round-trip tests pin down.
//!
//! Milestone: 2.6–2.7 (batch B4).

use core::fmt::{self, Write as _};

use atlas_storage::value::Value;

use crate::lexer::is_reserved_keyword;

/// A parsed SQL statement (milestone-2 subset).
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    /// `CREATE [IF NOT EXISTS] TABLE name (column [, column]*…)`.
    CreateTable {
        /// Table name (unqualified — database-qualified names are outside
        /// the v0.1 subset).
        name: String,
        /// One entry per defined column; at least one.
        columns: Vec<ColumnDef>,
        /// True when `IF NOT EXISTS` was written.
        if_not_exists: bool,
    },
    /// `INSERT INTO table [(col, …)] VALUES (expr, …) [, (expr, …)]*`.
    Insert {
        /// Target table name (unqualified).
        table: String,
        /// Explicit column list, or `None` when inserting into all columns
        /// positionally (`INSERT INTO t VALUES …`).
        columns: Option<Vec<String>>,
        /// One entry per `VALUES` row; each row holds one expression per
        /// value.
        rows: Vec<Vec<Expr>>,
    },
    /// `SELECT item [, item]* FROM table [alias] [WHERE expr]`.
    ///
    /// `FROM` is required in this subset (`SELECT 1` is rejected, matching
    /// the milestone 2.7 scope of `SELECT … FROM … WHERE`).
    Select {
        /// Projection items (`*` or expressions with optional aliases).
        columns: Vec<SelectItem>,
        /// The single table source.
        from: TableRef,
        /// The `WHERE` filter, when present.
        where_: Option<Expr>,
    },
}

/// A column definition inside [`Statement::CreateTable`].
///
/// Milestone-2 subset: declared type, `PRIMARY KEY`, `NOT NULL`, and
/// `DEFAULT`. Other SQLite column constraints are recognized and rejected
/// as unsupported by the parser.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDef {
    /// Column name.
    pub name: String,
    /// Declared type as written (multi-word types joined with single
    /// spaces, size suffix preserved, e.g. `"VARCHAR(10)"` or
    /// `"UNSIGNED BIG INT"`). Affinity derives from this via
    /// `atlas_storage::value::Affinity::from_decltype`; `None` means the
    /// type was omitted (BLOB affinity per SQLite).
    pub decltype: Option<String>,
    /// `NOT NULL` was specified.
    pub not_null: bool,
    /// `PRIMARY KEY` was specified.
    pub primary_key: bool,
    /// `DEFAULT` expression, when present.
    pub default: Option<Expr>,
}

/// A projection item in [`Statement::Select`].
#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    /// Bare `*` (all columns). Qualified `t.*` is outside the subset.
    Wildcard,
    /// An expression with an optional output alias.
    Expr {
        /// The projected expression.
        expr: Expr,
        /// `AS alias` or implicit trailing identifier alias.
        alias: Option<String>,
    },
}

/// A table source in [`Statement::Select`]: a name plus optional alias.
#[derive(Debug, Clone, PartialEq)]
pub struct TableRef {
    /// Table name (unqualified).
    pub name: String,
    /// Alias introduced with `AS` or implicitly.
    pub alias: Option<String>,
}

/// An expression, shared by INSERT values, select items, and WHERE clauses.
///
/// Operators carry explicit precedence; see the module docs for why there
/// is no `Paren` variant.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// A literal value in the C1 `Value` vocabulary.
    ///
    /// Note that `-5` parses as [`Expr::UnaryOp`] over
    /// `Literal(Integer(5))` — constant folding is the evaluator's job,
    /// not the parser's (also keeps `INTEGER`-MINIMUM literals lossless).
    Literal(Value),
    /// A column reference, optionally table-qualified (`c` or `t.c`).
    /// Three-part `db.t.c` names are outside the v0.1 subset.
    ColumnRef {
        /// Qualifying table name, when written.
        table: Option<String>,
        /// Column name.
        name: String,
    },
    /// A binary operation: comparisons, arithmetic, `||` concatenation,
    /// or boolean `AND`/`OR` (evaluated with SQLite's three-valued logic
    /// by the milestone 2.8 evaluator).
    BinaryOp {
        /// The operator.
        op: BinaryOperator,
        /// Left-hand side.
        lhs: Box<Expr>,
        /// Right-hand side.
        rhs: Box<Expr>,
    },
    /// A unary operation: numeric negation (`-`) or logical `NOT`.
    UnaryOp {
        /// The operator.
        op: UnaryOperator,
        /// The operand.
        expr: Box<Expr>,
    },
}

/// Binary operators in the B4 subset.
///
/// `==` normalizes to [`BinaryOperator::Eq`] and `!=`/`<>` to
/// [`BinaryOperator::NotEq`]; the distinct spellings never reach the AST.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperator {
    /// `=` (or `==`).
    Eq,
    /// `!=` (or `<>`).
    NotEq,
    /// `<`.
    Lt,
    /// `<=`.
    LtEq,
    /// `>`.
    Gt,
    /// `>=`.
    GtEq,
    /// `+`.
    Add,
    /// `-`.
    Sub,
    /// `*`.
    Mul,
    /// `/`.
    Div,
    /// `%`.
    Mod,
    /// `||` string concatenation.
    Concat,
    /// Boolean conjunction (`AND`), three-valued per SQLite.
    And,
    /// Boolean disjunction (`OR`), three-valued per SQLite.
    Or,
}

/// Unary operators in the B4 subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    /// Numeric negation `-x`.
    Neg,
    /// Logical negation `NOT x`. Per SQLite, `NOT` binds looser than the
    /// comparison operators: `NOT a = b` is `NOT (a = b)`.
    Not,
}

impl BinaryOperator {
    /// Binding strength for pretty-printing; higher binds tighter. Matches
    /// SQLite's precedence order (https://sqlite.org/lang_expr.html):
    /// `OR` < `AND` < comparisons < additive < multiplicative <
    /// concatenation; unary operators bind tighter still.
    fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::Eq | Self::NotEq | Self::Lt | Self::LtEq | Self::Gt | Self::GtEq => 3,
            Self::Add | Self::Sub => 4,
            Self::Mul | Self::Div | Self::Mod => 5,
            Self::Concat => 6,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::NotEq => "!=",
            Self::Lt => "<",
            Self::LtEq => "<=",
            Self::Gt => ">",
            Self::GtEq => ">=",
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Mod => "%",
            Self::Concat => "||",
            Self::And => "AND",
            Self::Or => "OR",
        }
    }
}

impl UnaryOperator {
    /// Binding strength for pretty-printing: unary operators bind tighter
    /// than every binary operator (SQLite puts `NOT` between `AND` and the
    /// comparison operators; see [`BinaryOperator::precedence`]).
    const PRECEDENCE: u8 = 7;

    fn as_str(self) -> &'static str {
        match self {
            Self::Neg => "-",
            Self::Not => "NOT ",
        }
    }
}

/// Renders an expression into `out`, parenthesizing children whose
/// precedence is lower than `min` (with the usual left-associativity bias
/// for right-hand sides).
fn write_expr(out: &mut impl fmt::Write, expr: &Expr, min: u8) -> fmt::Result {
    // Precedence of this node when treated as a child; `None` = atom-like.
    let needs_parens = match expr {
        Expr::BinaryOp { op, .. } => op.precedence() < min,
        Expr::UnaryOp { .. } => UnaryOperator::PRECEDENCE < min,
        Expr::Literal(_) | Expr::ColumnRef { .. } => false,
    };
    if needs_parens {
        out.write_char('(')?;
    }
    match expr {
        Expr::Literal(value) => write_sql_literal(out, value)?,
        Expr::ColumnRef { table, name } => {
            if let Some(table) = table {
                write_ident(out, table)?;
                out.write_char('.')?;
            }
            write_ident(out, name)?;
        }
        Expr::BinaryOp { op, lhs, rhs } => {
            let p = op.precedence();
            write_expr(out, lhs, p)?;
            out.write_char(' ')?;
            out.write_str(op.as_str())?;
            out.write_char(' ')?;
            write_expr(out, rhs, p + 1)?;
        }
        Expr::UnaryOp { op, expr } => {
            out.write_str(op.as_str())?;
            write_expr(out, expr, UnaryOperator::PRECEDENCE)?;
        }
    }
    if needs_parens {
        out.write_char(')')?;
    }
    Ok(())
}

/// Writes a literal in canonical SQL spelling.
fn write_sql_literal(out: &mut impl fmt::Write, value: &Value) -> fmt::Result {
    match value {
        Value::Null => out.write_str("NULL"),
        Value::Integer(v) => write!(out, "{v}"),
        Value::Real(v) => {
            // Non-finite reals cannot come from parsing (only from later
            // evaluation); render them the way SQLite spells infinity so
            // the output stays lexable.
            if *v == f64::INFINITY {
                out.write_str("9.0e999")
            } else if *v == f64::NEG_INFINITY {
                out.write_str("-9.0e999")
            } else {
                // Shortest round-trip decimal form. Integral-looking reals
                // gain an explicit ".0" so they re-lex as REAL, not
                // INTEGER (SQLite spells them the same way).
                let s = format!("{v}");
                if s.contains('.') || s.contains('e') || s.contains('E') {
                    out.write_str(&s)
                } else {
                    write!(out, "{s}.0")
                }
            }
        }
        Value::Text(s) => {
            out.write_char('\'')?;
            for c in s.chars() {
                if c == '\'' {
                    out.write_char('\'')?;
                }
                out.write_char(c)?;
            }
            out.write_char('\'')
        }
        Value::Blob(bytes) => {
            out.write_str("x'")?;
            for b in bytes {
                write!(out, "{b:02X}")?;
            }
            out.write_char('\'')
        }
        // `Value` is `#[non_exhaustive]`; later C1 variants render through
        // their own Display until this printer learns their SQL spelling.
        _ => write!(out, "{value}"),
    }
}

/// Writes an identifier, quoting it only when necessary: bare when it is a
/// legal bare identifier (right charset, not a reserved keyword), otherwise
/// double-quoted with `""` escapes — both forms re-parse to the same name.
pub(crate) fn write_ident(out: &mut impl fmt::Write, name: &str) -> fmt::Result {
    if is_bare_safe(name) {
        out.write_str(name)
    } else {
        out.write_char('"')?;
        for c in name.chars() {
            if c == '"' {
                out.write_char('"')?;
            }
            out.write_char(c)?;
        }
        out.write_char('"')
    }
}

/// True when `name` can be written without quotes and re-lex to the same
/// identifier: SQLite identifier charset, not digit-led, not a reserved
/// keyword.
fn is_bare_safe(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first_ok =
        bytes[0].is_ascii_alphabetic() || bytes[0] == b'_' || bytes[0] == b'$' || bytes[0] >= 0x80;
    first_ok
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80)
        && !is_reserved_keyword(name)
}

impl fmt::Display for Statement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Statement::CreateTable {
                name,
                columns,
                if_not_exists,
            } => {
                f.write_str("CREATE TABLE ")?;
                if *if_not_exists {
                    f.write_str("IF NOT EXISTS ")?;
                }
                write_ident(f, name)?;
                f.write_str(" (")?;
                for (i, col) in columns.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{col}")?;
                }
                f.write_str(")")
            }
            Statement::Insert {
                table,
                columns,
                rows,
            } => {
                f.write_str("INSERT INTO ")?;
                write_ident(f, table)?;
                f.write_str(" ")?;
                if let Some(cols) = columns {
                    f.write_char('(')?;
                    for (i, col) in cols.iter().enumerate() {
                        if i > 0 {
                            f.write_str(", ")?;
                        }
                        write_ident(f, col)?;
                    }
                    f.write_str(") ")?;
                }
                f.write_str("VALUES ")?;
                for (i, row) in rows.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    f.write_char('(')?;
                    for (j, expr) in row.iter().enumerate() {
                        if j > 0 {
                            f.write_str(", ")?;
                        }
                        write_expr(f, expr, 0)?;
                    }
                    f.write_char(')')?;
                }
                Ok(())
            }
            Statement::Select {
                columns,
                from,
                where_,
            } => {
                f.write_str("SELECT ")?;
                for (i, item) in columns.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str(" FROM ")?;
                write!(f, "{from}")?;
                if let Some(filter) = where_ {
                    f.write_str(" WHERE ")?;
                    write_expr(f, filter, 0)?;
                }
                Ok(())
            }
        }
    }
}

impl fmt::Display for SelectItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SelectItem::Wildcard => f.write_str("*"),
            SelectItem::Expr { expr, alias } => {
                write_expr(f, expr, 0)?;
                if let Some(alias) = alias {
                    f.write_str(" AS ")?;
                    write_ident(f, alias)?;
                }
                Ok(())
            }
        }
    }
}

impl fmt::Display for TableRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_ident(f, &self.name)?;
        if let Some(alias) = &self.alias {
            f.write_str(" AS ")?;
            write_ident(f, alias)?;
        }
        Ok(())
    }
}

impl fmt::Display for ColumnDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_ident(f, &self.name)?;
        if let Some(decltype) = &self.decltype {
            f.write_char(' ')?;
            f.write_str(decltype)?;
        }
        if self.primary_key {
            f.write_str(" PRIMARY KEY")?;
        }
        if self.not_null {
            f.write_str(" NOT NULL")?;
        }
        if let Some(default) = &self.default {
            f.write_str(" DEFAULT ")?;
            write_expr(f, default, 0)?;
        }
        Ok(())
    }
}

/// Renders an expression back to canonical SQLite-dialect SQL text
/// (used to carry `DEFAULT` expressions across the engine boundary as
/// re-emittable text; milestone 3.11 preview, B13).
pub fn expr_sql(expr: &Expr) -> String {
    let mut out = String::new();
    write_expr(&mut out, expr, 0).expect("String write cannot fail");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_statement;

    /// Parses `sql`, pretty-prints, re-parses the print, and asserts both
    /// AST equality and printer idempotence (the DoD round-trip contract).
    fn assert_round_trip(sql: &str) -> Statement {
        let first = parse_statement(sql).unwrap_or_else(|e| panic!("{sql:?}: {e}"));
        let printed = first.to_string();
        let second =
            parse_statement(&printed).unwrap_or_else(|e| panic!("re-parse {printed:?}: {e}"));
        assert_eq!(first, second, "round-trip AST changed for {sql:?}");
        let reprinted = second.to_string();
        assert_eq!(printed, reprinted, "printer not stable for {sql:?}");
        second
    }

    #[test]
    fn round_trip_create_table_variants() {
        assert_round_trip(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL)",
        );
        assert_round_trip("create table if not exists t (a int)");
        assert_round_trip("CREATE TABLE t (v VARCHAR(10), u UNSIGNED BIG INT, d DECIMAL(10,2))");
        assert_round_trip(
            "CREATE TABLE t (a INTEGER NOT NULL DEFAULT -1, b TEXT DEFAULT 'it''s', \
             c BLOB DEFAULT x'DEADBEEF', d REAL DEFAULT 1.5e3)",
        );
        assert_round_trip(r#"CREATE TABLE "order" ([select] TEXT, `group` INT NULL)"#);
        assert_round_trip("CREATE TABLE key (value TEXT DEFAULT 'k')");
    }

    #[test]
    fn round_trip_insert_variants() {
        assert_round_trip("INSERT INTO t VALUES (1, 'a', x'ff'), (2, NULL, 3.5)");
        assert_round_trip("insert into t (a, b) values (-1, 2 + 3), (4, 5 * 6)");
        assert_round_trip(r#"INSERT INTO "weird name" ("col one") VALUES ('v')"#);
        assert_round_trip("INSERT INTO t (key) VALUES ('kv')");
    }

    #[test]
    fn round_trip_select_variants() {
        assert_round_trip("SELECT * FROM t");
        assert_round_trip("SELECT a, b AS x FROM users AS u WHERE u.a >= 10");
        assert_round_trip("select a n from t x where a = 'q'");
        assert_round_trip("SELECT *, name FROM t");
    }

    #[test]
    fn round_trip_expression_precedence_survives_printing() {
        // Each input must re-print with enough parens to rebuild the exact
        // tree; the helper asserts equality, these inputs stress each level.
        assert_round_trip("SELECT * FROM t WHERE NOT a = 1");
        assert_round_trip("SELECT * FROM t WHERE 1 + 2 * 3 - 4 / 5 % 6 = 0");
        assert_round_trip("SELECT * FROM t WHERE a || b || c = 'abc'");
        assert_round_trip("SELECT * FROM t WHERE -(1 + 2) * -3 < -4");
        assert_round_trip("SELECT * FROM t WHERE NOT -a < 3");
        assert_round_trip("SELECT * FROM t WHERE (1 + 2) * 3 = 9");
        assert_round_trip("SELECT * FROM t WHERE 1 * (2 + 3) = 5");
        assert_round_trip("SELECT * FROM t WHERE a = (b + c) * 2");
    }

    #[test]
    fn round_trip_numeric_normalization_keeps_values_equal() {
        // Source spellings differ from canonical prints but must yield
        // identical `Value`s after the round trip.
        let stmt = assert_round_trip("SELECT * FROM t WHERE a = 0x1A");
        let Statement::Select {
            where_: Some(w), ..
        } = stmt
        else {
            panic!("expected select");
        };
        assert_eq!(
            w,
            Expr::BinaryOp {
                op: BinaryOperator::Eq,
                lhs: Box::new(Expr::ColumnRef {
                    table: None,
                    name: "a".into()
                }),
                rhs: Box::new(Expr::Literal(Value::Integer(26))),
            }
        );
        assert_round_trip("SELECT * FROM t WHERE a = 1e5"); // prints as decimal
        assert_round_trip("SELECT * FROM t WHERE a = .5");
        assert_round_trip("SELECT * FROM t WHERE a = 1.");
    }

    #[test]
    fn printer_quotes_only_when_needed() {
        let stmt = parse_statement(r#"SELECT [sel"ect] , plain FROM [my table]"#).expect("parses");
        let printed = stmt.to_string();
        assert_eq!(printed, r#"SELECT "sel""ect", plain FROM "my table""#);
        assert_eq!(parse_statement(&printed).expect("re-parses"), stmt);
    }

    #[test]
    fn unary_negation_is_not_folded_into_literals() {
        let stmt = parse_statement("SELECT * FROM t WHERE a = -5").expect("parses");
        let Statement::Select {
            where_: Some(w), ..
        } = stmt
        else {
            panic!("expected select");
        };
        assert_eq!(
            w,
            Expr::BinaryOp {
                op: BinaryOperator::Eq,
                lhs: Box::new(Expr::ColumnRef {
                    table: None,
                    name: "a".into(),
                }),
                rhs: Box::new(Expr::UnaryOp {
                    op: UnaryOperator::Neg,
                    expr: Box::new(Expr::Literal(Value::Integer(5))),
                }),
            }
        );
    }
}
