#!/usr/bin/env bash
# Build the standalone archive and run the installed binary in a clean directory.
set -euo pipefail

target=$1
shift
if [[ "$target" == *-pc-windows-msvc ]]; then
  # Include the MSVC runtime in the binary.
  export RUSTFLAGS="-C target-feature=+crt-static"
fi

rustup target add "$target"
cargo test --release --locked -p qed-cli --target "$target"
build_log=target/qed-cli-build.jsonl
if ! cargo build --release --locked -p qed-cli --bin qed --target "$target" \
  --message-format=json-render-diagnostics >"$build_log"; then
  cat "$build_log" >&2
  exit 1
fi
python scripts/package-cli.py package "$target" packages "$build_log" "$@"
