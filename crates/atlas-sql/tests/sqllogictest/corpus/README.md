# B12 conformance corpus — v0.1-subset (milestone 3.20)

`.test` files in this directory are curated, committed in-repo, and run by
`crates/atlas-sql/tests/sqllogictest/` against **both** engines:

* **oracle mode** — plain in-memory SQLite via rusqlite (bundled SQLite).
  Must be 100%. A failure here means the corpus itself is wrong.
* **atlas mode** — the production single-node path:
  `atlas_sql::parse_statement` → `atlas_sql::execute_in` over an
  `atlas_storage::SqliteEngine`.

## Scope

The corpus covers the shipped v0.1 subset (milestone 2 grammar) plus the
M3 features it exercises today:

* `CREATE TABLE` (column defs, types/affinity, `NOT NULL`, `PRIMARY KEY`,
  `IF NOT EXISTS`)
* `INSERT … VALUES` (multi-row, column lists, constant expressions)
* `SELECT … FROM … WHERE` with the B4/B9 expression surface
  (comparisons, arithmetic, `||`, three-valued `AND`/`OR`/`NOT`,
  precedence), rowid-alias autoassign, quoted identifiers, aliasing
* REAL→text rendering (SQLite `%!.15g` shape), affinity coercion,
  NUMERIC affinity collapse
* constructs whose Atlas gap is currently open — `IS [NOT] NULL`,
  `typeof()`, `DEFAULT` fill, case-insensitive table names — so the
  ratchet flips them green as B13+ fixes land (`docs/conformance.md`
  tracks ownership)

Out-of-subset constructs (JOINs, aggregates, ORDER BY/LIMIT, builtins,
UPDATE/DELETE, transactions) are deliberately **not** in the corpus yet;
they enter file-by-file as the parser/executor batches (B14+) land, each
with its ratchet re-baseline.

## Provenance and license

Hand-written for Atlas by the B12 batch (2026-08-27), following the
[sqllogictest file format][format] used by SQLite's own test suite.
Expectations were derived from the bundled SQLite oracle and verified by
running oracle mode to 100%. No files were copied from the upstream
[sqllogictest][repo] corpus (public domain) — the recorded statements are
original, so no additional license terms apply; if upstream files are
imported later, note their provenance here per the repository's
public-domain notice.

[format]: https://www.sqlite.org/sqllogictest/doc/trunk/about.wiki
[repo]: https://github.com/sqlite/sqllogictest
