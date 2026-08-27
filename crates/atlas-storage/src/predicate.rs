//! `Value`-typed predicate vocabulary for engine scans (contract C2).
//!
//! This is deliberately *not* a SQL AST: per
//! [ADR-0006](../../../docs/adr/0006-query-execution-boundary.md), predicates
//! pushed into the engine are expressed in the C1 [`Value`] vocabulary —
//! a comparison of a column position against a literal [`Value`], composed
//! with `AND`/`OR`/`NOT`. The SQLite backend mirrors this subset into SQL
//! text internally ([`SqliteEngine`](crate::sqlite::SqliteEngine)); the
//! executor (B9) builds these trees from its own resolved expressions, so
//! `atlas-storage` never links `atlas-sql`.
//!
//! Columns are referenced by **ordinal position** in the table schema (the
//! executor resolves names to positions before pushdown; keeping the
//! vocabulary positional means the engine never re-resolves names in its
//! hot path).
//!
//! Comparison semantics are SQLite's by construction on the SQLite backend:
//! the predicate is rendered into SQL and evaluated by SQLite itself, so
//! storage-class ordering, affinity coercion of literals, and NULL
//! three-valued logic all follow the embedded engine exactly (the oracle
//! role, per ADR-0001). A literal that is [`Value::Null`] makes its
//! comparison evaluate to NULL, which a `WHERE` clause treats as false.
//!
//! Milestone: 2.1 (trait boundary), consumed per ADR-0006.

use crate::value::Value;

use core::fmt;
use core::ops::Not;

/// Comparison operator for a [`Predicate::Cmp`] leaf.
///
/// Rendered to SQLite's operators (`=`, `<>`, `<`, `<=`, `>`, `>=`) by the
/// backend; evaluation semantics are always SQLite's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    /// Equal (`=`).
    Eq,
    /// Not equal (`<>`).
    Ne,
    /// Less than (`<`).
    Lt,
    /// Less than or equal (`<=`).
    Le,
    /// Greater than (`>`).
    Gt,
    /// Greater than or equal (`>=`).
    Ge,
}

impl fmt::Display for Cmp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let op = match self {
            Cmp::Eq => "=",
            Cmp::Ne => "<>",
            Cmp::Lt => "<",
            Cmp::Le => "<=",
            Cmp::Gt => ">",
            Cmp::Ge => ">=",
        };
        f.write_str(op)
    }
}

/// A predicate over table rows, expressed in the [`Value`] vocabulary.
///
/// Shape is the contract-C2 expression subset (advisory minimum from
/// `docs/BATCHES.md`, kept minimal for milestone 2): comparisons of a
/// column position against a literal, plus boolean combinators. Grown
/// additively as the executor needs more (e.g. `IN`, arithmetic) without
/// breaking this crate's consumers.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Predicate {
    /// `column <op> literal` — compare the value of the column at an
    /// ordinal position against a literal [`Value`] using [`Cmp`].
    ///
    /// Three-valued logic applies: if either side is NULL the comparison
    /// is NULL (rows where it evaluates false-or-NULL are excluded by a
    /// scan's implicit `WHERE`).
    Cmp {
        /// Ordinal position of the column in the table schema.
        column: usize,
        /// Comparison operator.
        op: Cmp,
        /// Literal bound as a statement parameter (never interpolated).
        literal: Value,
    },
    /// Logical conjunction; short-circuit order is the backend's choice.
    And(Box<Predicate>, Box<Predicate>),
    /// Logical disjunction; three-valued logic per SQLite.
    Or(Box<Predicate>, Box<Predicate>),
    /// Logical negation; `NOT NULL` is NULL (excluded under `WHERE`).
    Not(Box<Predicate>),
}

impl Predicate {
    /// Convenience constructor for [`Predicate::Cmp`].
    pub fn cmp(column: usize, op: Cmp, literal: impl Into<Value>) -> Self {
        Predicate::Cmp {
            column,
            op,
            literal: literal.into(),
        }
    }

    /// Convenience constructor for [`Predicate::And`].
    pub fn and(lhs: Predicate, rhs: Predicate) -> Self {
        Predicate::And(Box::new(lhs), Box::new(rhs))
    }

    /// Convenience constructor for [`Predicate::Or`].
    pub fn or(lhs: Predicate, rhs: Predicate) -> Self {
        Predicate::Or(Box::new(lhs), Box::new(rhs))
    }
}

/// Negation via `!`, mirroring SQL's `NOT`.
impl Not for Predicate {
    type Output = Predicate;

    fn not(self) -> Predicate {
        Predicate::Not(Box::new(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmp_display_matches_sqlite_operators() {
        assert_eq!(Cmp::Eq.to_string(), "=");
        assert_eq!(Cmp::Ne.to_string(), "<>");
        assert_eq!(Cmp::Lt.to_string(), "<");
        assert_eq!(Cmp::Le.to_string(), "<=");
        assert_eq!(Cmp::Gt.to_string(), ">");
        assert_eq!(Cmp::Ge.to_string(), ">=");
    }

    #[test]
    fn constructors_build_expected_tree() {
        // (a >= 10 AND b <> 'x') OR NOT (a = NULL)
        let p = Predicate::or(
            Predicate::and(
                Predicate::cmp(0, Cmp::Ge, 10_i64),
                Predicate::cmp(1, Cmp::Ne, "x"),
            ),
            !Predicate::cmp(0, Cmp::Eq, Value::Null),
        );
        assert_eq!(
            p,
            Predicate::Or(
                Box::new(Predicate::And(
                    Box::new(Predicate::Cmp {
                        column: 0,
                        op: Cmp::Ge,
                        literal: Value::Integer(10),
                    }),
                    Box::new(Predicate::Cmp {
                        column: 1,
                        op: Cmp::Ne,
                        literal: Value::Text("x".to_owned()),
                    }),
                )),
                Box::new(Predicate::Not(Box::new(Predicate::Cmp {
                    column: 0,
                    op: Cmp::Eq,
                    literal: Value::Null,
                }))),
            )
        );
    }
}
