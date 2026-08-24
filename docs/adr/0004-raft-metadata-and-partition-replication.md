# ADR-0004: Raft-replicated metadata + partition-level replication

- **Status:** Accepted
- **Date:** 2026-08-23

## Context

Milestone 1.4 confirms or revises the default replication shape. Atlas needs
(§6): replicated catalog/metadata, partitioned tables with per-partition
replication, replicated object metadata, and failover with catch-up — under
the consistency promises of ADR-0003 (linearizable metadata, snapshot-isolated
tables) and the engine choice of ADR-0001 (SQLite per partition).

The common industry shape — Raft for metadata plus leader-follower replication
per data shard — fits; the open questions are *what exactly each Raft group
replicates* and *quorum writes vs. replicated logs* at the partition level.

## Decision

Confirm the default shape, with these specifics:

1. **Catalog/metadata: one small Raft group** owning all catalog mutations
   (DDL, buckets, object registry entries, partition map, placement). The
   state machine is deterministic apply-on-log-entry; snapshots of the state
   machine install onto joining nodes (6.5). This group is the locus of
   ADR-0003's linearizable metadata.
2. **Table partitions: Raft-per-partition.** Each partition is replicated by
   its own Raft group whose state machine is that partition's SQLite file
   (the dqlite pattern). The group's log carries committed DML as
   statement/batch records; a follower applies them to its local copy;
   catch-up after failure is log replay plus snapshot install.
   - Chosen over **blind quorum writes** (leader forwards each write to a
     majority, no log): quorum writes have no catch-up story for a
     rejoining replica and no bounded-failover guarantee — you end up
     building a log anyway.
   - Chosen over **one big Raft group for all partitions**: it serializes
     all table writes cluster-wide and couples partition placement to
     metadata placement; groups must be per-partition for independent
     placement (6.7) and independent failover (7.9).
3. **Cross-partition transactions (milestone 6.12): 2PC coordinated across
   partition Raft groups** — a coordinator drives prepare/commit through each
   participant group's log, with deadlock-avoiding deadlines and
   coordinator-failure recovery. Chosen over "one global Raft group for
   multi-partition writes" for the same decoupling reasons as (2).
4. **Object bytes: leader-mirrored at replication factor RF.** The owning
   node writes blob replicas to RF peers' local stores (temp + rename +
   register, per ADR-0003); bytes are immutable and checksummed, so mirror
   order doesn't matter. Metadata is authoritative in the catalog group;
   bytes are re-mirrored by background repair if a node dies. Erasure coding
   stays on the backlog.
5. **Raft implementation:** evaluate [`openraft`] at milestone 6.4 vs.
   hand-rolling. Default intent is openraft (log/snapshot plumbing is
   correctness-critical and unglamorous); hand-rolling wins only if
   integration with per-partition SQLite state machines costs more than a
   careful Raft implementation would.

## Consequences

**Positive**

- Failover is election + log replay: bounded, testable, chaos-friendly
  (7.12's crash-consistency verifier has a precise property to check).
- Metadata consistency is delegated to one well-understood mechanism.
- Partitions place and fail over independently — required for rebalancing
  (7.8) without cluster-wide stalls.

**Negative (accepted)**

- Many small Raft groups (one per partition): heartbeat and election chatter
  scales with partition count — acceptable at v1 scale; batching/tuning if it
  bites.
- Statement-log replication of DML is coarser than byte-level WAL shipping;
  large batched writes replicate as large log entries.
- 2PC adds a coordinator-failure window, mitigated by deadlines + recovery
  procedure (6.12) and exercised by chaos CI (7.12).

## Alternatives considered

- **Quorum writes per partition** — see (2); no catch-up/failover story.
- **Global Raft for everything (tables included)** — simple, but makes every
  write cluster-serialized and placement uniform; antithetical to
  partitioning.
- **Primary-backback without consensus (async WAL shipping only)** — loses
  the linearizable-metadata promise of ADR-0003 and makes failover
  loss-tolerant; unacceptable for object registry correctness.
- **CRDT/eventual catalog** — same rejection as ADR-0003's eventual-metadata
  alternative.

[`openraft`]: https://github.com/databendlabs/openraft
