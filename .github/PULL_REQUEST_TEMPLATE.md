<!-- Milestone 1.14: PR template. -->

## Summary

<!-- What this PR changes and why. Link the batch ID (e.g. `B3`) and governing
     milestone steps, e.g. `2.1, 2.5`. -->

## Milestone steps / batch

- Batch: <!-- B0–B11, see docs/BATCHES.md -->
- Steps: <!-- e.g. 2.1, 2.5, from MILESTONES.md -->

## Checklist

- [ ] `cargo build --workspace` green
- [ ] `cargo clippy --all-targets -- -D warnings` green
- [ ] `cargo nextest run --workspace` (or `cargo test --workspace`) green
- [ ] `cargo fmt --all --check` green
- [ ] `cargo deny check` green
- [ ] `just lint` green locally
- [ ] Docs: `//!` module docs and `///` on new public items, linking the
      governing ADR and milestone step
- [ ] Contract changes (C1–C5, see docs/BATCHES.md) have their own PR
- [ ] Error codes: new `(domain, subcode)` pairs registered in
      `docs/error-codes.md` (C5)
- [ ] No ADR edits — supersede, don't rewrite
