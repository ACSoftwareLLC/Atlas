//! Atlas SQL front-end.
//!
//! `atlas-sql` implements the SQLite dialect and semantics: lexer,
//! parser (emitting the AST of contract C3, `docs/BATCHES.md`),
//! planner, and executor. Pure managed-table queries pass through to
//! the embedded SQLite engine; queries touching file/object sources run
//! in Atlas's own executor, per ADR-0006. This crate depends on
//! `atlas-storage` for the `Value` vocabulary (C1) and never the other
//! way around.
//!
//! Batch B4 (milestone 2.6–2.7) delivered the hand-written
//! [`lexer`] and [`parser`] plus the C3 [`ast`]; batch B9 (2.8–2.9)
//! delivered the SQLite-exact expression evaluator ([`eval`]), the sync
//! batch-grain operator chain ([`executor`], per ADR-0010), and the
//! statement glue ([`exec_sql`]).

pub mod ast;
pub mod error;
pub mod eval;
pub mod exec_sql;
pub mod executor;
pub mod lexer;
pub mod parser;

pub use ast::{BinaryOperator, ColumnDef, Expr, SelectItem, Statement, TableRef, UnaryOperator};
pub use error::{Error, Result};
pub use eval::{CompiledExpr, InputSchema};
pub use exec_sql::{DEFAULT_DATABASE, ExecOut, ResultSet, execute, execute_in};
pub use executor::{FilterExec, ProjectExec, ProjectItem, ScanExec};
pub use lexer::{Punct, Token, TokenKind, tokenize};
pub use parser::parse_statement;

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-sql";
