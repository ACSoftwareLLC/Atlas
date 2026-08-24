# ADR-0005: Table segment format — deferred (SQLite file per partition)

- **Status:** Accepted
- **Date:** 2026-08-23

## Context

Milestone 1.5 decides the managed-table segment format: a custom
row/columnar format, or Parquet/Arrow-based segments. Per the milestone, this
decision is **moot if ADR-0001 embeds SQLite** — it does.

## Decision

**Defer the segment format question entirely.** Under ADR-0001, each
partition's durable representation is a SQLite database file; SQLite's file
format *is* the on-disk format for managed tables, and Atlas defines no
segment format of its own in v1.

Two related clarifications, so this deferral isn't misread later:

1. **Parquet/Arrow is not dead — it moves to the read side.** Milestone 4's
   external-file readers (Parquet footer-driven schemas, row-group streaming,
   predicate/projection pushdown) use Arrow/Parquet as an *interchange* for
   files users bring. That is independent of managed-table storage and
   proceeds regardless of this ADR.
2. **The "turbo" backlog items** (dictionary/RLE encoding, per-segment column
   stats, bloom filters, compaction tuning) presuppose a custom segment
   format and remain parked until a custom engine exists.

### Revisit triggers

Same as ADR-0001 (this ADR un-defers exactly when the engine decision
reopens): per-partition write ceiling, WAL-shipping granularity for failover,
or cluster-wide snapshot tokens forcing engine ownership. At that point the
live question becomes *custom row-group segments vs. Parquet-based segments
with an Atlas WAL* — to be answered by a superseding ADR with
write-amplification and scan-throughput data in hand.

## Consequences

**Positive**

- Zero format-engineering cost in v1; durability and space management
  (auto-checkpoint, `VACUUM`) inherited from SQLite.
- One less correctness-critical subsystem before the first user-visible
  milestone.

**Negative (accepted)**

- No per-segment column stats or bloom filters for predicate pruning below
  the table level; planner relies on SQLite indexes.
- Analytics scans of managed tables read through SQLite, not columnar
  segments — the columnar-replicas backlog item (§9) is the eventual answer
  for heavy analytics, not a new managed format.

## Alternatives considered

- **Custom segments now** — rejected by ADR-0001's sequencing argument.
- **Parquet-based managed storage with an Atlas WAL on top** — attractive
  for scan performance, but it re-implements the transactional layer
  (that WAL *is* a storage engine) and contradicts the embedded-engine
  decision; parked with the revisit triggers.
