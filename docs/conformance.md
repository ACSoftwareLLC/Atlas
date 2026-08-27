# Atlas conformance — known divergences from SQLite

Status: **living document**, started in milestone 3.20 (batch B12). Every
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

Per-path note (ADR-0006): in milestone 3 as of B12, every corpus query
executes in Atlas's own executor; the SQLite passthrough route is
milestone B17 work. When routing splits, the ratchet gains a second Atlas
bucket (`atlas-passthrough` vs `atlas-executed`) and this table gains a
row per path.

Current recorded baseline: **oracle 148/148 (100%), atlas 109/148 (74%)**,
148 checkable records across 6 corpus files.

## Divergences

Recorded in `baseline.json` under `atlas_failures` (39 records, 148
total). Buckets, with the milestone step that owns each fix:

| # failing | divergence | root cause | owner |
| --- | --- | --- | --- |
| 22 | `IS [NOT] NULL` rejected by the parser (`parse error: expected keyword FROM`) | B4 grammar predates 3.3; no postfix predicate operators exist yet | 3.3 (wave 2) |
| 11 | `typeof()` rejected (`unsupported SQL construct: function call typeof()`) | no builtins shipped yet; the expression grammar has no function-call arm | 3.2 (wave 2) |
| 3 | `CREATE TABLE "my table" (…)` fails (`invalid name: expected [A-Za-z0-9_-]`) | the storage layer's logical-name charset predates quoted identifiers; quoted names with spaces/keywords cannot round-trip into the engine's directory layout | engine trait follow-up (post-M2 debt; blocked on a path-encoding decision) |
| 2 | `INSERT INTO CASE_T` / `SELECT … FROM case_T` fail (`table not found`) | table names are matched case-sensitively by the SQLite engine's registry, unlike SQLite's ASCII-case-insensitive identifier rules | 3.4 (B13) |
| 1 | `SELECT b, c FROM defcols` returns NULL where SQLite fills `DEFAULT` | parsed `DEFAULT` expressions are not retained by the engine schema (M2 limit `NOTE(defaults)` in `exec_sql.rs`) | 3.11 (B13) |

### Accepted, structural divergences (not counted as gaps)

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
- The ratchet fails CI on any pass-count regression; improvements print a
  re-baseline hint and pass.
