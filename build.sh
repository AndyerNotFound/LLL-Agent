#!/usr/bin/env bash
# Rust Agent Loop build and test entrypoint; compilation is performed locally only on request.
#   ./build.sh test     # cargo test --locked
#   ./build.sh run      # cargo run --locked --bin agent-loop-demo
#   ./build.sh check    # cargo fmt check + clippy (clippy compiles)
#   ./build.sh clean    # remove Rust crate artifacts
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT/rust/agent-loop"
case "${1:-test}" in
  test) cargo test --locked ;;
  run) cargo run --locked --bin agent-loop-demo ;;
  check) cargo fmt --all -- --check; cargo clippy --locked --all-targets -- -D warnings ;;
  clean) cargo clean ;;
  *) echo "usage: $0 [test|run|check|clean]" >&2; exit 2 ;;
esac
