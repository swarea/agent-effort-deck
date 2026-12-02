#!/usr/bin/env bash
# The verification entry point used locally and in CI.
# Set RUSTUP_TOOLCHAIN=1.88.0 to check the minimum supported Rust version.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) AED_TEST_BIN=target/debug/aed.exe python tests/windows.py ;;
  *) AED_TEST_BIN=target/debug/aed python3 tests/session.py ;;
esac
