# ADR-0007: Replication determinism policy for partition Raft groups

- **Status:** Accepted
- **Date:** 2026-08-24

## Context

ADR-0004(2) specifies Raft-per-partition whose log "carries committed DML
as statement/batch records; a follower applies them to its local copy."
Plain SQLite is **not** a deterministic state machine under statement
replay: milestone 3.7/3.8 builtins (`random()`, `last_insert_rowid()`,
`changes()`, `date('now')`/`datetime('now')`, `'localtime'` modifiers),
rowid/AUTOINCREMENT allocation, and `sqlite_sequence` bookkeeping can all
produce different committed state on a follower than on the leader. Any
single divergence is permanent and compounding. This is precisely why dqlite
replicates WAL frames via a patched VFS; rqlite documents statement replay
as a known limitation.

ADR-0004's "deterministic apply-on-log-entry" is asserted, not designed.
Since accepted ADRs bind and are superseded rather than edited, this policy
must be written down before milestone 6.4 casts the engine trait's write
API in replicated form. This ADR amends ADR-0004's mechanism **without
superseding its decision** (the shape — Raft-per-partition, statement/batch
records — is unchanged; the determinism policy fills a gap it left open).

## Decision

Partition Raft log entries carry **parameterized write batches with
leader-resolved values**, per the following rules:

1. **Rewrite-to-constant at log-append time.** Before a DML batch enters
   the Raft log, the leader evaluates every non-deterministic expression
   (`random()`, `'now'` and time modifiers, `last_insert_rowid()`,
   `changes()`, `sqlite_version()`-adjacent session state) and replaces it
   with the literal value it computed. Followers apply only literal,
   parameterized statements — replay is a pure function of (prior state,
   log entry).
2. **Explicit rowid/AUTOINCREMENT policy.** The log record for an INSERT
   includes the exact rowid values the leader assigned (including
   AUTOINCREMENT-derived ones); followers insert those rowids verbatim
   (`sqlite_sequence` state thereby matches). Rowid allocation happens once,
   at the leader, never on followers.
3. **RETURNING values are log-resolved.** If/when `RETURNING` (3.11) ships
   on the replicated path, its result values are captured at the leader and
   recorded in the log entry, not recomputed by followers.
4. **Snapshot installs are log-position-fenced.** A snapshot handed to a
   rejoining/adding replica is taken inside a read transaction (SQLite
   online backup / `VACUUM INTO`) and stamped with the exact Raft log index
   and term it corresponds to; the follower truncates/replays from that
   fence. Unfenced snapshots are a divergence trap and are forbidden.
5. **Divergence detection is continuous, not assumed away.** A periodic
   partition checksum (hash over table contents in deterministic scan
   order, keyed by rowid) runs on followers and is compared at/behind the
   leader; a mismatch fails loudly (metric + status), never silently
   repairs. The 7.12 chaos verifier treats "all replicas bit-equivalent at
   the content level" as a checked property, not an assumption.
6. **Bounded non-determinism escape hatch.** If a statement's
   non-determinism cannot be rewritten to constants (user-defined
   non-deterministic functions, if ever introduced), the leader rejects it
   on the replicated path with a documented error rather than replicating
   divergence.

## Consequences

**Positive**

- "Deterministic apply" becomes falsifiable: rules 4–5 make divergence
  detectable and rule 1–3 make it preventable.
- The engine trait's replicated-write signature is derivable now (batched,
  parameterized, rowid-explicit records) — no milestone-6 rewrite.
- No patched SQLite / custom VFS fork (the dqlite cost) is required for
  v1; that option remains a fallback if the value-rewrite layer proves
  lossy in practice.

**Negative (accepted)**

- The leader must evaluate and rewrite every batch pre-log-append: a small
  write-path cost and a new component (the rewriter) with its own test
  matrix.
- `last_insert_rowid()`/`changes()` become leader-truth values on the
  replicated path; documented as a dialect delta if ever observable.
- Checksum comparison costs background CPU and I/O at v1 scale; acceptable,
  tunable.

## Alternatives considered

- **Byte-level WAL-frame replication (dqlite pattern)** — removes the
  determinism problem entirely but requires a custom VFS and tight SQLite
  version coupling; kept as the documented fallback, not the default.
- **Forbid all non-deterministic builtins in managed tables** — simplest,
  but violates the stated core identity (SQLite dialect fidelity); rejected.
- **Do nothing (assume determinism)** — silent divergence, unbounded
  repair cost; rejected as unfalsifiable.
