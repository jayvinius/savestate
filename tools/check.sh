#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
export PROPTEST_CASES="${PROPTEST_CASES:-10000}"
cargo test --workspace --release --locked
cargo build --release --locked --bins --examples
python3 tools/local_test.py
python3 tools/checkout_load.py 1200
python3 tools/e2e.py
python3 tools/mcp_test.py
python3 tools/agent_test.py
python3 tools/cluster_test.py
python3 tools/stack_load.py
python3 tools/git_test.py
if [ -n "${GODOT:-}" ]; then
    python3 tools/godot_dock_test.py
fi
