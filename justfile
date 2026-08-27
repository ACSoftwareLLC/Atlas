# Atlas task runner (milestone 1.14). `just` is the primary entry point;
# the root Makefile delegates every target here for muscle-memory `make`.

# Default: list available recipes.
default:
    @just --list

# Build all workspace crates.
build:
    cargo build --workspace

# Run the test suite (nextest when available, else cargo test).
# The B12 sqllogictest harness is a `harness = false` binary nextest cannot
# enumerate; it runs through `just slt` instead (CI runs both).
test:
    @if command -v cargo-nextest >/dev/null 2>&1; then cargo nextest run --workspace --no-tests=pass -E 'not(binary(sqllogictest))'; else cargo test --workspace; fi

# B12 conformance harness (milestone 3.20): sqllogictest corpus in both
# modes (SQLite oracle must be 100%; Atlas must not regress baseline.json).
slt:
    cargo test -p atlas-sql --test sqllogictest

# Re-baseline the conformance ratchet after an intentional corpus or
# capability change (refuses unless oracle mode is 100%).
slt-baseline:
    ATLAS_SLT_UPDATE_BASELINE=1 cargo test -p atlas-sql --test sqllogictest

# Lint gate: formatting, clippy with warnings denied, licenses + advisories.
lint:
    cargo fmt --all --check
    cargo clippy --all-targets -- -D warnings
    cargo deny check

# Build and open the API docs.
doc:
    cargo doc --no-deps

# Build the docs with warnings denied — the CI posture (milestone 1.12,
# batch B11); no local serve step so it stays scriptable.
doc-strict:
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps

# Demo: a scripted walkthrough of the walking skeleton (milestone 2.17,
# batch B11). What a first-time contributor sees on screen:
#
#   1. a real `atlas-server` starts on a throwaway data dir + ephemeral port;
#   2. the `atlas` CLI (batch mode — stdin is a pipe) creates a table and
#      inserts rows;
#   3. a filtered SELECT reads them back through the same wire path;
#   4. the node is SIGKILLed — no clean shutdown, no flush;
#   5. a fresh node reopens the same data dir and the rows are still there
#      (autocommit durability, steps 2.14/2.16).
#
# Hermetic by construction: fresh temp dir removed on exit, no fixed port
# (a free one is claimed per run), and `just` builds the binaries first.
demo: build
    #!/usr/bin/env bash
    set -euo pipefail
    dir="$(mktemp -d "${TMPDIR:-/tmp}/atlas-demo-XXXXXX")"
    port=""
    server_pid=""
    cleanup() {
        # Kill AND reap: an unreaped SIGKILLed child makes bash print a
        # "Killed" job-control line after the script's own output.
        if [ -n "${server_pid:-}" ]; then
            kill -9 "$server_pid" 2>/dev/null || true
            wait "$server_pid" 2>/dev/null || true
        fi
        rm -rf "$dir"
    }
    trap cleanup EXIT

    # Claim a free ephemeral port: bind, read it, release (python3 when
    # present; otherwise a randomized high port — the listener retries its
    # handshake below either way, so a collision just costs a retry).
    port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()' 2>/dev/null \
        || awk 'BEGIN{srand(); printf "%d", 20000+int(rand()*20000)}')"

    wait_listening() {
        for _ in $(seq 1 100); do
            if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
                return 0
            fi
            sleep 0.1
        done
        echo "demo: node never listened on 127.0.0.1:$port" >&2
        return 1
    }

    start_node() {
        ATLAS_BIND_ADDR=127.0.0.1 ATLAS_BIND_PORT="$port" ATLAS_DATA_DIR="$dir/data" \
            ./target/debug/atlas-server >/dev/null 2>&1 &
        server_pid=$!
        wait_listening
    }

    echo "== Atlas demo (milestone 2.17) ========================================"
    echo "data dir : $dir/data"
    echo "address  : 127.0.0.1:$port"
    echo
    echo "-- 1. start a node (config <- env; ephemeral port) --------------------"
    start_node
    echo "node up (pid $server_pid)"

    echo
    echo "-- 2. create a table, insert rows (atlas CLI, batch mode) -------------"
    printf "CREATE TABLE readings (id INTEGER PRIMARY KEY, site TEXT, celsius REAL);\nINSERT INTO readings VALUES (1, 'north', 21.5), (2, 'ridge', 22.0), (3, 'ridge', 23.5);\n" \
        | ./target/debug/atlas --host 127.0.0.1 --port "$port"

    echo
    echo "-- 3. query it back (SELECT ... WHERE) --------------------------------"
    printf "SELECT site, celsius FROM readings WHERE celsius > 21.75;\n.tables\n" \
        | ./target/debug/atlas --host 127.0.0.1 --port "$port"

    echo
    echo "-- 4. kill -9 the node (no clean shutdown) ----------------------------"
    kill -9 "$server_pid" || true
    wait "$server_pid" 2>/dev/null || true
    server_pid=""
    echo "node killed with SIGKILL; nothing was flushed"

    echo
    echo "-- 5. restart on the same data dir and re-read ------------------------"
    start_node
    printf "SELECT site, celsius FROM readings WHERE celsius > 21.75;\n" \
        | ./target/debug/atlas --host 127.0.0.1 --port "$port"

    echo
    echo "== rows survived kill -9 — autocommit durability (2.14/2.16) ========="

# Format the tree in place.
fmt:
    cargo fmt --all
