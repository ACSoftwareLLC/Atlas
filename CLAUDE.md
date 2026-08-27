# CLAUDE.md

Atlas is an open-source distributed database in Rust: structured **tables**
and unstructured **objects/files**, both queryable through a single SQL
interface with SQLite's dialect and semantics. v0.1 is a single binary as a
one-node "cluster"; distribution slots in behind interfaces from day one.

## Roadmap & current state

- [TODO.md](TODO.md) — full feature backlog (§0–§9).
- [MILESTONES.md](MILESTONES.md) — the working plan: 8 milestones, numbered
  steps (`X.Y`), dependency-ordered, exit criteria per milestone. Reference
  step numbers in commits, PRs, and doc comments (the codebase already does).
- Status: milestones 1–2 complete — the single-node walking skeleton works
  end-to-end (CREATE TABLE → INSERT → SELECT … WHERE over TCP via the CLI or
  wire protocol, durable across restart and across kill -9 crash recovery),
  with E2E/crash-recovery suites, `just demo`, and CI wiring shipped (batch
  B11). Distribution and object storage are milestone 3+ per [TODO.md](TODO.md).
  ADRs 0001–0010 accepted (ADR-0010 = executor concurrency model).

## Authority on decisions

[docs/adr/](docs/adr/README.md) ADRs are binding once `Accepted`. Key ones:

- **ADR-0001:** embed SQLite via `rusqlite` as the per-node engine, one
  SQLite file per table partition, behind an engine trait. No custom storage
  engine in v1; milestone-2 steps marked *(path A)* (custom engine) are dead,
  *(path B)* (embed) is live.
- **ADR-0002:** framed binary protocol over TCP (`ATLP` magic, versioned
  handshake, skip-unknown-message-types for forward compat).
- **ADR-0003:** snapshot isolation for tables; linearizable (Raft) metadata;
  object bytes immutable once registered.
- **ADR-0004:** one Raft group for the catalog, Raft-per-partition for table
  data, leader-mirrored object bytes.
- **ADR-0005:** no custom segment format; SQLite's file format is the
  on-disk format for managed tables.
- **ADR-0006:** hybrid execution — pure managed-table queries pass through
  to SQLite; queries touching file/object sources run in Atlas's executor;
  engine-trait predicates are expressed in the `Value` vocabulary, never
  SQL AST.
- **ADR-0007:** partition Raft logs carry leader-resolved write batches
  (constants for non-deterministic builtins, explicit rowids); snapshot
  installs are log-position-fenced; follower checksums detect divergence.
- **ADR-0008:** protocol completions — request correlation IDs, frame cap,
  chunked multi-GB transfer; loopback default bind.
- **ADR-0009:** the engine is authoritative for managed-table schema; the
  catalog holds a reconciled projection; DDL applies engine-first.

Accepted ADRs are never edited in substance — supersede, don't rewrite.

When SQLite-dialect behavior is ambiguous, the answer is "whatever SQLite
does"; the embedded engine doubles as the differential-testing oracle.

## Layout

```
crates/atlas-server    node binary: config, logging, listener, sessions
crates/atlas-storage   engine trait + SQLite-backed implementation (ADR-0001)
crates/atlas-sql       lexer, parser, planner, executor (SQLite dialect)
crates/atlas-catalog   databases/tables/columns, buckets, object registry
crates/atlas-objstore  blob store: PUT/GET/DELETE/LIST, integrity, compression
crates/atlas-dist      membership, RPC, routing, replication (milestone 6+)
crates/atlas-cli       client CLI: connect, run SQL, render tables
docs/adr/              decision records
```

## Commands

Standard Cargo workspace:

```
cargo build / cargo test        # or cargo nextest
cargo clippy --all-targets      # warnings are denied in CI
cargo fmt
cargo deny check                # licenses + advisories
```

## Conventions

- **Errors:** every crate has `src/error.rs` — `#[non_exhaustive]` thiserror
  enum, `Result<T>` alias, and `Error::code() -> (u16, u16)` returning a
  stable `(domain, subcode)` wire pair. Domains are per-crate:
  `0x0100` server, `0x0200` sql, `0x0300` storage, `0x0400` catalog,
  `0x0500` objstore, `0x0600` dist, `0x0700` cli. Subcodes are never renumbered once
  shipped; the registry lives in `docs/error-codes.md`.
- **Docs:** every module has `//!` docs and every public item/field a `///`
  comment, with markdown links to the governing ADR and milestone step
  (e.g. "per ADR-0001", "milestone 2.5"). Match that density.
- **Config:** `atlas-server` config loads via figment — built-in defaults ←
  `atlas.toml` (or `--config`) ← `ATLAS_*` env. Everything validates at
  startup; fail fast, never at first use. `bind_port = 0` means ephemeral
  (test harness relies on it).
- **No speculative code:** TODO items like "pluggable S3 backend" ship the
  trait shaped for it but only the local-FS implementation. Auth/TLS are
  deferred but keep hook points.
