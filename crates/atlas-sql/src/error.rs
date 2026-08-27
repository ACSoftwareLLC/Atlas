//! Errors for the `atlas-sql` front-end.
//!
//! Every Atlas crate owns a `#[non_exhaustive]` error enum whose variants
//! carry a stable `(domain, subcode)` wire pair for the ATLP protocol
//! (per [ADR-0002](../../../docs/adr/0002-framed-binary-wire-protocol.md)),
//! established in milestone step 1.9 and registered in
//! [error-codes.md](../../../docs/error-codes.md) as contract C5
//! (`docs/BATCHES.md`). This crate's domain is `0x0200` (lexer, parser,
//! planner, executor).
//!
//! Subcodes are never renumbered once shipped; later batches append new
//! variants and new subcodes only.

/// Domain prefix for every `atlas-sql` error code (`0x0200`).
pub const DOMAIN: u16 = 0x0200;

/// Errors raised while lexing, parsing, planning, or executing SQL in the
/// SQLite dialect (per ADR-0006 hybrid execution).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The lexer could not tokenize the input (`0x0200/0x0001`).
    #[error("lex error at byte {pos}: {msg}")]
    Lex {
        /// Byte offset where tokenization failed.
        pos: usize,
        /// What was wrong at that position.
        msg: String,
    },

    /// The parser could not build an AST from the token stream
    /// (`0x0200/0x0002`).
    #[error("parse error at byte {pos}: {msg}")]
    Parse {
        /// Byte offset of the offending token.
        pos: usize,
        /// What was wrong at that position.
        msg: String,
    },

    /// A SQL construct the dialect recognizes but v0.1 does not support
    /// (`0x0200/0x0003`).
    #[error("unsupported SQL construct: {0}")]
    Unsupported(String),

    /// An expression shape the evaluator cannot execute — engine-trait
    /// predicates stay in the `Value` vocabulary, never a SQL AST, per
    /// ADR-0006 (`0x0200/0x0004`).
    #[error("unsupported expression: {0}")]
    UnsupportedExpression(String),

    /// A value did not have the storage class an operation requires
    /// (`0x0200/0x0005`).
    #[error("type mismatch: expected {expected}, got {got}")]
    TypeMismatch {
        /// Storage class the operation required.
        expected: String,
        /// Storage class actually found.
        got: String,
    },

    /// Integer division or modulo by zero — SQLite yields NULL here; the
    /// executor flags it when it must be an error (`0x0200/0x0006`).
    #[error("division by zero")]
    DivisionByZero,

    /// A column reference resolved to nothing in the current scope
    /// (`0x0200/0x0007`).
    #[error("undefined column: {0}")]
    UndefinedColumn(String),

    /// A function call names no known builtin (`0x0200/0x0008`).
    #[error("unknown function: {0}")]
    UnknownFunction(String),

    /// A byte stream that had to be SQL text was not valid UTF-8
    /// (`0x0200/0x0009`).
    #[error("invalid UTF-8 in SQL text")]
    InvalidUtf8,

    /// An operation against the storage engine failed while executing a
    /// statement; the storage error is preserved as `source`
    /// (`0x0200/0x000B`, batch B9).
    #[error("engine operation failed: {0}")]
    Engine(#[from] atlas_storage::Error),

    /// Catch-all for executor failures with no more specific home yet
    /// (`0x0200/0x000A`).
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// The stable `(domain, subcode)` wire pair for this error, per
    /// ADR-0002 and milestone step 1.9; registered in
    /// `docs/error-codes.md`.
    ///
    /// Subcodes are append-only and never renumbered.
    pub fn code(&self) -> (u16, u16) {
        let subcode = match self {
            Self::Lex { .. } => 0x0001,
            Self::Parse { .. } => 0x0002,
            Self::Unsupported(_) => 0x0003,
            Self::UnsupportedExpression(_) => 0x0004,
            Self::TypeMismatch { .. } => 0x0005,
            Self::DivisionByZero => 0x0006,
            Self::UndefinedColumn(_) => 0x0007,
            Self::UnknownFunction(_) => 0x0008,
            Self::InvalidUtf8 => 0x0009,
            // NOTE(order): subcodes are append-only — 0x000B arrived after
            // the 0x000A catch-all; match arms need not follow registry order.
            Self::Engine(_) => 0x000B,
            Self::Other(_) => 0x000A,
        };
        (DOMAIN, subcode)
    }
}

/// Convenience alias for results produced by this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    /// One instance of every currently registered variant, paired with
    /// the subcode it must carry.
    fn sample() -> Vec<(Error, u16)> {
        vec![
            (
                Error::Lex {
                    pos: 7,
                    msg: "unterminated string".to_string(),
                },
                0x0001,
            ),
            (
                Error::Parse {
                    pos: 3,
                    msg: "expected expression".to_string(),
                },
                0x0002,
            ),
            (Error::Unsupported("window functions".to_string()), 0x0003),
            (
                Error::UnsupportedExpression("correlated subquery".to_string()),
                0x0004,
            ),
            (
                Error::TypeMismatch {
                    expected: "INTEGER".to_string(),
                    got: "TEXT".to_string(),
                },
                0x0005,
            ),
            (Error::DivisionByZero, 0x0006),
            (Error::UndefinedColumn("nope".to_string()), 0x0007),
            (Error::UnknownFunction("frobnicate".to_string()), 0x0008),
            (Error::InvalidUtf8, 0x0009),
            (
                Error::Engine(atlas_storage::Error::TableNotFound("t".to_string())),
                0x000B,
            ),
            (Error::Other("catch-all".to_string()), 0x000A),
        ]
    }

    /// Every variant reports its registered `(domain, subcode)` pair.
    #[test]
    fn code_matches_registered_pairs() {
        for (error, subcode) in sample() {
            assert_eq!(error.code(), (DOMAIN, subcode), "for {error:?}");
        }
    }

    /// No two variants share a subcode within this domain.
    #[test]
    fn subcodes_are_unique_within_domain() {
        let mut codes: Vec<u16> = sample().into_iter().map(|(e, _)| e.code().1).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), sample().len());
    }

    /// The crate's domain prefix is `0x0200` per `docs/error-codes.md`.
    #[test]
    fn domain_prefix_is_0x0200() {
        assert_eq!(DOMAIN, 0x0200);
        for (error, _) in sample() {
            assert_eq!(error.code().0, 0x0200, "for {error:?}");
        }
    }
}
