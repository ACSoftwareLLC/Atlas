# Atlas — Milestone Plan

Granular breakdown of [TODO.md](TODO.md) into milestones with numbered steps
(`X.Y` = step Y of milestone X). Steps within a milestone are in dependency
order. Each milestone ends with exit criteria — the demo/test that proves it's
done.

**Mapping to TODO.md's suggested order:** TODO M1 → milestones 1–2 · TODO M2 →
milestones 3–4 · TODO M3 → milestone 5 · TODO M4 → milestone 6 · TODO M5 →
milestone 7 · §8 ops → milestone 8 · §9 → backlog.

**Release cut (v0.1):** **v0.1 = milestones 1–5** — single-node Atlas with the
full local dialect, files-as-tables, and the object store, feature-frozen at
milestone-5 exit criteria. Distribution (milestones 6–7) is v0.2+; milestone-8
hardening spans both. The differentiators ship inside v0.1 by design; a
preview cut may be taken once milestone 4 lands.

**Branch point:** step 1.1 (engine decision) gates milestone 2 — steps marked
**(path A)** apply only to a custom storage engine, **(path B)** only to
embedding SQLite via `rusqlite`. Do one path, not both.

---

## Milestone 1 — Foundations & Decisions (§0, §1)

- [x] **1.1** Decide per-node engine: embed SQLite via `rusqlite` vs. custom
      storage engine — the highest-leverage open decision; write ADR-0001 with
      the trade-off analysis (dialect fidelity vs. object/table unification)
- [x] **1.2** Decide client↔server protocol: framed binary vs. JSON-over-HTTP
      vs. gRPC (ADR-0002); requirement: versioned from day one, easy to evolve
- [x] **1.3** Decide consistency model: snapshot isolation for tables; strong
      vs. eventual for object metadata (ADR-0003)
- [x] **1.4** Decide replication approach: Raft-replicated metadata +
      partition-level replication is the default shape — confirm or revise
      (ADR-0004, determinism policy in ADR-0007)
- [x] **1.5** Decide table segment format: custom vs. Parquet/Arrow-based
      (ADR-0005; moot if 1.1 picks path B)
- [ ] **1.6** Cargo workspace with crates: `atlas-server`, `atlas-storage`,
      `atlas-sql`, `atlas-catalog`, `atlas-dist`, `atlas-objstore`, `atlas-cli`,
      plus `docs/` and `docs/adr/`
- [ ] **1.7** Pin toolchain: `rust-toolchain.toml`, MSRV, shared
      `[workspace.dependencies]` and `[workspace.lints]`
- [ ] **1.8** Dev tooling: rustfmt config, clippy (deny warnings in CI),
      `cargo-nextest`, `cargo-deny` (licenses + advisories)
- [ ] **1.9** Error taxonomy: per-crate `thiserror` types, common `Result`
      alias, stable error codes/subcodes for the wire protocol
- [ ] **1.10** Config loading: file + env overrides — ports, data dirs, node
      ID, peer/replica lists; validation and sane defaults
- [ ] **1.11** Logging: `tracing` + subscriber, structured JSON mode,
      per-module level control
- [ ] **1.12** CI skeleton: fmt check, clippy, cargo-deny, build all crates,
      unit tests, `cargo doc`
- [ ] **1.13** Integration-test harness v0: spawn N nodes on localhost (temp
      dirs, random ports), SQL client helper, deterministic cleanup
- [ ] **1.14** Repo hygiene: README, Makefile/justfile targets
      (`build`/`test`/`lint`), PR/issue templates, ADR conventions

**Exit criteria:** green CI on an empty-but-compiling workspace, five ADRs
merged, harness can spawn/stop a placeholder node.

---

## Milestone 2 — Walking Skeleton (TODO M1; §2-min, §4-min, §7-min)

Single node, end-to-end: `CREATE TABLE` → `INSERT` → `SELECT … WHERE` through
the `atlas` CLI, durable across restart.

- [ ] **2.1** Define the engine trait boundary (distribution slots in behind
      it later): table lifecycle, batched writes, predicate scans, snapshot
      handles
- [ ] **2.2** **(path A)** Row/record format: header, type tags, null bitmap,
      schema encoding + layout version
- [ ] **2.3** **(path A)** WAL: append, fsync-on-commit policy, replay on
      startup, truncation/checkpoint
- [ ] **2.4** **(path A)** Memtable + immutable segment files + flush pipeline
      (first cut; compaction comes later)
- [ ] **2.5** **(path B)** `rusqlite` integration behind the engine trait:
      connection lifecycle, pragmas (WAL journal mode mandated — ADR-0003's
      readers/writers-don't-block promise holds only under WAL), translation
      of internal ops to SQL
- [ ] **2.6** SQL lexer: keywords, identifiers with SQLite quoting (`"x"`,
      `[x]`, `` `x` ``), literals (string/numeric/blob `x'…'`), operators,
      comments
- [ ] **2.7** Parser subset: `CREATE TABLE` (column defs, types → affinity,
      `NOT NULL`, `PRIMARY KEY`), `INSERT … VALUES`, `SELECT … FROM … WHERE`
- [ ] **2.8** Expression evaluator: literals, column refs, comparisons,
      arithmetic, `AND`/`OR`/`NOT`, NULL three-valued logic
- [ ] **2.9** Executor v0: sequential scan → filter → projection (iterator /
      Volcano style). The concurrency model (sync pull iterators vs. async
      `Stream`) is decided and recorded as an ADR before B9 fan-out, so 4.9
      parallel scans and 7.1 exchange never force an executor rewrite
- [ ] **2.10** Catalog v0: databases → tables/columns in memory, persisted to
      disk, survives restart. Per ADR-0009: the engine is authoritative for
      managed-table schema; the catalog is a reconciled projection (engine-first
      DDL ordering, startup reconciliation, crash-between-phases test)
- [ ] **2.11** Wire protocol v1: versioned handshake, framed request/response
      (SQL text → column schema + rows | error code)
- [ ] **2.12** `atlas-server`: TCP listener, per-connection session loop,
      shutdown flag
- [ ] **2.13** `atlas` CLI v0 (clap + rustyline/reedline): connect, run SQL,
      render aligned tables, `.quit` / `.tables`, history
- [ ] **2.14** Autocommit durability: statement ACK only after commit is
      durable
- [ ] **2.15** E2E integration test: create → insert ×N → select where →
      restart node → verify rows
- [ ] **2.16** Crash-recovery test: `kill -9` mid-insert-load → restart →
      committed rows present, uncommitted absent
- [ ] **2.17** `make demo`: scripted walkthrough of the skeleton

**Exit criteria:** 2.15 and 2.16 pass in CI; a fresh clone goes from `cargo
build` to querying a durable table in one command.

---

## Milestone 3 — Complete Local SQL (TODO M2a; §3, §4)

Full SQLite dialect on one node, conformance-tested.

- [ ] **3.1** Parser completion: JOINs (`INNER`/`LEFT`/`RIGHT`/`FULL`/
      `CROSS`, `NATURAL`/`USING`/`ON`), `GROUP BY`/`HAVING`, `ORDER BY`
      (multi-key, `COLLATE`), `LIMIT`/`OFFSET`, subqueries (scalar, `IN`,
      `EXISTS`, derived tables), CTEs (incl. `WITH RECURSIVE`), `UNION`/
      `INTERSECT`/`EXCEPT` [`ALL`], `CASE`, `CAST`, `BETWEEN`, `DISTINCT`
- [ ] **3.2** SQLite dynamic typing + affinity: `TEXT`/`INTEGER`/`REAL`/
      `BLOB`/`NUMERIC` coercion on insert and comparison, storage classes,
      `typeof()`
- [ ] **3.3** NULL semantics: `IS [NOT] NULL`, `NULLS first` ordering rules,
      NULLs in unique indexes
- [ ] **3.4** Name resolution & scoping: aliases, qualified refs, ambiguity
      errors, correlated-subquery scoping
- [ ] **3.5** Collations: `BINARY` (default), `NOCASE`; hook for custom
- [ ] **3.6** Builtins — string: `length`, `substr`, `instr`, `replace`,
      `trim`/`ltrim`/`rtrim`, `upper`/`lower`, `concat`/`||`, `like`
      (`ESCAPE`), `glob`, `printf`, `hex`/`unhex`, `quote`, `unicode`, `char`
- [ ] **3.7** Builtins — math/misc: `abs`, `round`, `min`/`max` (scalar +
      aggregate), `coalesce`/`ifnull`/`nullif`, `iif`, `random`,
      `sqlite_version`, `changes`, `last_insert_rowid`
- [ ] **3.8** Builtins — date/time: `date`, `time`, `datetime`, `julianday`,
      `unixepoch`, `strftime`, modifier strings, `'now'`
- [ ] **3.9** Builtins — json1 subset: `json_valid`, `json_extract`,
      `json_array`, `json_object`, `json_quote`, `json_type`, `->` / `->>`
- [ ] **3.10** Aggregates: `count(*)`/`count(x)`, `sum`/`total`, `avg`,
      `min`/`max`, `group_concat`, `DISTINCT` aggregates, `FILTER (WHERE …)`,
      SQLite bare-column-in-aggregate rules
- [ ] **3.11** DML: `UPDATE … WHERE`, `DELETE … WHERE`, `INSERT DEFAULT
      VALUES`, multi-row `VALUES`, `INSERT OR IGNORE`/`REPLACE`, `INSERT …
      SELECT`, upsert (`ON CONFLICT`), `RETURNING`
- [ ] **3.12** DDL: `DROP TABLE`/`INDEX`, `ALTER TABLE` (`RENAME TO`, `ADD
      COLUMN`, `RENAME COLUMN`, `DROP COLUMN`), `CREATE INDEX`, `SHOW`/
      `DESCRIBE`
- [ ] **3.13** Transactions: `BEGIN` (`DEFERRED`/`IMMEDIATE`/`EXCLUSIVE`),
      `COMMIT`/`ROLLBACK`, savepoints, single-node snapshot isolation,
      interaction with autocommit
- [ ] **3.14** Logical plan layer for the **Atlas-executed path only** (any
      query touching a file/object source — per ADR-0006 pure-table queries
      pass through to SQLite and are never planned by Atlas): plan node per
      operator; `EXPLAIN` pretty-printer (passthrough queries explain via
      SQLite's own plan)
- [ ] **3.15** Basic rewrites on that plan layer: predicate pushdown (into
      file readers and the engine row-source), projection pruning, constant
      folding, subquery unnesting (`IN`/`EXISTS` → semi/anti join)
- [ ] **3.16** Optimizer v1 (rule-based, Atlas path): join ordering heuristics
      for mixed queries; pure-table join ordering and index selection are
      SQLite's job (per ADR-0006)
- [ ] **3.17** Physical plans (Atlas path): scan, filter, project, hash join,
      nested-loop join, hash aggregate, sort (in-memory; external spill
      flagged later), limit, values, CTE materialize-vs-inline
- [ ] **3.18** Secondary indexes via passthrough: `CREATE INDEX`/`DROP INDEX`
      DDL forwarded to SQLite (indexes are SQLite's, per ADR-0006); Atlas-side
      usage only through predicates pushed into the engine row-source — no
      Atlas-maintained index machinery (the old path-A wording is dead)
- [ ] **3.19** PRAGMA subset: `table_info`, `index_list`, `database_list`,
      `journal_mode`, `foreign_keys`, `busy_timeout`, `encoding`; unknown
      pragmas ignored like SQLite
- [ ] **3.20** Conformance harness: sqllogictest `.test` runner in CI; corpus
      subsets with a pass-rate ratchet; error-message spot checks. Target is
      pinned, not open-ended: curated corpus subset chosen and baseline
      recorded by end of milestone 2; exit at ≥95% on the subset, reported
      per execution path (passthrough vs. Atlas-executed, per ADR-0006);
      known-divergences doc maintained from day one
- [ ] **3.21** Result protocol richness: typed columns, NULL/BLOB/float
      encodings, error codes/subcodes, rows-affected, last-insert-id
- [ ] **3.22** Container image: multi-stage build, distroless/non-root, data
      dir on a volume; image build in CI
- [ ] **3.23** kind single-node: StatefulSet v0 (1 pod + PVC), `/health` +
      `/metrics`, CLI via port-forward, `make kind-up`
- [ ] **3.24** Regression gate: milestone-2 and milestone-3 suites pass
      through server + CLI (not just in-process)
- [ ] **3.25** CLI tab completion: SQL keywords and dot-commands, plus
      table/column names completed from the live schema (via 3.21's
      typed-column result metadata); reedline `Historian`-backed history
      already ships, this adds the completion backend

**Exit criteria:** sqllogictest pass-rate target met (set the number when the
corpus is chosen); single-node Atlas serving the full local dialect on kind.

---

## Milestone 4 — Files as Tables (TODO M2b; §5 file parts)

`SELECT * FROM 'file.csv'` and external tables, streaming and parallel.

Sequencing note: the CSV/JSONL core (4.1–4.3 and the ad-hoc-file part of
4.6) has no dependency on milestone 3 and may be interleaved with it — the
differentiator lands earlier and milestone 3's conformance grind runs behind
it.

- [ ] **4.1** File-reader abstraction: `open(source) → (schema, row stream)`;
      format registry
- [ ] **4.2** CSV reader: RFC 4180, header detection, delimiter/quote/escape
      options, malformed-row policy, streaming large fields
- [ ] **4.3** JSONL reader: per-line parse, key-union over a sample window,
      nested values kept as JSON, per-line error policy
- [ ] **4.4** Parquet reader: footer-driven schema, row-group streaming,
      predicate + projection pushdown into the reader
- [ ] **4.5** Schema inference engine: type lattice (bool < int < float <
      text), sampling window, explicit override (column list / `WITH
      SCHEMA`), inference report for the user
- [ ] **4.6** Files in `FROM`: `'file.csv'` literals, `read_csv`/`read_json`/
      `read_parquet` table functions with options, glob expansion
      (`data/*.jsonl`), documented absence of row-order guarantees
- [ ] **4.7** `CREATE EXTERNAL TABLE`: `LOCATION`/`FORMAT`/`OPTIONS`;
      catalog registration; pinned-schema vs. infer-on-read policy
- [ ] **4.8** Planner integration: file-scan operator; predicates and
      projections pushed into readers; row estimates for planning
- [ ] **4.9** Parallel scanning: per-file / per-chunk parallelism, order
      restored only where `ORDER BY` demands, hard memory cap per query
- [ ] **4.10** Edge handling: UTF-8 enforcement, BOM, CRLF, empty files,
      schema drift across globbed files (error vs. widen — decide + document)
- [ ] **4.11** Tests & benchmarks: golden outputs vs. `sqlite3 .import` and
      DuckDB; scan a larger-than-RAM file under an RSS cap in CI

**Exit criteria:** ad-hoc query over a multi-GB JSONL glob with bounded memory
and correct results, validated against a reference engine.

---

## Milestone 5 — Object Store & Ingestion (TODO M3; §5 objects, §7 CLI)

Buckets, client-side compression, SQL surface for objects, `INSERT … SELECT`
ingestion.

- [ ] **5.1** Blob store core: `PUT`/`GET`/`DELETE`/`LIST`; key-addressed
      layout, sharded directories, atomic writes (temp + rename + fsync)
- [ ] **5.2** Backend trait shaped for S3 later — local-FS implementation only
      for now, no speculative S3 code
- [ ] **5.3** Buckets: `CREATE`/`DROP BUCKET`, listing, per-bucket options
- [ ] **5.4** Object registry: catalog rows — bucket, key, content-type,
      checksum, compression algo + level, compressed/uncompressed sizes,
      timestamps, user metadata; unique on `(bucket, key)`
- [ ] **5.5** Integrity: SHA-256 over stored bytes at `PUT`, verified on
      `GET`; mismatch → error + metric
- [ ] **5.6** Client-side compression, upload: CLI compresses (zstd default;
      gzip/none negotiable) — zero server CPU on the write path; algo/level
      recorded in metadata
- [ ] **5.7** Client-side compression, download: server streams stored bytes
      verbatim; CLI decompresses based on metadata
- [ ] **5.8** Server-side decompression, query path only: streaming zstd/gzip
      decoders feeding file readers; bounded buffers; never materialize a
      whole file
- [ ] **5.9** CLI object commands: `atlas put/get/list/delete`; flags for
      `--compression`/`--level`/`--content-type`/`--meta`; progress output
- [ ] **5.10** SQL surface: `UPLOAD`/`DOWNLOAD` statements; `SELECT * FROM
      objects IN bucket` virtual table; functions `read_text(obj)`,
      `content_type(obj)`, `size(obj)`, metadata access
- [ ] **5.11** Querying compressed objects: `read_text` transparently streams
      through 5.8; external tables over bucket paths (composes with
      milestone 4). Storage-intent policy: objects meant for external-table
      query (Parquet/CSV/JSONL) are stored uncompressed or in a seekable
      codec; opaque zstd/gzip blobs are queryable only via full streaming
      decode (`read_text`-style), and footer-driven reads over an opaque
      compressed stream fail closed with a clear error
- [ ] **5.12** Ingest pipeline: `INSERT INTO t SELECT * FROM 'data/*.jsonl'`
      — streaming load into managed tables, batched writes, WAL interaction,
      documented partial-failure policy (per-file atomicity)
- [ ] **5.13** Concurrency: parallel `PUT`s to one bucket, `LIST` pagination,
      `GET` during concurrent overwrite, registry-first visibility rules
- [ ] **5.14** Orphan hygiene: kill during upload leaves no partial object
      visible; sweep job for temp files and unreferenced blobs
- [ ] **5.15** Tests: round-trip + checksum verification; compressed ad-hoc
      query correctness; larger-than-RAM object query under RSS cap;
      concurrent-ops fuzz

**Exit criteria:** upload a compressed 10 GB file from the CLI, query its
contents through SQL with bounded memory, and ingest a file glob into a
managed table — all in one scripted demo.

---

## Milestone 6 — Distribution Foundations (TODO M4; §6 part 1, §7, §8-k8s)

Membership, replicated catalog, partitioned + replicated tables, routing,
distributed DML, multi-node on kind.

- [ ] **6.1** Protocol audit: versioned handshake, capability negotiation,
      forward-compat rules; hook points reserved for TLS/auth (per §7's
      defer-with-hooks rule)
- [ ] **6.2** Node identity & bootstrap: node IDs, advertise addresses,
      `atlas bootstrap` (first node) vs. `atlas join` flows
- [ ] **6.3** Membership: heartbeat + failure detector (timeout → suspicion),
      join/leave/replace-node handling; membership visible in `/status`
- [ ] **6.4** Raft foundation: evaluate `openraft` vs. hand-rolled; metadata
      consensus group with persisted log + snapshots
- [ ] **6.5** Replicated catalog: DDL/mutations as Raft state-machine
      commands, deterministic apply, snapshot install for joiners
- [ ] **6.6** Partitioning: hash + range; `PARTITION BY` in DDL; partition
      map lives in the replicated catalog
- [ ] **6.7** Placement: partition → nodes assignment (replication factor,
      balance, zone-awareness hook)
- [ ] **6.8** Partition replication: leader/follower per partition
      (Raft-per-partition or quorum writes — per ADR-0004)
- [ ] **6.9** Routing layer: any node accepts SQL, resolves table →
      partitions → owners, dispatches; single-partition queries hit the local
      fast path
- [ ] **6.10** Single-partition correctness: the full milestone-3 regression
      suite runs unchanged through the routing layer
- [ ] **6.11** Distributed DML: scatter `INSERT` by partition key;
      distributed `UPDATE`/`DELETE` (scan-then-apply); abort/conflict rules
- [ ] **6.12** Distributed transactions: 2PC or Raft-cross-partition commit
      (per ADR); coordinator-failure recovery, deadline-based aborts
- [ ] **6.13** Object distribution: metadata via replicated registry; bytes
      mirrored to RF nodes; node-local cache
- [ ] **6.14** k8s multi-node: StatefulSet (N pods) + headless service for
      peer discovery, PVC per pod, readiness/liveness probes; `make
      cluster-up`/`cluster-down` on kind
- [ ] **6.15** Graceful SIGTERM: stop accepting, finish in-flight writes,
      leave the cluster cleanly (k8s restarts pods constantly)
- [ ] **6.16** Tests: 3-node kind cluster; partitioned-table DML through any
      node; kill one node mid-load and observe defined failover behavior;
      restart + catch-up

**Exit criteria:** 3-node kind cluster serving partitioned tables and object
metadata with any node as entry point; single-node SQL behavior unchanged.

---

## Milestone 7 — Distributed Queries & Resilience (TODO M5a; §6 part 2)

Exchange operators, distributed joins/aggregates, rebalancing, failover.

- [ ] **7.1** Exchange infrastructure: partitioned row streams between nodes
      with flow control / backpressure
- [ ] **7.2** Distributed scans: fan-out with predicate + projection pushdown
      preserved end-to-end
- [ ] **7.3** Distributed aggregates: partial per partition → final merge
      (incl. `DISTINCT` and `group_concat` merge rules)
- [ ] **7.4** Distributed joins: shuffle/hash join, broadcast join for the
      small side, co-partitioned join fast path
- [ ] **7.5** Distributed `ORDER BY`/`LIMIT`: per-node top-N → merge
- [ ] **7.6** Coordinator scheduling: stage graph, parallel fragments,
      cancellation propagation, per-query timeouts and memory limits
- [ ] **7.7** Read consistency: snapshot tokens for multi-partition reads
      (per ADR-0003); replica-read policy
- [ ] **7.8** Rebalancing: partition move protocol — copy, catch-up, cutover,
      verify; throttled; zero downtime
- [ ] **7.9** Failover: partition-leader election on node failure; WAL
      shipping/catch-up for lagging replicas; clean decommission flow
- [ ] **7.10** Slow-node handling: backpressure, queue limits, timeouts;
      documented degrade behavior
- [ ] **7.11** Cluster safety: zone/rack-aware placement from topology
      labels; anti-affinity
- [ ] **7.12** Chaos CI: pod-kill under load, disk-full, network partition;
      crash-consistency verifier — any single failure preserves exactly the
      committed transactions
- [ ] **7.13** Object store at scale: rebalance object replicas with
      partitions; cache-hit metrics

**Exit criteria:** TPC-H-subset-style distributed queries on a 3+ node cluster
while a node is killed mid-run, with correct results and no manual
intervention.

---

## Milestone 8 — Operations, Durability & Hardening (§8 remainder)

- [ ] **8.1** Backup: consistent cluster snapshot (catalog + partitions +
      objects) built on snapshot reads so backups never block writes
- [ ] **8.2** Restore: fresh-cluster restore tool + docs; partial restore
      (single table / bucket)
- [ ] **8.3** Metrics complete: qps, latency histograms, WAL/Raft lag,
      compaction backlog, disk usage per node, object-cache hits; Prometheus
      alert rules
- [ ] **8.4** `/status` cluster view: nodes, partition map, leaders,
      rebalance progress
- [ ] **8.4b** Minimal embedded web console: single static page served by
      `atlas-server` — read-only views of tables/schemas (catalog), recent
      queries, node & partition status (feeds off 8.3/8.4 endpoints);
      off-by-default behind `--enable-console` until auth lands (8.11).
      Full query-workbench UI (schema browser, editor, auth, export) is
      post-v1 TODO §7 work, not this step
- [ ] **8.5** Slow-query log + structured audit logs; sampling/retention knobs
- [ ] **8.6** Runbooks: bootstrap, add node, remove node, replace a disk /
      recover from disk loss, upgrade procedure
- [ ] **8.7** k8s hardening: PodDisruptionBudget, resource requests/limits,
      topology-aware placement, safe rolling-upgrade strategy
- [ ] **8.8** Benchmarks: sysbench-style OLTP, TPC-H subset (enabled query by
      query), file-scan throughput; baselines + CI trend tracking. Plus
      single-node ops benchmarks: startup time vs table count (cold cache,
      100/1k/10k tables — pairs with the `loaded N tables in T ms` line),
      ATLP wire throughput (rows/sec vs frame/chunk caps), crash-recovery
      time-to-listening vs data-dir size / WAL depth, concurrent-session
      scaling (N sessions over the single writer lock, pre-distribution
      baseline); and a criterion micro-bench suite (insert-batch, scan+
      predicate, parse) giving executor/optimizer work (3.15–3.16, 8.9)
      before/after numbers
- [ ] **8.9** Performance passes: profile-driven work on executor, scan, and
      exchange hot paths; compaction tuning (path A only)
- [ ] **8.10** Docs: user guide (dialect deltas vs. SQLite), admin guide,
      architecture reference, runnable examples
- [ ] **8.11** Pre-auth audit: verify protocol/engine hooks so adding
      users/TLS/GRANT later won't break compatibility
- [ ] **8.12** Release engineering: versioning, changelog, signed release
      images, release smoke-test job

**Exit criteria:** a documented, repeatable backup/restore + node-replacement
drill on a kind cluster, with CI-tracked benchmarks.

---

## Backlog — post-v1 (§9 + "later" flags)

- [ ] Window functions (§4 "later")
- [ ] Dictionary/RLE encoding, segment bloom filters (§2 "turbo")
- [ ] External sort spill-to-disk for large sorts (§4 executor note)
- [ ] Columnar analytics replicas (§9)
- [ ] Change data capture / `WATCH table` (§9)
- [ ] Full-text and vector search over objects (§9)
- [ ] Time travel / `AS OF` queries (§9)
- [ ] S3-backed tiering for cold objects/segments (§9)
- [ ] Erasure coding for object distribution (§6 "or")
- [ ] Multipart/resumable uploads (§5 CLI)
- [ ] Users/roles/password auth, TLS, `GRANT`/`REVOKE` (§7 "later")
- [ ] Web UI console (§9)
