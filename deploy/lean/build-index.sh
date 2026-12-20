#!/bin/sh
# Build qed-index, the library indexer of ADR 0057 (Work 2), for the pinned Lean v4.33.1.
#
#   deploy/lean/build-index.sh <out dir>
#
# The result is <out dir>/bin/qed-index. It is a Lake project of its own, so the qed-export
# project and the binaries the replay keys stay as they are. It runs the interpreter for the
# initializers of the modules it imports (supportInterpreter).
set -eu
out=$1
here=$(cd "$(dirname "$0")" && pwd)
pin=819816b2e0a3bf405af45ae5c7af2491d8f5bee6
[ "$(lean --githash)" = "$pin" ] || { echo "qed-index needs pinned Lean v4.33.1" >&2; exit 2; }
mkdir -p "$out"
cd "$out"
cat > lean-toolchain <<'TOOLCHAIN'
leanprover/lean4:v4.33.1
TOOLCHAIN
cat > lakefile.toml <<'LAKEFILE'
name = "qedindex"
defaultTargets = ["qed-index"]

[[lean_exe]]
name = "qed-index"
root = "QedIndex"
supportInterpreter = true
LAKEFILE
cp "$here/index/QedIndex.lean" QedIndex.lean
lake build qed-index
mkdir -p bin
cp .lake/build/bin/qed-index bin/qed-index
sha256sum bin/qed-index
