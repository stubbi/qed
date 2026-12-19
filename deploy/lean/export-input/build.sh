#!/bin/sh
# Build the export inputs of the counted kernels of v4.33.1 (ADR 0056, decision 5) and check them
# with export-verdicts.sh.
#
#   deploy/lean/export-input/build.sh leanchecker <out dir>
#
# The result is <out dir>/bin/qed-leanchecker-export, Lean's kernel behind a reader of the
# canonical form (leanchecker/), and <out dir>/bin/qed-canonical-dump, the test tool that writes
# kernel inputs from compiled modules. It is a lake project of its own, so the module kernels and
# their keyed binaries (deploy/verify/keyed-binaries.sha256) do not change with it. Run with the
# toolchain's `lean` and `lake` on PATH.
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
  *)
    echo "usage: build.sh leanchecker <out dir>" >&2
    exit 2
    ;;
esac
