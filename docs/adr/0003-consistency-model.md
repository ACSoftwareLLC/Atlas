# ADR-0003: Consistency model

- **Status:** Accepted
- **Date:** 2026-08-23

## Context

Milestone 1.3 asks for two separate calls, because Atlas stores two kinds of
state with different access patterns:

- **Table data** — high-rate DML, partitioned (post-milestone-6), read by SQL
  queries whose semantics are SQLite's. SQLite itself provides serializable
  snapshots per connection; we must decide what *we* promise.
- **Metadata** (catalog: databases/tables/columns; buckets; the object
  registry) — low-rate, small, replicated (per ADR-0004), and *visible to
  queries*: `CREATE TABLE` then `SELECT`, `atlas put` then
  `SELECT * FROM objects IN bucket`.

The forces: users of an SQL database expect read-your-writes for DDL and
object uploads; they do not expect cluster-wide strict serializability for
multi-partition reads at any cost; and everything must survive milestone-7
failover without anomaly stories.

## Decision

1. **Tables: snapshot isolation.**
   - Single node (milestones 2–5): each statement/transaction reads from a
     consistent snapshot provided by the engine (SQLite's own snapshot
     semantics under ADR-0001); writers never block readers, readers never
     block writers; write-write conflicts on the same rows serialize.
   - Multi-partition (milestones 6–7): the coordinator attaches a **snapshot
     token** (engine-visible read sequence) to a distributed read so all
     partitions observe a coherent cut. Until 7.7 lands, distributed reads
     are *per-partition latest* with a documented staleness bound — CLI and
     docs state this plainly rather than implying cluster SI.
2. **Metadata: strong (linearizable), via the Raft-replicated catalog**
   (ADR-0004). A successful `CREATE/DROP/ALTER`, `CREATE/DROP BUCKET`, or
   object `PUT` is committed (Raft-acked) before its acknowledgment; any
   later read — from any node — observes it. Read-your-writes for metadata is
   a hard promise: no eventual consistency on the catalog or object registry.
3. **Object bytes: immutable once registered.** A `PUT` writes to a temp
   location, fsyncs, atomically renames, then registers in the catalog; only
   registration makes it visible. Overwrite publishes a new immutable
   generation; the old generation is reclaimed only after the registry
   cutover. Consequence: strong metadata + immutable bytes ⇒ no torn or
   partially-visible object reads, ever.

## Consequences

**Positive**

- `put`-then-query and `CREATE`-then-`SELECT` never surprise.
- Object reads need no locks: immutability replaces coordination.
- Table semantics match user expectations from SQLite while leaving room for
  the distributed machinery of milestones 6–7.

**Negative (accepted)**

- Every DDL/upload pays a Raft round trip — acceptable at metadata rates;
  table DML never touches the metadata Raft group.
- Cluster-wide table SI arrives only with snapshot tokens (7.7); the
  interim per-partition-latest behavior must be clearly documented, not
  silent.
- Snapshot tokens require engine cooperation; under ADR-0001 they will be
  approximated from SQLite read snapshots until (if ever) ADR-0001's revisit
  triggers fire.

## Alternatives considered

- **Eventual consistency for object metadata** — cheaper on the write path
  (no Raft wait), but a successful upload that a subsequent query can't see
  is a support-ticket generator and makes `INSERT INTO t SELECT * FROM
  objects…` semantics undefinable. Rejected.
- **Strict serializability for tables** — stronger than SQLite's own
  semantics, unimplementable across partitions without a global ordering
  mechanism (total-order broadcast or lock-heavy coordination) whose cost
  cannot be justified pre-milestone-7. Rejected; snapshot isolation matches
  the dialect's behavior.
- **Read-committed per statement** — weaker than SQLite, would break
  statement-level consistency users already rely on. Rejected.
