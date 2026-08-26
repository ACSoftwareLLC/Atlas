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
//! [`lexer`] and [`parser`] plus the C3 [`ast`]; the planner,
//! evaluator, and executor land in B9 (2.8–2.9).

pub mod ast;
pub mod error;
pub mod lexer;
pub mod parser;

pub use ast::{BinaryOperator, ColumnDef, Expr, SelectItem, Statement, TableRef, UnaryOperator};
pub use error::{Error, Result};
pub use lexer::{Punct, Token, TokenKind, tokenize};
pub use parser::parse_statement;

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-sql";
