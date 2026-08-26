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
