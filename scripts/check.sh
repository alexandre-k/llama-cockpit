#!/usr/bin/env bash
set -euo pipefail

# Run formatting, strict warning checks (-D warnings), and unit tests across the workspace.
if ! command -v mold >/dev/null 2>&1; then
  export CARGO_ENCODED_RUSTFLAGS=""
  export RUSTC_WRAPPER=""
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER:-cc}"
fi

echo "==> Checking formatting (cargo fmt --all -- --check)"
cargo fmt --all -- --check

echo "==> Checking workspace targets with -D warnings"
CARGO_ENCODED_RUSTFLAGS=$'-D\x1fwarnings' cargo check --workspace --all-targets

echo "==> Running agent-chat-core tests"
cargo test -p agent-chat-core

echo "==> Running llm tests"
cargo test --bin llm

echo "==> All checks passed!"
