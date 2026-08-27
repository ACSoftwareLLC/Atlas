# Task brief — B12: sqllogictest harness + ratchet (3.20 first half)

Read `.superpowers/sdd/BATCHES/M3-PLAN.md` (wave plan), `MILESTONES.md`
step 3.20, `docs/adr/0001` (embedded SQLite as oracle) + `0006` (two
execution paths — the ratchet reports per-path).

## Batch text

**B12 · sqllogictest harness (3.20 first half)** — wire the `sqllogictest`
crate (MIT; cargo-deny must stay green — validate against live registry
first) as a dev-dependency harness that runs curated `.test` corpus files
in BOTH modes: (a) oracle mode — plain SQLite (rusqlite), proving the
corpus itself; (b) Atlas mode — through atlas-sql execution over the
SqliteEngine (the production single-node path). Seed
`tests/sqllogictest/corpus/` with a curated ~100-200-case subset of v0-
subset features (SELECT/WHERE from the upstream sqllogictest corpus or
hand-written equivalents; committed in-repo, no runtime downloads).
Ratchet: a committed JSON baseline (per-path pass rates); CI/test fails
on regression vs baseline. Start `docs/conformance.md` (known
divergences, per-path). Exit: corpus green in CI (oracle mode 100%,
Atlas mode = baseline recorded honestly), ratchet wired, conformance doc
started.

## Working notes

- New branch `batches/m3-w1` from main @ d8c153b. Commit prefix 'B12:'.
- The harness lives wherever it fits best (likely a new test crate
  `crates/atlas-sql/tests/sqllogictest/` or a workspace-level tests/
  dir — your call, justify it).
- Atlas mode runs the SAME statements the server would (execute_in over
  engine); do not build a special shortcut that bypasses the executor.
- If the sqllogictest crate's engine trait needs a rusqlite-backed
  adapter + an Atlas-backed adapter, write both; keep them small.
- Fail-on-regression only — do not gate W1 on absolute pass rate; the
  baseline IS the deliverable. Report the Atlas-mode rate honestly.
