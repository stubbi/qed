#!/bin/sh
# Build the export inputs of the counted kernels of v4.33.1 (ADR 0056, decision 5) and check them
# with export-verdicts.sh and, once both are built, differential.sh.
#
#   deploy/lean/export-input/build.sh leanchecker <out dir>
#   deploy/lean/export-input/build.sh lean4lean <lean4lean dir> <leanchecker out dir>
#
# The result is <out dir>/bin/qed-leanchecker-export, Lean's kernel behind a reader of the
# canonical form (leanchecker/), and <out dir>/bin/qed-canonical-dump, the test tool that writes
# kernel inputs from compiled modules. It is a lake project of its own, so the module kernels and
# their keyed binaries (deploy/verify/keyed-binaries.sha256) do not change with it. The second
# form adds bin/qed-lean4lean-export, lean4lean's kernel behind a reader of its own (lean4lean/),
# to the lean4lean checkout that qed-lean4lean was built in, after qed-lean4lean was installed, so
# that it does not change either. Run with the toolchain's `lean` and `lake` on PATH.
set -eu
kind=$1
out=$2
here=$(cd "$(dirname "$0")" && pwd)
case "$kind" in
  leanchecker)
    mkdir -p "$out"
    cd "$out"
    printf '%s\n' leanprover/lean4:v4.33.1 > lean-toolchain
    cat > lakefile.toml <<'EOF'
name = "qedexportinput"
defaultTargets = ["qed-leanchecker-export"]

[[lean_lib]]
name = "QedModules"

[[lean_lib]]
name = "QedLeancheckerForm"

[[lean_exe]]
name = "qed-leanchecker-export"
root = "QedLeancheckerExport"
supportInterpreter = true

[[lean_exe]]
name = "qed-canonical-dump"
root = "QedCanonicalDump"
supportInterpreter = true
EOF
    cp "$here/../replay/QedModules.lean" QedModules.lean
    cp "$here/leanchecker/QedLeancheckerForm.lean" "$here/leanchecker/QedLeancheckerExport.lean" \
      "$here/leanchecker/QedCanonicalDump.lean" .
    lake build qed-leanchecker-export qed-canonical-dump
    mkdir -p bin
    cp .lake/build/bin/qed-leanchecker-export bin/qed-leanchecker-export
    cp .lake/build/bin/qed-canonical-dump bin/qed-canonical-dump
    sh "$here/export-verdicts.sh" "$out/bin/qed-canonical-dump" "$out/bin/qed-leanchecker-export"
    sha256sum bin/*
    ;;
  lean4lean)
    # $2 is the lean4lean checkout that qed-lean4lean was built in, with QedModules; $3 is the
    # leanchecker export input's <out dir>, for qed-canonical-dump and the other export input.
    other=$3
    cd "$out"
    printf '\n[[lean_lib]]\nname = "QedLean4leanForm"\n\n[[lean_exe]]\nname = "qed-lean4lean-export"\nroot = "QedLean4leanExport"\nsupportInterpreter = true\n' >> lakefile.toml
    cp "$here/lean4lean/QedLean4leanForm.lean" "$here/lean4lean/QedLean4leanExport.lean" .
    lake build qed-lean4lean-export
    mkdir -p bin
    cp .lake/build/bin/qed-lean4lean-export bin/qed-lean4lean-export
    sh "$here/export-verdicts.sh" "$other/bin/qed-canonical-dump" "$other/bin/qed-leanchecker-export" \
      "$out/bin/qed-lean4lean-export"
    sh "$here/differential.sh" "$other/bin/qed-canonical-dump" "$other/bin/qed-leanchecker-export" \
      "$out/bin/qed-lean4lean-export"
    sha256sum bin/qed-lean4lean-export
    ;;
  *)
    echo "usage: build.sh leanchecker <out dir> | build.sh lean4lean <lean4lean dir> <leanchecker out dir>" >&2
    exit 2
    ;;
esac
