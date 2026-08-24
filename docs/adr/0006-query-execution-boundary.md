# ADR-0006: Query execution boundary — hybrid passthrough

- **Status:** Accepted
- **Date:** 2026-08-24

## Context

ADR-0001 says managed-table operations "compile to SQL/DML executed by
SQLite" while `atlas-sql` builds its own lexer/parser/planner/executor
regardless (milestones 2.6–2.9 are unconditional). Read together with
MILESTONES 3.14–3.18 — a full logical/physical plan layer, join-order
heuristics, index-vs-scan selection, Atlas-maintained secondary indexes —
the design straddles two executors and never answers the load-bearing
question: **who executes a query that joins a managed table to
`'file.csv'`?** Such a query can run in neither engine alone as specified.

The ambiguity sits directly under the contracts [BATCHES.md](../BATCHES.md)
requires pinned before fan-out: C2 ("predicate scans" — with what predicate
representation, given `atlas-storage` must never link `atlas-sql`?), C3, and
the 3.20 conformance harness. Deciding it later means rewriting the engine
trait and the DML path at milestone 6.

Options:

1. **Pure passthrough** — SQLite executes all pure managed-table queries;
   Atlas parses for validation/routing only.
2. **Atlas executor for everything** — pull rows out of SQLite through the
   engine trait and execute all queries in `atlas-sql`'s executor.
3. **Hybrid: source-dependent routing** — passthrough when every table
   source is a managed table that SQLite can fully execute; Atlas executor
   whenever any source (or any feature SQLite can't host) requires it.

## Decision

**Option 3, stated as two rules:**

1. **Rule of routing.** A query whose `FROM` sources are all managed tables
   (no file literals, no table functions, no external tables, no virtual
   object tables) is **rewritten to SQL text and passed through to the
   partition's SQLite engine** after Atlas parses and validates it. Atlas's
   planner does not plan, optimize, or re-execute these; SQLite's optimizer
   and indexes (created via `CREATE INDEX` passthrough) serve them. Any
   query touching a file/object source executes in Atlas's own executor,
   reading managed-table rows through the engine trait as a row source.
2. **Rule of fidelity.** Because Atlas's executor evaluates expressions
   over managed-table rows (mixed queries), it must implement SQLite
   expression semantics — affinity coercion, storage-class comparison
   ordering, NULL three-valued logic, collations — exactly, and is
   differential-tested against SQLite (ADR-0001's oracle role) for both
   paths separately.

Consequences for the plan (applied in [MILESTONES.md](../../MILESTONES.md)):

- 3.14–3.18 are re-cut for path B (see MILESTONES): Atlas's logical/physical
  plan layer applies to the **Atlas-executed path only**; there is no
  Atlas-maintained secondary-index machinery (indexes are SQLite's,
  passthrough DDL); join ordering for pure-table queries is SQLite's job.
- The engine trait (C2) needs a row-source read API (scan with pushdown
  expressed in **C1 value vocabulary**, not SQL AST) *in addition to* the
  execute-SQL-text path. This resolves the "predicate scans vs. storage
  never links SQL" contradiction: predicates are a small `Value`-typed
  expression subset defined in `atlas-storage`, mirrored into SQL text by
  the SQLite backend internally.
- The 3.20 conformance corpus is split and reported **per path**
  (passthrough vs. Atlas-executed); mixed-path golden fixtures are mandatory
  from 3.20 onward.

## Consequences

**Positive**

- Milestone 3's largest block (planner/optimizer/index work) shrinks to what
  mixed queries need; SQLite's optimizer serves the pure-table majority.
- One execution path per query, chosen by routing rule — no two engines must
  produce identical plans, only identical results, enforced per path by the
  split conformance harness.
- Engine trait stays honest: `atlas-storage` defines its own predicate
  vocabulary; no dependency inversion.

**Negative (accepted)**

- Two code paths with SQLite semantics exist (SQLite itself, and Atlas's
  expression evaluator); drift risk is contained by per-path differential
  testing but not eliminated.
- Mixed queries pull rows through the trait boundary — no SQLite-side
  expression execution for them beyond pushed-down predicates.
- Distribution (milestone 6.9) routes at query level; per-partition
  passthrough composes, but scatter-gather of mixed queries inherits the
  Atlas-executor semantics burden.

## Alternatives considered

- **Option 1 (pure passthrough everywhere)** — collapses milestone 3
  further, but makes files-as-tables (milestone 4, the differentiator)
  impossible without loading file contents into SQLite; rejected.
- **Option 2 (Atlas executor for everything)** — single executor, but
  reimplements SQLite's planner/optimizer for zero user-visible gain and
  re-owns most of path A's cost that ADR-0001 just deferred; rejected.
- **Status quo (leave ambiguous)** — guarantees a C2/C3 rewrite when the
  first mixed query is built; rejected as the most expensive option.
