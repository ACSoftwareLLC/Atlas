# Atlas conformance — known divergences from SQLite

Status: **living document**, started in milestone 3.20 (batch B12); gap
fixes landed through batch B13 (milestones 3.4/3.11 previews). Every
divergence the conformance harness records lands here; every fix removes
its entry (or replaces it with the justification for keeping the
divergence).

The oracle is the embedded SQLite ([ADR-0001](adr/0001-embed-sqlite-per-node-engine.md)):
when Atlas's behavior is ambiguous, "whatever SQLite does" wins, and the
harness measures both paths separately per
[ADR-0006](adr/0006-query-execution-boundary.md).

## How the harness measures

`crates/atlas-sql/tests/sqllogictest/` runs every `corpus/*.test` file
twice:

| mode | engine | gate |
|------|--------|------|
| oracle | plain in-memory SQLite (rusqlite) | **100% required** — proves the corpus |
| atlas | `atlas_sql::execute_in` over `atlas_storage::SqliteEngine` (the production single-node path) | **fail-on-regression** vs `baseline.json` |

Ratchet integrity (B13): a corpus whose record count *shrank* fails the
ratchet outright — a smaller denominator would silently flatter the pass
rate. Removing records requires a deliberate re-baseline.

Per-path note (ADR-0006): in milestone 3 as of B13, every corpus query
executes in Atlas's own executor; the SQLite passthrough route is
milestone B17 work. When routing splits, the ratchet gains a second Atlas
bucket (`atlas-passthrough` vs `atlas-executed`) and this table gains a
row per path.

Current recorded baseline (B13.5, 155 checkable records across 6 corpus
files): **oracle 155/155 (100%), atlas 122/155 (79%)**.

## Divergences

Recorded in `baseline.json` under `atlas_failures` (33 records of 155).
Buckets, with the milestone step that owns each fix:

| # failing | divergence | root cause | owner |
| --- | --- | --- | --- |
| 23 | `IS [NOT] NULL` rejected by the parser (`parse error: expected keyword FROM`) | B4 grammar predates 3.3; no postfix predicate operators exist yet | 3.3 (wave 2) |
| 10 | `typeof()` rejected (`unsupported SQL construct: function call typeof()`) | no builtins shipped yet; the expression grammar has no function-call arm | 3.2 (wave 2) |

### Divergences fixed in B13.5 (removed from the baseline)

- **Quoted identifiers as storage names** (the B13 ruling's Option A,
  percent-encoding; was 3 corpus failures): logical database/table/column
  names may be any printable non-empty UTF-8 without separators/controls;
  directory components carry the percent-encoded form
  (`<data_dir>/<db%20name>/<my%20table>/p000.sqlite`), registries stay
  keyed by logical name, discovery decodes, and pure-ASCII names map to
  themselves so pre-B13.5 data directories need zero migration. The
  catalog projection shares the same validator (ADR-0009: a projection
  must hold what the engine holds), and the corpus records
  `CREATE TABLE "my table" ("select" TEXT, [order] INT, `group` TEXT)` now
  pass both modes.

### Divergences fixed in B13 (removed from the baseline)

- **Case-insensitive table names** (milestone 3.4 preview; was 2 corpus
  failures): engine registry + filesystem discovery + catalog lookups
  fold ASCII like SQLite's identifier comparison; the declared spelling
  is preserved everywhere (paths, DDL, catalog keys). Cross-case
  duplicate CREATE is rejected, matching SQLite.
- **DEFAULT fill on INSERT** (milestone 3.11 preview; was 1 corpus
  failure): parser-retained defaults ride the engine schema as canonical
  SQL text (`Column.default_sql`), the engine emits them into partition
  DDL (parenthesized for expression defaults — SQLite's DDL grammar
  rejects bare `DEFAULT 1+2`, probed), and the executor evaluates them
  for omitted columns only; explicit NULL is supplied input and stays
  NULL, per SQLite.
- **`last_insert_rowid` wiring** (milestone 3.11 preview): the engine
  trait exposes it from the writer connection (per-connection SQLite
  semantics), `ExecOut::Inserted` carries it, and the server fills the
  pre-existing `QueryComplete` wire field (ADR-0002/B5 shape, bytes
  unchanged).

### Accepted, structural divergences (not counted as gaps)

- **Float→text 17-digit extension** (B13 probe finding): SQLite's
  float→text conversion (concat, CAST) emits round-trip-progressive
  digits — 15 when they suffice, extended to 17 when not
  (`1.0/3.0` → `0.33333333333333332`, smallest denormal →
  `4.9406564584124654e-324`). Atlas's `render_real`
  (`atlas_sql::eval`, NOTE(real-render)) uses Rust's shortest
  round-trip digits, which match SQLite for every value whose shortest
  form round-trips in ≤ 16 digits (including the fixed/scientific
  cutoff through decimal exponent 16 — pinned in unit tests), but print
  the 16-digit form where SQLite prints 17. Exact parity needs a port of
  SQLite's progressive digit extension; owned by later oracle work.
  The **sqllogictest harness** renders REALs with its own `%!.15g`-shaped
  formatter shared by both modes, so corpus comparisons are unaffected.
- **Non-UTF-8 blob concatenation** (B13 probe finding): SQLite's `||`
  returns TEXT carrying the operands' exact bytes — `x'ff' || x'fe'` is
  TEXT with bytes `FF FE` (typeof `text`, probed). Atlas's C1 models
  TEXT as UTF-8 `String`, so non-UTF-8 byte sequences cannot be carried
  without lossy replacement (NOTE(concat-lossy) in `atlas_sql::eval`).
  ASCII-safe blob concats are byte-exact and corpus-pinned
  (`x'41' || x'42'` → `AB`); the general fix needs C1 TEXT-as-bytes, a
  cross-crate vocabulary change owned by the C1 rework.
- **Non-constant DEFAULT expressions**: SQLite accepts
  `CREATE TABLE t (a INT, b INT DEFAULT a)` and evaluates the reference
  at insert (probed); Atlas rejects it at CREATE TABLE with a clean
  `Unsupported` — the milestone 3.11 subset deliberately keeps defaults
  constant-only (an insert-time non-constant default would need row
  context Atlas's default evaluation does not have). Pinned as an
  Atlas-only corpus record (`skipif sqlite`).
- **Grid rendering of NULL**: sqllogictest result grids cannot spell a
  NULL cell (it renders as the empty string, indistinguishable from
  SQL `''`). The corpus therefore observes NULL-ness through `IS NULL`
  flags rather than raw NULL cells; this is a corpus-format constraint,
  not an Atlas divergence.
- **`count(*)` and other aggregates**: out of the v0.1 subset by design;
  the corpus pins their *rejection* (`skipif sqlite` records) until 3.10
  ships them.

## Maintenance

- Re-baseline after any intentional corpus or capability change:
  `ATLAS_SLT_UPDATE_BASELINE=1 cargo test -p atlas-sql --test
  sqllogictest` (refuses to run unless oracle mode is 100%).
- The ratchet fails CI on any pass-count regression **or record-count
  shrinkage**; improvements print a re-baseline hint and pass.
