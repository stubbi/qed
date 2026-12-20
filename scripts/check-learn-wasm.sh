#!/usr/bin/env bash
# Build QED's course judge for the browser (`qed-learn-wasm`), check it against its size budget,
# and run its smoke test in Node (docs/learn.md, "Checking in the browser"). The budget applies
# after `wasm-opt -Oz`, or to the build as it is when wasm-opt is not installed.
set -euo pipefail
cd "$(dirname "$0")/.."

budget=$((1024 * 1024))
cargo build --locked -p qed-learn-wasm --target wasm32-unknown-unknown --profile wasm
built=target/wasm32-unknown-unknown/wasm/qed_learn_wasm.wasm
out=target/qed-learn.wasm
echo "built: $(wc -c <"$built" | tr -d ' ') bytes"
if command -v wasm-opt >/dev/null; then
  wasm-opt -Oz "$built" -o "$out"
  echo "after wasm-opt -Oz: $(wc -c <"$out" | tr -d ' ') bytes"
else
  echo "wasm-opt is not installed: the budget applies to the build as it is"
  cp "$built" "$out"
fi
size=$(wc -c <"$out" | tr -d ' ')
if [ "$size" -gt "$budget" ]; then
  echo "qed-learn.wasm is $size bytes, over its budget of $budget" >&2
  exit 1
fi
echo "qed-learn.wasm: $size bytes, budget $budget"
node crates/qed-learn-wasm/smoke/smoke.mjs "$out"
