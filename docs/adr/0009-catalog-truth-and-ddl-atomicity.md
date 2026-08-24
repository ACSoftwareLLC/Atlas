# ADR-0009: Catalog source of truth and DDL atomicity

- **Status:** Accepted
- **Date:** 2026-08-24

## Context

Milestone 2.10 gives Atlas its own persisted catalog, while every managed
table partition is a SQLite file with its own `sqlite_schema`. Two stores
can describe the same table; `ALTER TABLE`/`CREATE`/`DROP` must affect
both, and there is no cross-file atomic commit. A crash between the two
writes leaves catalog/engine drift — a silent-corruption class that
surface at milestone 2/3, not 6. Nothing in ADRs 1–5 resolves this seam.

## Decision

**One source of truth per fact, with reconciliation:**

1. **Managed tables: the engine is authoritative.** A table's column
   schema, indexes, and row data live in the partition's SQLite file
   (each file carries its `CREATE TABLE` / `CREATE INDEX` statements). The
   Atlas catalog holds a **derived projection** of these facts — refreshed
   from engine truth, never independently written for managed-table
   schema.
2. **Everything else: the catalog is authoritative.** Databases,
   buckets, the object registry, external tables, and (milestone 6) the
   partition map and placement are catalog facts; no engine state shadows
   them.
3. **DDL ordering: engine first, catalog second.** `CREATE/DROP/ALTER`
   on managed tables applies to the engine (durable commit), then updates
   the catalog projection from the *applied result* (not the request). A
   crash between the two is repaired at startup: the catalog projection is
   reconciled against engine truth (adopt durable tables missing from the
   projection; drop projection rows whose tables are gone). **Engine wins**
   for managed-table facts, always.
4. **The reconciliation is tested, not trusted.** A crash-between-phases
   test (kill -9 between engine commit and catalog write → restart → no
   drift) is part of step 2.10/2.16 from day one.

## Consequences

**Positive**

- No distributed transaction between catalog and engine; the classic
  two-writer bug class is designed out rather than coordinated away.
- Startup reconciliation doubles as a consistency checker for backups and
  restore drills (milestone 8).
- Composes with milestone 6: the catalog group replicates authoritative
  metadata; partition groups replicate engine truth; the projection rule
  tells every replica how to re-derive the view.

**Negative (accepted)**

- The catalog projection is eventually consistent *within a node* (until
  the post-DDL refresh); read-your-writes for DDL is provided by doing the
  refresh synchronously before the statement ACK — a documented engine
  constraint, not a Raft wait (ADR-0003 §2 applies to cluster metadata,
  which this is not).
- Reconciliation adds a startup cost proportional to partition count.

## Alternatives considered

- **Catalog authoritative for schema (engine derived)** — pushes schema
  truth away from the storage that must satisfy it; every engine open
  needs a catalog check, and DROP/ALTER gets a reverse-order crash
  window. Rejected.
- **Two-phase DDL journal** (write-ahead intent log spanning both stores)
  — correct but adds a recovery subsystem for a seam that single-source
  truth + reconciliation eliminates. Rejected for v1; revisit if
  reconciliation proves too slow at scale.
