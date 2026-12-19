#!/bin/sh
# Build the held private import observation tool against the one qualified source pin.
# Unlike the existing exporter build, this needs no third-party Lean checkout.
set -eu
out=$1
here=$(cd "$(dirname "$0")" && pwd)
pin=819816b2e0a3bf405af45ae5c7af2491d8f5bee6
[ "$(lean --githash)" = "$pin" ] || { echo "qed-view-report needs pinned Lean v4.33.1" >&2; exit 2; }
mkdir -p "$out"
cd "$out"
cat > lean-toolchain <<'EOF'
leanprover/lean4:v4.33.1
EOF
cat > lakefile.toml <<'EOF'
name = "qedviewreport"
defaultTargets = ["qed-view-report"]

[[lean_lib]]
name = "QedModules"

[[lean_lib]]
name = "QedViewObservation"

[[lean_exe]]
name = "qed-view-report"
root = "QedViewReport"
EOF
cp "$here/replay/QedModules.lean" QedModules.lean
cp "$here/view-report/QedViewObservation.lean" QedViewObservation.lean
cp "$here/view-report/QedViewReport.lean" QedViewReport.lean
lake build qed-view-report
mkdir -p bin
cp .lake/build/bin/qed-view-report bin/qed-view-report
