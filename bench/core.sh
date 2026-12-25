#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR=target/worker-codex
cargo test --offline --locked --release -p dimo-core --lib offline_core_bench -- --ignored --nocapture --test-threads=1
