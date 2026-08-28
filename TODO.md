# Atlas — Distributed Database Server: TODO

A distributed database server that stores structured **tables** and unstructured
**objects/files**, both queryable through a single SQL interface.

---

## 0. Decisions

Settled:

- **Language:** Rust
- **SQL dialect & semantics:** SQLite — as close as possible (syntax, type affinity, functions, PRAGMAs; not necessarily its storage format)
- **Client:** single CLI for now; we control both ends, so no external wire compatibility required
- **Objects:** client-side compression — clients compress before upload, server stores compressed bytes verbatim
- **Deployment:** Kubernetes (StatefulSets; kind/k3d for local dev and CI)
- **v0.1 scope:** single binary running as a 1-node "cluster"; distribution behind interfaces from day one

Decided — see [docs/adr/](docs/adr/README.md): engine = embedded SQLite
(ADR-0001); protocol = framed binary, completed by ADR-0008 (correlation IDs,
frame cap, chunked transfer); consistency = snapshot-isolated tables +
linearizable metadata + immutable objects (ADR-0003); replication = Raft
metadata + Raft-per-partition with an explicit determinism policy
(ADR-0004 + ADR-0007); managed-table format = SQLite file per partition
(ADR-0005); execution boundary = hybrid passthrough (ADR-0006); catalog
truth = engine-authoritative projection (ADR-0009).

Still open (pre-implementation, each with a deadline):

- [ ] Executor concurrency model: sync pull iterators vs. async `Stream` —
      ADR before B9/2.9 fan-out (parallel scans 4.9 and exchange 7.1 must
      not force an executor rewrite)
- [ ] sqllogictest corpus subset + baseline pass-rate — pinned by end of
      milestone 2; milestone-3 exit is ≥95% on the subset, per path

## 1. Project scaffolding

- [ ] Cargo workspace; crates: `atlas-server`, `atlas-storage`, `atlas-sql` (parser/planner/executor), `atlas-catalog`, `atlas-dist` (membership, rpc), `atlas-objstore`, `atlas-cli`, plus `docs/`
- [ ] Toolchain: rustfmt, clippy, `cargo-nextest`, `cargo-deny`; pin toolchain + MSRV
- [ ] CI: build, unit tests, integration tests, clippy/vet-style checks
- [ ] Logging, error taxonomy, config file loading (ports, data dirs, replica sets)
- [ ] Integration test harness: spin up N nodes on localhost, run queries against them

## 2. Storage engine (single node) — deferred: ADR-0001 embeds SQLite; custom-engine items below are the ADR-0001 revisit-trigger backlog (see [docs/adr/0005](docs/adr/0005-table-segment-format.md))

- [ ] Row/page format: schema encoding, null handling, versioned record layout
- [ ] Write-ahead log (WAL): append, fsync policy, replay/crash recovery
- [ ] Memtable + immutable segment files (SSTable-style), flush pipeline
- [ ] Primary-key index (B-tree or LSM); optional secondary indexes
- [ ] Compaction: merge segments, drop tombstones, reclaim space
- [ ] Column-level stats (min/max/null counts) per segment for predicate pushdown
- [ ] Snapshot reads (MVCC or copy-on-write) so backups don't block writes
- [ ] Turbo button later: dictionary/RLE encoding, bloom filters on segments

## 3. Catalog & metadata

- [ ] Catalog API: databases → schemas → tables/columns/types, objects/buckets
- [ ] DDL execution: `CREATE/DROP/ALTER` tables, schemas, buckets; type system (int, float, bool, string, bytes, timestamp, json, arrays, decimal)
- [ ] Persist catalog (it must survive restarts; replicate it in §6)
- [ ] Object registry: metadata rows for stored files (key, size, content-type, checksum, timestamps, user metadata)

## 4. SQL layer

- [ ] Lexer + parser → AST (SQLite dialect: SELECT/WHERE/GROUP BY/ORDER BY/LIMIT, JOINs, subqueries, CTEs; window functions later)
- [ ] SQLite semantics: dynamic typing + type affinity (TEXT/INTEGER/REAL/BLOB/NUMERIC), identifier quoting rules, expression semantics, a useful PRAGMA subset
- [ ] Port SQLite core builtin functions (string, math, date/time, printf, json1 subset)
- [ ] Conformance testing: run a sqllogictest (.test) corpus against the engine in CI
- [ ] DML: INSERT, UPDATE, DELETE; DDL; SHOW/DESCRIBE; transactions (BEGIN/COMMIT/ROLLBACK) — start with single-node semantics
- [ ] Logical plan builder + basic rewrites (predicate pushdown, projection pruning)
- [ ] Optimizer: join ordering (start with rule-based), column pruning, constant folding
- [ ] Physical plan: scan → filter → project → aggregate → join → sort → limit
- [ ] Vectorized or iterator-based executor with expression evaluation
- [ ] Type checking/coercion and a useful set of builtin functions (string, math, time, json)
- [ ] Result serialization to the client protocol (rows, schema, error codes)

## 5. Objects & files as SQL-queryable data

- [ ] Blob store: PUT/GET/DELETE/LIST objects, key-addressed storage on local disk (pluggable backend interface for S3 later)
- [ ] Compression model (client shoulders the burden):
  - [ ] CLI compresses before upload (zstd default; gzip/none negotiable) — server spends zero CPU compressing on the write path
  - [ ] Server stores compressed bytes verbatim; object metadata records algorithm, level, compressed/uncompressed sizes, checksums
  - [ ] Downloads stream stored bytes as-is; CLI decompresses client-side
  - [ ] Server-side decompression only when querying file contents (external tables, ad-hoc file SELECT) — streaming, never materialize whole files
  - [ ] Integrity: checksum (e.g. SHA-256) over stored bytes verified on transfer
- [ ] SQL surface for objects: `UPLOAD`, `DOWNLOAD`, object tables (`SELECT * FROM objects IN bucket`), and functions like `read_text(obj)`, `content_type(obj)`, `size(obj)`
- [ ] External tables over files: define a table backed by CSV/JSONL/Parquet files (local dir or bucket path)
- [ ] Inference: schema inference on ingest (CSV headers, JSON keys, Parquet footers) with explicit override
- [ ] `SELECT * FROM 'file.csv'` style ad-hoc query of files without registering a table
- [ ] Lazy/streaming file scans with predicate + projection pushdown into readers
- [ ] Parallel file/partition scanning within a node
- [ ] Ingest pipeline: `INSERT INTO t SELECT * FROM 'data/*.jsonl'` (load files into managed table storage)

## 6. Distribution

- [ ] Node membership: join/leave/failure detection (gossip or heartbeat + consensus)
- [ ] Replicate the catalog (small Raft group or consensus on metadata)
- [ ] Partitioning: hash/range partition tables across nodes; partition metadata in catalog
- [ ] Replication of partitions (leader-follower per partition; Raft or quorum writes)
- [ ] Routing layer: any node accepts SQL, plans, and routes reads/writes to partition owners
- [ ] Distributed DML: scatter writes, per-partition apply, distributed commit protocol (2PC or Raft-per-partition)
- [ ] Distributed query execution: exchange operators (shuffle/hash-merge joins), distributed aggregates (partial → final), merge for ORDER BY/LIMIT
- [ ] Rebalancing: move partitions between nodes without downtime
- [ ] Object distribution: replicate or erasure-code objects; metadata in replicated catalog; node-local caching
- [ ] Failover: leader election on node failure, WAL shipping/catch-up for lagging replicas
- [ ] Cluster safety: rack/zone awareness in placement, backpressure on slow nodes

## 7. Client & API surface

- [ ] Server listener for the chosen protocol, versioned from day one
- [ ] `atlas` CLI (clap + reedline/rustyline): connect, run SQL, stream results; command history, SQLite-style dot-commands (`.tables`, `.schema`, `.open`)
- [ ] CLI tab completion: SQL keywords, table/column names (from the live schema), and dot-commands
- [ ] CLI handles object upload/download including compress/decompress (see §5)
- [ ] Optional: compress large result sets over the protocol too
- [ ] Server admin endpoints: `/health` (k8s probes), `/metrics` (Prometheus), `/status` (cluster state)
- [ ] Later: minimal embedded web console (read-only tables/schema/status page, off until auth) — full query-workbench UI (schema browser, editor, auth, export) post-v1
- [ ] Defer auth/TLS to post-v1; keep hook points so adding them doesn't break the protocol
- [ ] Later: users/roles/password auth, TLS, GRANT/REVOKE on schemas, tables, buckets

## 8. Operations & durability

- [ ] Backup/restore: consistent snapshots of tables + objects + catalog
- [ ] Metrics: qps, latency histograms, WAL lag, compaction backlog, disk usage per node
- [ ] Benchmarks: sysbench-style OLTP, TPC-H subset, file-scan throughput; startup-time-vs-table-count, wire throughput, crash-recovery time, concurrent-session scaling; criterion micro-benches (insert/scan/parse) for executor & optimizer work; baselines + CI trend tracking
- [ ] Structured audit/error logs; slow-query log
- [ ] Container image: minimal/distroless, non-root, data dir on a volume
- [ ] K8s deployment: StatefulSet + headless service for peer discovery, PVC per pod, readiness/liveness probes on `/health`
- [ ] Graceful SIGTERM handling: stop accepting, finish writes, leave cluster cleanly (k8s restarts pods constantly)
- [ ] Local dev/CI: kind or k3d cluster + make/script target to spin up an N-node Atlas cluster
- [ ] CI job: build image → run integration suite on kind → pod-kill/disk-full chaos under load
- [ ] Later: PodDisruptionBudget, resource requests/limits, zone-aware placement via topology labels
- [ ] Operational runbook docs: bootstrap cluster, add node, remove node, recover from disk loss
- [ ] Benchmarks: sysbench-style OLTP, TPC-H subset, file-scan throughput

## 9. Nice-to-have (post-v1)

- [ ] Secondary storage engine for analytics (columnar replicas)
- [ ] Change data capture / subscriptions (`WATCH table`)
- [ ] Full-text and vector search over objects
- [ ] Time travel / `AS OF` queries
- [ ] S3-backed tiering for cold objects/segments
- [ ] Web UI console

---

## Milestones

The roadmap lives in [MILESTONES.md](MILESTONES.md) — 8 milestones with
numbered, checkbox-tracked steps (`X.Y`), dependency-ordered, with exit
criteria per milestone:

1. Foundations & Decisions
2. Walking Skeleton
3. Complete Local SQL
4. Files as Tables
5. Object Store & Ingestion
6. Distribution Foundations
7. Distributed Queries & Resilience
8. Operations, Durability & Hardening

Plus a post-v1 backlog (§9).
