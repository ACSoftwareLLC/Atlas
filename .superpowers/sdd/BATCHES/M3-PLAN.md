# Batch plan — M3 Wave 1 (milestone 3: Complete Local SQL)

Context: main @ d8c153b, milestones 1-2 merged, CI green (fmt/clippy/build/
nextest/deny/doc). Post-merge debt ledger: progress.md (triaged, non-blocking).

Wave 1 philosophy: **make the oracle mechanically useful before piling on
features** (3.20-first per controller ruling), then clear the highest-value
M2-limit stack, then the parser/parser-dependent split.

## Wave 1 batches

**B12 · sqllogictest harness (3.20 first half)**
New dev-dep `sqllogictest` crate (MIT) as an engine for running curated
`.test` files against BOTH backends (SQLite oracle mode + Atlas mode); a
corpus dir (tests/sqllogictest/) seeded with a small curated subset
(~100-200 cases from the sqllogictest upstream corpus, focusing on
v0-subset features); a pass-rate ratchet script that records per-path
(passthrough vs Atlas) baselines to a JSON file; known-divergences doc
(docs/conformance.md) started. CI: harness runs as ordinary tests; ratchet
compares live rate vs baseline (fail on regression). Exit: corpus runs
green in CI, baseline recorded, ratchet wired.

**B13 · Differential gap fixes (oracle-driven)**
Close the M3-flagged M2 limits with the harness proving each: float→text
render fidelity (%!.15g), lossy non-UTF-8 blob concat, DEFAULT fill on
INSERT (3.11 preview), last_insert_rowid wiring, case-insensitive table
names (3.4 preview). Each fix = oracle-probe + test + ratchet bump if the
corpus rate moved. Exit: known-divergences doc shrinks or is justified.

**B14 · Parser completion — SELECT core (3.1a)**
JOINs (INNER/LEFT/RIGHT/FULL/CROSS, ON/USING/NATURAL), GROUP BY/HAVING,
multi-key ORDER BY + COLLATE, LIMIT/OFFSET, subqueries (scalar/IN/EXISTS/
derived), CTEs (WITH + RECURSIVE), set-ops (UNION [ALL]/INTERSECT/EXCEPT),
CASE/CAST/BETWEEN/DISTINCT. Full parse coverage with unit tests; execution
may throw Unsupported for new constructs — B16+ executes them. Exit:
parser round-trips all corpus SELECTs; unsupported→clean codes.

**B15 · Parser completion — DML/DDL/txn (3.1b + 3.12 + 3.13 parse-side)**
UPDATE/DELETE (parse), INSERT DEFAULT VALUES, DROP TABLE/INDEX, ALTER
TABLE (RENAME/ADD COLUMN), PRAGMA subset parse (3.19), BEGIN/COMMIT/
ROLLBACK parse. Exit: same shape as B14.

Wave 2 (post-W1 review): B16 execution of B14 surface (executor-side,
ADR-0010 concurrency rules for new operators), B17 secondary indexes +
passthrough routing split (3.18 + ADR-0006 route re-check), B18 affinity
+ NULL semantics + collations (3.2/3.3/3.5), B19 builtins waves (3.6-3.9),
B20 aggregates + DML exec (3.10/3.11), B21 transactions exec (3.13), B22
plan layer + rewrites + optimizer v1 (3.14-3.17), B23-B24 protocol
richness + container/kind (3.21-3.23+).

## Lanes

W1 is sequential (B12→B13 dependency: gap fixes proven by harness;
B14/B15 could parallel B13 in worktrees but controller keeps W1 strictly
sequential for registry stability — revisit if W1 stalls).

## Rulings to carry

- sqllogictest as dev-dep: MIT, cargo-deny must pass (live registry).
- Corpus curated, committed in-repo, no runtime downloads.
- Every B13 fix must probe the oracle first (established convention).
- Parser-only batches (B14/B15) land green with Unsupported execution.
