# ADR-0002: Framed binary client protocol

- **Status:** Accepted
- **Date:** 2026-08-23

## Context

Milestone 1.2 requires choosing the client↔server protocol: framed binary,
JSON over HTTP, or gRPC. Hard requirements from TODO §0/§7:

- **Versioned from day one, easy to evolve.** We control both ends (single
  CLI client; no external wire compatibility needed), so the protocol must
  make *old client ↔ new server* and *new client ↔ old server* well-defined.
- Must carry **SQLite-shaped values exactly**: NULL, arbitrary BLOBs, i64,
  f64 (including NaN/Inf), UTF-8 text — with no representation ambiguity.
- Must **stream** large result sets (milestone 4/5 query multi-GB files) —
  row-chunks over time, not one giant response.
- Inter-node RPC (milestone 6) will want the same framing discipline; client
  protocol and peer protocol should share vocabulary, not necessarily wire.

Candidates:

1. **Framed binary over TCP** — length-prefixed messages with a type tag and
   per-message version.
2. **JSON over HTTP** — curl-able, human-readable, ubiquitous tooling.
3. **gRPC** — protobuf schemas, codegen, built-in streaming.

## Decision

A **framed binary protocol over a single TCP connection**, specified as:

- **Handshake (versioned from day one):** on connect the client sends
  `magic ("ATLP") | min-proto-version u16 | max-proto-version u16 |
  capability bitset u32`. The server replies with the negotiated version
  (highest mutually supported) and its own capability bitset, or a clean
  `unsupported-version` error frame carrying the versions it does support.
  Protocol version 1 is reserved for milestone 2.11.
- **Frames:** `length u32 (big-endian) | message-type u16 | body`. The
  length prefix lets an endpoint **skip unknown message types** — that is the
  forward-compatibility mechanism. New message types may be added in any
  release; existing message bodies evolve only additively
  (unknown trailing fields must be tolerated by readers).
- **Values:** tagged primitive encoding (`null | i64 | f64 | text | blob`) —
  one wire `Value` enum shared by client, server, and executor results.
- **Rows:** result messages stream column-schema-first, then row-chunk
  frames, then a completion frame (rows-affected, last-insert-id where
  applicable).
- **Errors:** error frames carry a stable `(domain, subcode)` pair from the
  registry in [docs/error-codes.md](../error-codes.md), plus human-readable
  message and optional detail. Codes are stable once shipped (see registry).
- **No compression in v1**; a capability bit reserves optional
  result-compression negotiation (TODO §7 "optional") for later.

## Consequences

**Positive**

- Exact value fidelity and true streaming; no NaN/BLOB/NULL edge cases.
- Evolution is structural (skip-unknown + additive fields + capability bits)
  rather than procedural (renumbering proto files, regenerating stubs).
- No codegen toolchain in the build; the protocol is just Rust types in a
  crate, testable in-process.
- Frame layer is reusable for milestone-6 peer RPC.

**Negative (accepted)**

- Not curl-able or eyeball-debuggable. Mitigation: `atlas` CLI prints decoded
  frames in a `--verbose` mode, and the frame spec lives in `docs/`.
- No free cross-language client story until one is actually needed (none is,
  pre-v1).

## Alternatives considered

- **JSON over HTTP(S)** — fails exactness (NaN/Inf, BLOB base64 ambiguity,
  large-int precision) and makes streaming row-chunks awkward
  (chunked-transfer bookkeeping); per-row framing overhead on hot paths. Its
  one real advantage — universal tooling — is worth little for a protocol
  only our own CLI speaks.
- **gRPC** — solid streaming and versioning, but pulls in protobuf codegen,
  a heavyweight dependency tree, and an evolution discipline designed for
  many-language ecosystems we don't have. The handshake+skip-unknown scheme
  gives the same evolvability for far less machinery.
