# ADR-0008: Protocol completions — correlation, frame limits, chunked transfer

- **Status:** Accepted
- **Date:** 2026-08-24

## Context

ADR-0002 fixes the frame shape (`length u32 | message-type u16 | body`) and
the skip-unknown-types rule, but leaves four gaps that bite at known
milestones, not hypothetical ones:

- **No correlation IDs.** A session that pipelines or multiplexes requests
  (CLI object transfer + query) cannot match replies to requests, and
  milestone 7.6 (cancellation propagation) has nothing to reference.
- **Skip-unknown is undefined for requests.** If the unknown message type
  is a request expecting a reply, the peer that skipped it deadlocks.
- **No frame-length cap.** `length u32` permits a 4 GiB allocation from a
  corrupt or hostile peer; nothing states the teardown rule.
- **Multi-GB object transfers (milestone 5 exit: 10 GB upload) vs. a
  4 GiB frame ceiling.** Chunked streaming is implied, never specified.

This ADR amends ADR-0002's specification without superseding its decision —
the framed-binary-over-TCP choice, handshake, and value encoding are
unchanged.

## Decision

1. **Request correlation.** Every request message carries a `request_id
   u64` chosen by the sender; response/completion messages echo it. A
   `CANCEL` message carries a `request_id` and is advisory (best-effort
   cancellation, acknowledged by the terminal frame for that request).
   This is the hook 7.6 builds on.
2. **Skip-unknown applies to non-request frames only.** Unknown
   *stream/informational* message types are skipped per ADR-0002; unknown
   *request* types are answered with a generic `unsupported-request` error
   frame echoing the `request_id`. No silent request drops.
3. **Frame cap.** A session-level maximum frame length (default 16 MiB,
   configurable, negotiated as a handshake capability value) is enforced
   *before* allocation; a length field beyond the cap is a protocol error
   and the connection is torn down.
4. **Chunked object transfer.** Object PUT/GET streams as a sequence of
   bounded `data` frames (≤ session chunk size, default 1 MiB) terminated
   by an end frame carrying the total length and checksum; no single frame
   approaches the u32 ceiling. The checksum is verified before the transfer
   is acknowledged (ADR-0003's registry-first visibility is unchanged).
5. **Auth capability bit reserved** in the handshake capability bitset;
   milestone 6.1 uses it for shared-token auth before multi-node network
   exposure. Server binds loopback by default; non-loopback bind requires
   explicit configuration (documented for the kind/k8s paths).

## Consequences

**Positive**

- 7.6 cancellation, pipelining, and multi-GB transfers are specified
  before the codec (C4) is cast — no mid-milestone protocol redesign.
- Corrupt/hostile length fields fail closed with bounded memory.
- The auth posture for cluster deployment has a wire-level hook, keeping
  ADR-0002's no-auth-in-v1 stance honest.

**Negative (accepted)**

- 8 bytes of `request_id` per request/response pair.
- A second knob (frame cap, chunk size) in config; both validated at
  startup per the config conventions.

## Alternatives considered

- **Leave gaps until they bite** — each lands as a wire-format change
  after clients exist; rejected (cheap now, breaking later).
- **Full duplex HTTP/2-style flow control** — solves multiplexing more
  generally but imports a transport ADR-0002 already rejected; overkill
  for a single-CLI protocol.
