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

*None registered yet — seeded by batch B1 (step 1.9). B1 registers the
first entries per domain; from then on this table is append-only.*
