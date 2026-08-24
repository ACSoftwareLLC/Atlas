# Batch Plan — Milestones 1–2 Fan-Out

How the first featuresets (milestones 1 and 2) split into **batches**: units of
work that can be developed safely and independently on separate branches, then
merged in a defined order. Each batch references the governing step numbers
from [MILESTONES.md](../MILESTONES.md). Batch IDs (`B0`…`B10`) are for
branches/PRs/commits, e.g. `B3: engine trait + rusqlite backend (2.1, 2.5)`.

**Rule of independence:** a batch may only edit the crates it owns, plus the
contract types it is chartered to define. Batches communicate through five
contracts (below), all pinned before fan-out. No batch waits on another's
internals.

---

## The five contracts

Everything parallel hinges on these interfaces being written down (in code)
before fan-out. They change slowly afterwards; changes need a PR of their own.

| # | Contract | Defined in | Consumed by |
| --- | ---------- | ------------ | ------------- |
| C1 | `Value` + `Affinity`/column-type vocabulary — SQLite storage classes | `atlas-storage` (the engine seam owns what engines store) | `atlas-sql`, `atlas-catalog`, protocol encoding |
| C2 | Engine trait — table lifecycle, batched writes, predicate scans, snapshot handles (2.1). Predicates use a small `Value`-typed expression subset defined in `atlas-storage` (per ADR-0006) — never SQL AST — and the trait also carries the execute-SQL-text passthrough path | `atlas-storage` | executor, server session |
| C3 | AST — statements/expressions the parser emits (2.7) | `atlas-sql` | evaluator, executor, later planner |
| C4 | Frame codec — `ATLP` handshake + frames per ADR-0002 | `atlas-server::proto` module | session loop, `atlas-cli`, test harness client |
| C5 | Error codes — per-crate `(domain, subcode)` pairs, registry in `docs/error-codes.md` (1.9) | each crate's `error.rs` | everything, incl. wire errors |

Notes:

- CLI and harness depend on `atlas-server` **as a library** for C4. If that
  ever gets heavy, split an `atlas-proto` crate — not needed now.
- `atlas-sql` depends on `atlas-storage` for C1 (values), not vice versa;
  storage never links the SQL layer.

---

## Wave 0 — trunk (blocking, short)

**B0 · Workspace scaffolding** — steps **1.6, 1.7, 1.8, 1.14**.
Root manifest, the seven step-1.6 crates (`atlas-server`, `atlas-storage`,
`atlas-sql`, `atlas-catalog`, `atlas-dist`, `atlas-objstore`, `atlas-cli`)
as empty skeletons, `rust-toolchain.toml`,
shared `[workspace.dependencies]`/`[workspace.lints]`, rustfmt/clippy/nextest/
deny config, Makefile/justfile, README expansion. Every crate compiles empty.
*DoD:* `cargo build`, `cargo clippy --all-targets -- -D warnings`,
`cargo nextest run`, `cargo fmt --check`, `just lint` all green.

This is the only truly sequential batch — everything compiles against it.
Keep it small (hours, not days); resist adding features.

## Wave 1 — cross-cutting (short, mostly parallel, land before fan-out)

**B1 · Error taxonomy** — step **1.9**. `error.rs` per crate:
`#[non_exhaustive]` thiserror enums, `Result<T>`, `code() -> (u16, u16)`;
create `docs/error-codes.md` (C5). Touches all crates once — do it before
feature work so crates are never re-churned. *DoD:* codes registered; a test
asserts domain prefixes per crate.

**B2 · Config + logging** — steps **1.10, 1.11**. `atlas-server` only:
figment loading (defaults ← `atlas.toml` ← `ATLAS_*`), fail-fast validation,
`bind_port = 0` ephemeral, tracing subscriber with JSON mode + per-module
levels. *DoD:* config unit tests incl. override order + validation failures.

B1 and B2 can run concurrently (different files), but both must merge before
Wave 2.

## Wave 2 — independent features (fully parallel)

Five batches with zero code dependencies between them; each develops behind
its contract.

**B3 · Storage engine** (owns `atlas-storage`) — steps **2.1, 2.5**, durability
half of **2.14**. Engine trait (C2) + `Value`/`Affinity` (C1); `rusqlite`
backend: one SQLite file per table partition, connection lifecycle, pragmas
(`journal_mode=WAL`, `synchronous=FULL`, `foreign_keys` per ADR-0001/0003).
*DoD:* trait-level round-trip tests against real files — create table, batch
insert, predicate scan, reopen after drop; `kill -9` durability test at engine
level (feeds 2.16 later).

**B4 · SQL front-half** (owns `atlas-sql`) — steps **2.6, 2.7**. Lexer
(SQLite quoting `"`x`"`, `[x]`, `` `x` ``, blob `x'…'`, comments) and parser
subset: `CREATE TABLE`, `INSERT … VALUES`, `SELECT … FROM … WHERE`. Defines
AST (C3) using `atlas-storage`'s types for column defs. *DoD:* parse/pretty-
print round-trip tests; rejection tests for malformed input; zero storage or
executor code.

**B5 · Wire protocol + server shell** (owns `atlas-server`) — steps
**2.11, 2.12**. `ATLP` codec per ADR-0002 (magic, versioned handshake,
skip-unknown-types framing; C4), TCP listener, per-connection session loop
with shutdown flag — executing a stub `Fn(SqlText) -> Result<ResultSet>`
closure. *DoD:* codec unit tests (golden bytes, version negotiation,
unknown-type skip); two loopback sessions against the stub; handshake version
mismatch test.

**B6 · Catalog v0** (owns `atlas-catalog`) — step **2.10**. Databases →
tables → columns in memory, persisted to disk, survives restart. Uses C1
types. *DoD:* round-trip persistence test; schema validation errors via C5
codes. No SQL parsing, no engine calls.

**B7 · Test harness v0** (owns `tests/` + helpers) — step **1.13**. Spawn N
placeholder nodes on localhost (temp dirs, `bind_port = 0`), protocol client
built on C4, deterministic cleanup. Initially exercises B5's stub only.
*DoD:* harness spawns/stops nodes in a nextest integration test with no port
collisions under parallel runs.

**B8 · CLI v0** (owns `atlas-cli`) — step **2.13**. clap + reedline/rustyline:
connect, send SQL text, render aligned tables, `.quit`/`.tables`, history.
Runs against B5's stub server (real wiring lands in Wave 3).
*DoD:* CLI-to-stub loopback in a test; table rendering golden tests.

Dependency edges inside the wave: B7/B8 consume C4 from B5's branch — either
rebase once B5 merges, or vendor the codec types temporarily and reconcile at
merge. Everything else is edge-free.

## Wave 3 — composition (two joins)

**B9 · SQL execution** (owns `atlas-sql`) — steps **2.8, 2.9**. Expression
evaluator (comparisons, arithmetic, `AND`/`OR`/`NOT`, NULL three-valued logic)
and executor v0 (scan → filter → project) over the engine trait (C2)
row-source API, per ADR-0006. Joins B3 + B4 — starts once both merge **and
the executor-concurrency ADR (sync iterators vs. async streams, per the
2.9 note) exists**. *DoD:* in-process
create/insert/select tests through engine + executor without any TCP in the
loop.

**B10 · Server wiring + durability** (owns `atlas-server`, small edits in
`atlas-sql`/`atlas-catalog`) — steps **2.14** and the session side of
**2.10–2.13**. Replace B5's stub with the real path: parse (B4) → resolve
against catalog (B6) → execute via engine (B9) → stream frames; catalog
updated on DDL; statement ACK only after commit is durable. *DoD:* CLI against
real server: `CREATE TABLE` → `INSERT` → `SELECT … WHERE` works end to end.

## Wave 4 — integration proof

**B11 · E2E, crash recovery, demo** (owns `tests/`, `docs/`, CI) — steps
**2.15, 2.16, 2.17**, completes **1.12**. E2E test (create → insert ×N →
select → restart node → verify), `kill -9` mid-load recovery test, `make
demo`, CI wiring for the integration suite. *DoD:* 2.15/2.16 green in CI —
milestone-2 exit criteria.

---

## Sequencing at a glance

```
B0 ──► B1 ─┬─► B3 (storage) ────────┐
           ├─► B4 (lexer/parser) ───┤► B9 (execution) ──┐
           ├─► B5 (protocol) ──┬────┘                   ├─► B10 (wiring) ──► B11 (e2e/demo)
           │                   ├─► B7 (harness) ────────┤
           │                   └─► B8 (CLI) ────────────┤
           └─► B6 (catalog) ────────────────────────────┘
        (B2 runs beside B1; merges with it before fan-out)
```

- Max parallel width after Wave 1: **five** branches (B3–B7/B8), five owners.
- A single owner works the waves left-to-right; the order B3 → B4 → B9 → …
  minimizes context switches.
- Critical path: B0 → B1 → B3/B4 → B9 → B10 → B11. B5–B8 and B2/B6 are off
  the critical path and can slip into Wave 3/4 without blocking.

## Next wave (preview — start after B11 merges)

Milestone 3 fans out on the same contracts: parser completion (3.1) and
builtins (3.6–3.9) are pure `atlas-sql` work behind C3; sqllogictest conformance
(3.20) can start early as a corpus-runner against the SQLite oracle
(ADR-0001's differential-testing role); transactions (3.13) extends C2.
Keep the same batching discipline: contracts first, fan-out second.
