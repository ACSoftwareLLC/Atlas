# Atlas task runner (milestone 1.14). `just` is the primary entry point;
# the root Makefile delegates every target here for muscle-memory `make`.

# Default: list available recipes.
default:
    @just --list

# Build all workspace crates.
build:
    cargo build --workspace

# Run the test suite (nextest when available, else cargo test).
test:
    @if command -v cargo-nextest >/dev/null 2>&1; then cargo nextest run --workspace --no-tests=pass; else cargo test --workspace; fi

# Lint gate: formatting, clippy with warnings denied, licenses + advisories.
lint:
    cargo fmt --all --check
    cargo clippy --all-targets -- -D warnings
    cargo deny check

# Build and open the API docs.
doc:
    cargo doc --no-deps

# Placeholder until B11 (milestone 2.17) fills in the real demo script.
demo:
    @echo "demo: placeholder — B11 (milestone 2.17) provides the real demo"

# Format the tree in place.
fmt:
    cargo fmt --all
