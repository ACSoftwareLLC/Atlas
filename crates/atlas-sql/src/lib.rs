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
//! Skeleton only in B0 (milestone 1.6); the lexer/parser land in B4
//! (milestone 2.6–2.7) and the evaluator/executor in B9 (2.8–2.9).

pub mod error;

pub use error::{Error, Result};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-sql";
