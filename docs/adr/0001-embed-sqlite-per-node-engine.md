# ADR-0001: Embed SQLite as the per-node engine

- **Status:** Accepted
- **Date:** 2026-08-23

## Context

TODO §0 calls this the highest-leverage open decision: it gates all of
milestone 2 (steps 2.2–2.4 are the custom-engine path; 2.5 is the embed path)
and shapes milestones 6–7. Two candidates:

1. **Custom storage engine** — hand-built WAL, memtable, immutable segments,
   indexes, compaction (§2 of TODO). Full control: MVCC and snapshot tokens
   designed for distribution, a WAL designed for shipping, segment formats
   that could eventually unify table and object storage.
2. **Embed SQLite via `rusqlite`** (the rqlite/dqlite pattern) — SQLite as
   the durable per-partition engine under an engine trait.

Constraints that frame the choice:

- Atlas's identity is *SQLite dialect and semantics, as close as possible*.
  Milestone 3 is a full-dialect conformance program (sqllogictest corpus with
  a pass-rate ratchet).
- The SQL layer (lexer, parser, planner, executor — `atlas-sql`) is built
  regardless: milestone 2 defines steps 2.6–2.9 unconditionally, because the
  milestone-4 file-scan path (`SELECT * FROM 'file.csv'` with predicate
  pushdown into Parquet readers, parallel scans) cannot be executed *inside*
  SQLite anyway.
- v0.1 is a single binary acting as a one-node cluster; distribution (§6)
  needs partition-friendly engines, snapshot reads, and WAL catch-up.

## Decision

Embed SQLite via `rusqlite` (bundled feature) as the per-node engine, behind
the engine trait defined in milestone 2.1:

- **One SQLite database file per table partition.** The partition is the unit
  of placement and replication (per ADR-0004); its durable representation is
  a SQLite file managed through the engine trait.
- **Managed-table operations compile to SQL/DML executed by SQLite**
  (milestone 2.5: connection lifecycle, pragmas, translation of internal
  ops). `atlas-sql` plans and dispatches; SQLite guarantees local durability,
  transactions, indexing, and crash recovery.
- **Ad-hoc file scans never touch SQLite.** Milestone 4's file readers feed
  `atlas-sql`'s own executor directly; this is by design, not a workaround.
- **The engine trait is the seam.** A custom engine (milestone-2 steps 2.2–2.4
  and ADR-0005's segment format) remains implementable later without
  redesigning anything above the trait.

### Revisit triggers

Switch to (or add) a custom engine if any of these measurably bites:

- Per-partition single-writer throughput becomes the ceiling for target
  workloads (SQLite serializes writers per database file).
- Milestone 7.9 failover proves too coarse without a WAL we control
  (statement-log catch-up vs. byte-level WAL shipping).
- Cluster-wide snapshot tokens (7.7) cannot be approximated acceptably from
  SQLite's per-partition snapshot semantics.

## Consequences

**Positive**

- Crash recovery, B-tree indexes, local transactions, and battle-tested
  durability arrive on day one; milestone 2's skeleton is small and its
  2.16 kill-test exercises SQLite, not our WAL code.
- Dialect conformance can be *differential-tested against real SQLite* — the
  embedded engine is the oracle for the `atlas-sql` layer.
- Engineering effort concentrates on Atlas's differentiators: files as
  tables, the object store, distribution.

**Negative (accepted)**

- Storage-format decisions (column stats, dictionary/RLE encoding, bloom
  filters, compaction tuning) move to the backlog; ADR-0005 is deferred.
- Per-partition single-writer; write scaling comes from more partitions, not
  faster partitions.
- Distributed snapshot reads are approximated until milestone 7.7 (per
  ADR-0003).
- Backup/restore rides SQLite's online backup / `VACUUM INTO` rather than a
  format we own.

## Alternatives considered

- **Custom storage engine now** — coherent long-term foundation, but it puts
  the entire correctness burden (WAL replay, crash consistency, compaction,
  index maintenance) on us before any user-visible value ships, and dialect
  fidelity — the project's stated core — would rest on an unproven engine for
  its first years. Rejected for sequencing, not permanently (revisit triggers
  above).
- **Hybrid: custom engine for objects, SQLite for tables** — the split
  *is* effectively what we're doing (object bytes are blobs, not SQLite
  data); making the table side custom too buys nothing until a revisit
  trigger fires.
