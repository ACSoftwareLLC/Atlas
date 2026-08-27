//! Atlas object store.
//!
//! `atlas-objstore` is the blob store behind the unstructured side of
//! Atlas: PUT/GET/DELETE/LIST over immutable object bytes, integrity
//! verification, and compression. Object bytes are immutable once
//! registered and mirrored from the leader, per ADR-0003/ADR-0004;
//! multi-gigabyte transfers are chunked per ADR-0008. Shaped so a
//! remote backend (e.g. S3) can slot in later; v0 ships only the
//! local-filesystem implementation.
//!
//! Skeleton only in B0 (milestone 1.6).

pub mod error;

pub use error::{Error, Result};

/// This crate's name, as addressed in logs and diagnostics.
pub const NAME: &str = "atlas-objstore";
