# Error Code Registry

Stable `(domain, subcode)` wire pairs per [ADR-0002](adr/0002-framed-binary-wire-protocol.md)
and step 1.9. Domains are per-crate; **subcodes are never renumbered once
shipped.** Append-only: new rows only, never reorder, never reuse.

## Domains

| Domain | Crate | Notes |
| --------- | ----------------- | ------- |
| `0x0100` | `atlas-server` | listener, session, protocol framing |
| `0x0200` | `atlas-sql` | lexer, parser, planner, executor |
| `0x0300` | `atlas-storage` | engine trait, SQLite backend |
| `0x0400` | `atlas-catalog` | catalog, buckets, object registry |
| `0x0500` | `atlas-objstore` | blob store, integrity, compression |
| `0x0600` | `atlas-dist` | membership, RPC, replication |
| `0x0700` | `atlas-cli` | client-side errors surfaced to the terminal |

## Subcodes

Seeded by batch B1 (step 1.9). Every variant below is registered and
tested; from here the table is append-only.

### `0x0100` · atlas-server

| Subcode | Variant | Meaning |
| --------- | ----------------- | -------------------------------------- |
| `0x0001` | `Io` | underlying socket/file I/O failure |
| `0x0002` | `BindFailed` | listener could not bind its address |
| `0x0003` | `AcceptFailed` | accepting an inbound connection failed |
| `0x0004` | `FrameDecode` | ATLP framing violated — magic, version, length cap |
| `0x0005` | `Handshake` | ATLP versioned handshake rejected or malformed |
| `0x0006` | `Shutdown` | shutdown requested or interrupted abnormally |
| `0x0007` | `Session` | session-level failure not attributable to framing or I/O |
| `0x0008` | `Config` | configuration rejected at startup (B2, milestone 1.10) |
| `0x0009` | `UnsupportedRequest` | request message type not supported by this build (B5, ADR-0008 §2) |
| `0x000A` | `WireEncode` | value/payload not representable on the wire (B5) |
| `0x000B` | `Catalog` | catalog-subsystem failure outside statement execution — load/persist/reconcile at startup (B10) |
| `0x000C` | `Storage` | storage-engine failure raised directly by node wiring, outside statement execution (B10) |

### `0x0200` · atlas-sql

| Subcode | Variant | Meaning |
| --------- | ----------------- | -------------------------------------- |
| `0x0001` | `Lex` | lexer could not tokenize the input |
| `0x0002` | `Parse` | parser could not build an AST from the tokens |
| `0x0003` | `Unsupported` | recognized but unsupported SQL construct |
| `0x0004` | `UnsupportedExpression` | expression shape the evaluator cannot execute |
| `0x0005` | `TypeMismatch` | value lacked the required storage class |
| `0x0006` | `DivisionByZero` | integer division/modulo by zero |
| `0x0007` | `UndefinedColumn` | column reference resolved to nothing |
| `0x0008` | `UnknownFunction` | function call names no known builtin |
| `0x0009` | `InvalidUtf8` | SQL text bytes were not valid UTF-8 |
| `0x000A` | `Other` | catch-all for executor failures |
| `0x000B` | `Engine` | storage-engine operation failed while executing a statement; inner storage subcode preserved via source (B9) |

### `0x0300` · atlas-storage

| Subcode | Variant | Meaning |
| --------- | ----------------- | -------------------------------------- |
| `0x0001` | `OpenFailed` | table partition (SQLite file) could not be opened |
| `0x0002` | `ExecFailed` | statement executed against the engine failed |
| `0x0003` | `QueryFailed` | scan or passthrough SQL failed to run/fetch |
| `0x0004` | `ParamBinding` | value could not be bound to a statement parameter |
| `0x0005` | `ValueConversion` | column value not convertible to/from `Value` |
| `0x0006` | `SnapshotNotFound` | snapshot handle unknown or already closed |
| `0x0007` | `InvalidSchema` | schema change rejected — malformed DDL, bad affinity |
| `0x0008` | `Corrupt` | on-disk state corrupt/diverged (ADR-0007 checksum mismatch) |
| `0x0009` | `Io` | catch-all wrapping the underlying I/O failure |
| `0x000A` | `InvalidName` | logical name rejected — path-shaped/control/oversized name, rowid-alias shadow (B3; policy widened to printable-UTF-8 + percent-encoding in B13.5) |
| `0x000B` | `TableNotFound` | named table has no partition in this engine (B3) |
| `0x000C` | `DuplicateTable` | typed CREATE TABLE named an existing table (B3) |
| `0x000D` | `DatabaseNotFound` | database directory absent under the engine data dir (B3) |
| `0x000E` | `RowArity` | inserted row width did not match the table column count (B3) |

### `0x0400` · atlas-catalog

| Subcode | Variant | Meaning |
| --------- | ----------------- | -------------------------------------- |
| `0x0001` | `DuplicateDatabase` | CREATE DATABASE names an existing database |
| `0x0002` | `DuplicateTable` | CREATE TABLE names an existing table |
| `0x0003` | `DuplicateColumn` | column definition duplicates an existing column |
| `0x0004` | `DatabaseNotFound` | database name resolved to nothing |
| `0x0005` | `TableNotFound` | table name resolved to nothing |
| `0x0006` | `ColumnNotFound` | column name resolved to nothing in its table |
| `0x0007` | `InvalidName` | name syntactically invalid — empty, malformed, reserved |
| `0x0008` | `PersistenceFailed` | catalog state could not be persisted/reloaded |
| `0x0009` | `Corrupt` | persisted catalog unreadable; reconcile per ADR-0009 |

### `0x0500` · atlas-objstore

| Subcode | Variant | Meaning |
| --------- | ----------------- | -------------------------------------- |
| `0x0001` | `PutFailed` | object could not be registered by PUT |
| `0x0002` | `GetFailed` | GET failed for a non-absence reason |
| `0x0003` | `DeleteFailed` | deregistration DELETE failed |
| `0x0004` | `ListFailed` | bucket enumeration failed |
| `0x0005` | `ChecksumMismatch` | bytes did not match registered checksum |
| `0x0006` | `ObjectNotFound` | object is not registered |
| `0x0007` | `BucketNotFound` | bucket does not exist |
| `0x0008` | `Io` | underlying filesystem I/O failure |

### `0x0600` · atlas-dist

| Subcode | Variant | Meaning |
| --------- | ----------------- | -------------------------------------- |
| `0x0001` | `Io` | underlying network I/O failure |
| `0x0002` | `NotImplemented` | distributed implementation lands in milestone 6+ |
| `0x0003` | `Timeout` | RPC or consensus step exceeded its deadline |
| `0x0004` | `PeerGone` | peer connection lost mid-operation |
| `0x0005` | `InvalidMembership` | membership update named an invalid/unknown peer set |

### `0x0700` · atlas-cli

| Subcode | Variant | Meaning |
| --------- | ----------------- | -------------------------------------- |
| `0x0001` | `ConnectionFailed` | could not connect to the target node |
| `0x0002` | `ProtocolError` | client-side ATLP codec rejected a server frame |
| `0x0003` | `RenderError` | result set could not be rendered |
| `0x0004` | `Io` | underlying I/O failure — stdio, socket, history |
| `0x0005` | `ServerResponse` | server answered a request with an ErrorResponse frame; carries the wire `(domain, subcode)` pair (B8) |
