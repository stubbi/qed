#!/bin/sh
# Build qed-export for one Lean toolchain.
#
#   deploy/lean/build.sh <toolchain, e.g. leanprover/lean4:v4.36.0> <out dir> [<lean4export checkout>]
#
# From v4.36 the toolchain ships the exporter library (`LeanExport`); before it, the library comes
# from leanprover/lean4export at the tag of the same release (pass its checkout as the third
# argument; the Dockerfile clones it at a pinned commit). The results are <out dir>/bin/qed-export
# and <out dir>/bin/qed-modcheck, the module check and root writer of the module-replay profile.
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
if [ "$minor" -ge 36 ]; then
  sed -e 's/@IMPORTS@/import LeanExport.Basic/' -e 's/@OPEN@/LeanExport/' "$here/qed-export/QedExport.lean.in" > QedExport.lean
  cat > lakefile.toml <<'EOF'
name = "qedexport"
defaultTargets = ["qed-export"]

[[lean_exe]]
name = "qed-export"
root = "QedExport"
supportInterpreter = true

[[lean_exe]]
name = "qed-modcheck"
root = "QedModcheck"
EOF
else
  [ -n "$export_src" ] || { echo "toolchains before v4.36 need a lean4export checkout" >&2; exit 2; }
  sed -e 's/@IMPORTS@/import Export/' -e 's/@OPEN@//' "$here/qed-export/QedExport.lean.in" > QedExport.lean
  mkdir -p Export
  cp "$export_src/Export.lean" .
  cp "$export_src/Export/"*.lean Export/
  cat > lakefile.toml <<'EOF'
name = "qedexport"
defaultTargets = ["qed-export"]

[[lean_lib]]
name = "Export"

[[lean_exe]]
name = "qed-export"
root = "QedExport"
supportInterpreter = true

[[lean_exe]]
name = "qed-modcheck"
root = "QedModcheck"
EOF
fi
cp "$here/qed-export/QedModcheck.lean" QedModcheck.lean
lake build qed-export qed-modcheck
mkdir -p bin
cp .lake/build/bin/qed-export bin/qed-export
cp .lake/build/bin/qed-modcheck bin/qed-modcheck
sha256sum bin/qed-export bin/qed-modcheck
