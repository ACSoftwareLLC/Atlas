# Architecture Decision Records

ADRs record *why* Atlas is built the way it is. Each one captures a single
decision, the forces in play at the time, and the consequences we accepted.
They are the authority on intent; the code is the authority on mechanics.

## Conventions

- **Numbering:** sequential, zero-padded (`0001-engine-choice.md`), never
  reused. New ADRs take the next free number even if an earlier one was
  withdrawn.
- **Status lifecycle:** `Proposed` → `Accepted` → (`Superseded by ADR-NNNN` |
  `Withdrawn`). Only `Accepted` decisions bind the codebase.
- **Immutability:** accepted ADRs are never edited in substance. To change a
  decision, write a new ADR that supersedes the old one and update the old
  one's status line (and nothing else). Typo/link fixes are fine.
- **Scope:** one decision per ADR. If a document needs "and also…", split it.
- **Format:** Markdown, fields below. Keep them tight — a page, not a chapter.

## Template

```markdown
# ADR-NNNN: Short title in the imperative

- **Status:** Proposed | Accepted | Superseded by ADR-NNNN | Withdrawn
- **Date:** YYYY-MM-DD

## Context

The forces at play: requirements, constraints, what made this decision
necessary *now*. Include the alternatives that were on the table.

## Decision

What we will do, stated so an implementer can act on it without guessing.

## Consequences

What becomes easier, what becomes harder, and what we explicitly accept.
Revisit triggers, if any.

## Alternatives considered

Each serious alternative and the specific reason it lost (not just "worse").
```

## Index

| ADR | Title | Status |
| ----- | ------- | -------- |
| [0001](0001-embed-sqlite-per-node-engine.md) | Embed SQLite as the per-node engine | Accepted |
| [0002](0002-framed-binary-wire-protocol.md) | Framed binary client protocol | Accepted |
| [0003](0003-consistency-model.md) | Consistency model | Accepted |
| [0004](0004-raft-metadata-and-partition-replication.md) | Raft metadata + partition replication | Accepted |
| [0005](0005-table-segment-format.md) | Table segment format (deferred) | Accepted |
| [0006](0006-query-execution-boundary.md) | Query execution boundary — hybrid passthrough | Accepted |
| [0007](0007-replication-determinism.md) | Replication determinism policy for partition Raft groups | Accepted |
| [0008](0008-protocol-completions.md) | Protocol completions — correlation, frame limits, chunked transfer | Accepted |
| [0009](0009-catalog-truth-and-ddl-atomicity.md) | Catalog source of truth and DDL atomicity | Accepted |
| [0010](0010-executor-concurrency-model.md) | Executor concurrency model — sync batch-grain core, async shell | Accepted |
