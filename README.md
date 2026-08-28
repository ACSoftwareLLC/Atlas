# Atlas

Atlas is an open-source distributed database in Rust: structured **tables**
and unstructured **objects/files**, both queryable through a single SQL
interface with SQLite's dialect and semantics. v0.1 is a single binary as a
one-node "cluster"; distribution slots in behind interfaces from day one.

## Status

A single-node walking skeleton is working end-to-end: SQL subset
(CREATE TABLE / INSERT / SELECT … WHERE) over TCP via the CLI or the wire
protocol, durable across restart, with catalog persistence and a test
harness shipped. Distribution, files-as-tables, and the object store are
still ahead per the roadmap ([TODO.md](TODO.md) feature backlog,
[MILESTONES.md](MILESTONES.md) working plan). Accepted decisions are in
[docs/adr/](docs/adr/README.md) and are binding — supersede, don't rewrite.

## Getting started

Prerequisites: a recent stable Rust toolchain (1.97+; `rust-toolchain.toml`
pins the exact version via rustup), plus
[cargo-nextest](https://nexte.st) and [cargo-deny](https://github.com/EmbarkStudios/cargo-deny)
for the full lint gate. [just](https://github.com/casey/just) is the primary
task runner; a Makefile shim delegates to it.

```sh
just build   # cargo build --workspace
just test    # cargo nextest run --workspace (falls back to cargo test)
just lint    # fmt --check, clippy -D warnings, cargo deny check
just doc     # cargo doc --no-deps
```

Without `just`:

```sh
cargo build --workspace
cargo test --workspace                # or: cargo nextest run --workspace
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo deny check
```

## Running Atlas

The fastest walkthrough is scripted:

```sh
just demo        # builds, starts a node on an ephemeral port, runs a
                 # CREATE -> INSERT -> SELECT script through the CLI, cleans up
```

Manual, two terminals:

```sh
# Terminal 1 — start a node. Defaults: 127.0.0.1, ephemeral port
# (the log line prints the real addr), data in ./atlas-data.
cargo run -p atlas-server

# Terminal 2 — connect the SQL shell to the logged port.
cargo run -p atlas-cli --bin atlas -- --port 46499
```

The shell is a SQL REPL: statements accumulate until a line ends with
`;` (a bare Enter on an empty line discards pending input).
Dot-commands: `.tables` lists tables, `.quit` / `.exit` leave.

```sql
CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL);
INSERT INTO people (name, score) VALUES ('ann', 2.5), ('bob', 1.0);
SELECT id, name FROM people WHERE score > 1.2;
.tables
```

Piping a file (or any non-TTY stdin) switches the CLI to batch mode —
one statement per `;`, non-zero exit on the first error:

```sh
cargo run -p atlas-cli --bin atlas -- --port 46499 < script.sql
```

### Configuration

`atlas-server` config layers **defaults ← `atlas.toml` (or `--config
<path>`) ← `ATLAS_*` environment** and validates everything at startup
(fail fast, never at first use):

| key              | env                 | default            |
|------------------|---------------------|--------------------|
| `bind_addr`      | `ATLAS_BIND_ADDR`   | `127.0.0.1`        |
| `bind_port`      | `ATLAS_BIND_PORT`   | `0` (ephemeral)    |
| `data_dir`       | `ATLAS_DATA_DIR`    | `./atlas-data`     |
| `node_id`        | `ATLAS_NODE_ID`     | `node-1`           |

The loopback default is deliberate ([ADR-0008 §5](docs/adr/)). Auth and
TLS are deferred; keep nodes off public interfaces until they land.

### What executes today (v0.1 subset)

- `CREATE TABLE` (column constraints: `NOT NULL`, `PRIMARY KEY`,
  `DEFAULT <constant>`), `INSERT` (positional or column-listed,
  multi-row), `SELECT <items> FROM t [WHERE …]` — over the `ATLP` wire
  protocol, durable per-statement (synchronous `FULL` commits; ACK only
  after durable), and crash-safe across `kill -9` (WAL + startup
  reconciliation).
- Conformance is measured continuously: `just slt` runs the curated
  [sqllogictest corpus](crates/atlas-sql/tests/sqllogictest/) against
  both bare SQLite (the oracle; must stay 100%) and Atlas, with a
  fail-on-regression ratchet. Current Atlas rate and known divergences:
  [docs/conformance.md](docs/conformance.md).
- Joins, aggregates, transactions, and objects/files-as-tables are
  milestone-3+ work ([TODO.md](TODO.md)).

## Layout

```
crates/atlas-server    node binary: config, logging, listener, sessions
crates/atlas-storage   engine trait + SQLite-backed implementation (ADR-0001)
crates/atlas-sql       lexer, parser, planner, executor (SQLite dialect)
crates/atlas-catalog   databases/tables/columns, buckets, object registry
crates/atlas-objstore  blob store: PUT/GET/DELETE/LIST, integrity, compression
crates/atlas-dist      membership, RPC, routing, replication (milestone 6+)
crates/atlas-cli       client CLI
docs/adr/              accepted decision records
docs/BATCHES.md        batch plan for milestones 1–2
docs/error-codes.md    stable (domain, subcode) error-code registry
```

## Docs map

- [CLAUDE.md](CLAUDE.md) — conventions (errors, docs density, config, scope)
- [MILESTONES.md](MILESTONES.md) — the working plan; reference step numbers
- [TODO.md](TODO.md) — full feature backlog (§0–§9)
- [docs/BATCHES.md](docs/BATCHES.md) — how milestones 1–2 fan into batches
- [docs/adr/](docs/adr/README.md) — binding decision records
- [docs/error-codes.md](docs/error-codes.md) — wire-stable error codes

## Contributing

Read CLAUDE.md for conventions, MILESTONES.md for the plan, and
docs/adr/README.md for ADR process. PRs should reference their batch ID
and milestone steps (see the PR template).

## License

[MIT](LICENSE)
