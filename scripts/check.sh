#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

set -x
taplo format --check
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo build --locked
cargo test --locked
node tests/gondolin-clean.mjs "${CARGO_TARGET_DIR:-target}/debug/agentbox"
