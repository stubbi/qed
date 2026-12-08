#!/bin/sh
# Build the independent-kernel observer inside the same exact Lean4Lean checkout
# as the existing verifier kernel. Run before the image removes .git.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
source=$1
lean_pin=819816b2e0a3bf405af45ae5c7af2491d8f5bee6
kernel_pin=61ff34ddcc852e9cec61a73f3e688b6b2011b78e
[ "$(lean --githash)" = "$lean_pin" ] || { echo "observer needs pinned Lean v4.33.1" >&2; exit 2; }
cd "$source"
[ "$(git rev-parse HEAD)" = "$kernel_pin" ] || { echo "observer needs pinned Lean4Lean source" >&2; exit 2; }
git diff --quiet HEAD -- Lean4Lean lake-manifest.json lean-toolchain
cp "$here/replay/QedModules.lean" QedModules.lean
cp "$here/view-report/QedViewObservation.lean" QedViewObservation.lean
cp "$here/view-report/QedLean4leanViewReport.lean" QedLean4leanViewReport.lean
if ! grep -qx 'name = "QedModules"' lakefile.toml; then
    printf '\n[[lean_lib]]\nname = "QedModules"\n' >> lakefile.toml
fi
if ! grep -qx 'name = "QedViewObservation"' lakefile.toml; then
    cat >> lakefile.toml <<'EOF2'

[[lean_lib]]
name = "QedViewObservation"

[[lean_exe]]
name = "qed-lean4lean-view-report"
root = "QedLean4leanViewReport"
EOF2
fi
lake build qed-lean4lean-view-report
mkdir -p bin
cp .lake/build/bin/qed-lean4lean-view-report bin/qed-lean4lean-view-report
