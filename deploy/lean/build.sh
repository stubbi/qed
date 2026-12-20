#!/bin/sh
# Build qed-export for one Lean toolchain.
#
#   deploy/lean/build.sh <toolchain, e.g. leanprover/lean4:v4.36.0> <out dir> [<lean4export checkout>]
#
# From v4.35 the toolchain ships the exporter library (`LeanExport`); before it, the library comes
# from leanprover/lean4export at the tag of the same release (pass its checkout as the third
# argument; the Dockerfile clones it at a pinned commit). v4.35.0's LeanExport/Basic.lean, the
# module qed-export imports, is the file v4.36.0 and v4.37.1 ship. The results are
# <out dir>/bin/qed-export and <out dir>/bin/qed-modcheck, the module check and root writer of the
# module-replay profile.
# Before v4.35 there is also <out dir>/bin/qed-leanchecker: the toolchain's own LeanChecker.lean
# with the module lookup and the shared import of deploy/lean/replay, which these toolchains'
# profiles replay modules with (docs/decisions/0022-module-lookup-without-a-scan.md,
# 0026-kernel-replay-imports-once.md).
set -eu
toolchain=$1
out=$2
export_src=${3:-}
here=$(cd "$(dirname "$0")" && pwd)
minor=$(printf '%s' "$toolchain" | sed -n 's/.*:v4\.\([0-9]*\)\..*/\1/p')
[ -n "$minor" ] || { echo "cannot read the minor version of $toolchain" >&2; exit 2; }
mkdir -p "$out"
cd "$out"
printf '%s\n' "$toolchain" > lean-toolchain
if [ "$minor" -ge 35 ]; then
  sed -e 's/@IMPORTS@/import LeanExport.Basic/' -e 's/@OPEN@/LeanExport/' "$here/qed-export/QedExport.lean.in" > QedExport.lean
  # The delta export is built for v4.33.1 (docs/decisions/0056-check-submitted-declarations.md,
  # Work 2); this toolchain's qed-export says so.
  cat > QedDelta.lean <<'EOF'
namespace QedDelta
def main (_ : List String) : IO UInt32 := do
  IO.eprintln "qed-export --delta and --library are built for toolchains before v4.36 only"
  return 2
end QedDelta
EOF
  cat > lakefile.toml <<'EOF'
name = "qedexport"
defaultTargets = ["qed-export"]

[[lean_lib]]
name = "QedDelta"

[[lean_exe]]
name = "qed-export"
root = "QedExport"
supportInterpreter = true

[[lean_exe]]
name = "qed-modcheck"
root = "QedModcheck"
EOF
else
  [ -n "$export_src" ] || { echo "toolchains before v4.35 need a lean4export checkout" >&2; exit 2; }
  sed -e 's/@IMPORTS@/import Export/' -e 's/@OPEN@//' "$here/qed-export/QedExport.lean.in" > QedExport.lean
  cp "$here/qed-export/QedDelta.lean" QedDelta.lean
  mkdir -p Export
  cp "$export_src/Export.lean" .
  cp "$export_src/Export/"*.lean Export/
  cat > lakefile.toml <<'EOF'
name = "qedexport"
defaultTargets = ["qed-export"]

[[lean_lib]]
name = "Export"

[[lean_lib]]
name = "QedModules"

[[lean_lib]]
name = "QedDelta"

[[lean_exe]]
name = "qed-export"
root = "QedExport"
supportInterpreter = true

[[lean_exe]]
name = "qed-modcheck"
root = "QedModcheck"

[[lean_exe]]
name = "qed-leanchecker"
root = "QedLeanchecker"
supportInterpreter = true
EOF
  cp "$here/replay/QedModules.lean" QedModules.lean
  # git apply refuses a hunk whose context lines changed: a toolchain that changed the code
  # around the lookup stops the build here.
  cp "$(lean --print-prefix)/src/lean/LeanChecker.lean" QedLeanchecker.lean
  git apply -p0 "$here/replay/leanchecker.patch"
  checker=qed-leanchecker
fi
cp "$here/qed-export/QedModcheck.lean" QedModcheck.lean
lake build qed-export qed-modcheck ${checker:-}
mkdir -p bin
cp .lake/build/bin/qed-export bin/qed-export
cp .lake/build/bin/qed-modcheck bin/qed-modcheck
if [ -n "${checker:-}" ]; then
  cp ".lake/build/bin/$checker" "bin/$checker"
  sh "$here/replay/same-modules.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"
  sh "$here/replay/same-verdicts.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"
fi
sha256sum bin/*
