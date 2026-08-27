# ADR-0010: Executor concurrency model — sync batch-grain core, async shell

- **Status:** Accepted
- **Date:** 2026-08-25

## Context

MILESTONES.md step 2.9 requires the executor's concurrency model (sync pull
iterators vs. async `Stream`) to be decided and recorded before batch B9
fan-out, so milestone 4.9 (parallel file scans under a memory cap) and
milestone 7.1–7.6 (exchange operators, flow control, cancellation
propagation, coordinator scheduling) never force an executor rewrite.

Forces in play:

- The engine is embedded SQLite via `rusqlite` (ADR-0001) — synchronous,
  blocking, with statement borrows that do not survive `.await` points.
- The Atlas executor exists only for queries touching file/object sources
  (ADR-0006); its leaves are local-FS file readers and engine row sources —
  all blocking in v0.x scope.
- Managed-table rows cross the engine boundary in the `Value` vocabulary
  (C1) through the engine trait's row-source API (C2).
- The server shell must eventually stream chunked multi-GB transfers
  (ADR-0008), honor coordinator timeouts/cancellation (7.6), and behave
  under k8s SIGTERM.
- DataFusion-style all-async executors exist because their leaves are async
  object stores; ours are the opposite.

## Decision

1. **The executor core is sync, pull-based, and batch-grain.** Every
   operator (scan, filter, project, and later join/aggregate/exchange) is
   defined over a single interface, defined in `atlas-storage` as the engine
   row-source and mirrored as the `atlas-sql` operator interface:

   ```rust
   pub trait RowSource: Send {
       fn schema(&self) -> &[Column];
       fn next_batch(&mut self) -> Result<Option<RowBatch>>; // None = EOF
   }
   ```

   `RowBatch` carries `Vec<Vec<Value>>`-shaped C1 values. Batch grain (not
   per-row Volcano dispatch) from day one is contractual: switching
   row → batch later is precisely the executor-wide rewrite this ADR exists
   to prevent. B9's v0 operators may stay simple internally; the contract
   is batch-grain.

2. **All row sources are `Send + 'static` and own their resources.** The
   rusqlite borrow chain (`Rows<'stmt>` → `Statement` → `Connection`) must
   be boxed inside the source so query fragments can move to executor
   threads without dragging engine internals into the executor. B3/B9
   tests carry a compile-time assertion for this bound.

3. **No async runtime dependency in `atlas-storage` or the executor core.**
   Async is permitted only in shells: the `atlas-server` session/network
   layer, `atlas-dist` exchange drivers, and `atlas-cli` client IO. The
   server shell may use tokio; queries execute on a dedicated executor
   thread pool and results stream back through channels.

4. **Parallelism and exchange use bounded channels.** A bounded channel's
   capacity is the backpressure mechanism (7.1) and part of the per-query
   memory cap (4.9). A remote scan (7.1) is an ordinary sync `RowSource`
   whose `next_batch` does a bounded-channel blocking receive; an async
   network driver on the peer node fills the channel.

5. **Cancellation is `Drop` plus a shared cancel flag.** Dropping the
   consumer closes channels; upstream senders observe closure and stop; a
   shared flag (`Arc<AtomicBool>`-style) is visible to leaf sources.
   Async cancellation primitives never appear in the core.

6. **Blocking calls are legal only on executor-pool threads, never on
   async reactor threads.** The async shell never pulls from a `RowSource`
   inline; results cross the async/sync boundary only via channels, with
   the blocking side on the pool thread. B10's session wiring must keep
   this rule (review point).

## Consequences

- Executor operators compose like ordinary sync code: no cancellation
  safety questions, no `Send`/lifetime fights with rusqlite, no per-row
  poll overhead.
- A future async object-store backend (post-v1 S3 tiering) bridges via the
  same channel pattern (an async driver feeding a sync source) — the bridge
  is the sanctioned pattern, so milestone 5+ must not "simplify" the core
  into async.
- Threads, not tasks, are the parallelism unit; the executor pool's size
  and the bounded channel capacities become tuning knobs (documented where
  introduced).
- The async shell pays one channel hop per result batch; acceptable for
  chunk-streamed results (ADR-0008) and exactly the 7.1 exchange shape.

## Alternatives considered

- **All-async executor (`Stream` everywhere).** Lost because every Atlas
  leaf is blocking: it forces `spawn_blocking` bridges at every leaf,
  fights rusqlite borrows, and pays per-row poll overhead for zero IO
  overlap benefit.
- **All-sync including the network shell (std threads everywhere).** Workable
  for the data plane, but leaves ADR-0008 chunk streaming, 7.6 timeouts/
  cancellation, and k8s SIGTERM handling without `select!`-shaped
  composition; rejected for the shell, retained for the core.

## Revisit triggers

- A networked leaf enters the executor's hot path with sub-millisecond
  latency requirements (post-7.x) — revisit batch grain and channel sizes.
- An async object store becomes a first-class scan leaf (post-v1 S3
  tiering) — the channel bridge must be measured, not assumed.
