#!/usr/bin/env bash
# Build qed-warm-elab and qed-warm-kernel for the warm-pair bench with the v4.33.1 toolchain of
# the verifier image, inside that image, so the binaries match the image's Lean and C library.
# qed-warm-kernel is built in lean4lean's own project at the commit the image's qed-lean4lean
# is built from, with QED's QedModules, the way deploy/verify/Dockerfile builds qed-lean4lean.
#
#   build.sh SRC_DIR WORK_DIR LEAN4LEAN_COMMIT
set -euo pipefail
src="$1"
work="$2"
commit="$3"
export PATH="/opt/lean/v4.33.1/bin:$PATH" HOME="$work/home"
mkdir -p "$HOME" "$work/bin" "$work/elab"
cd "$work"
cp "$src/QedWarmElab.lean" elab/
printf '%s\n' 'name = "qedwarm"' 'defaultTargets = ["qed-warm-elab"]' '' '[[lean_exe]]' \
  'name = "qed-warm-elab"' 'root = "QedWarmElab"' 'supportInterpreter = true' > elab/lakefile.toml
(cd elab && lake build qed-warm-elab)
git clone --quiet https://github.com/digama0/lean4lean l4l
git -C l4l checkout --quiet "$commit"
(cd l4l && sha256sum -c "$src/lean4lean-replay.sha256")
cp "$src/QedModules.lean" "$src/QedWarmKernel.lean" l4l/
printf '%s\n' '' '[[lean_lib]]' 'name = "QedModules"' '' '[[lean_exe]]' 'name = "qed-warm-kernel"' \
  'root = "QedWarmKernel"' 'supportInterpreter = true' >> l4l/lakefile.toml
if ! (cd l4l && lake build qed-warm-kernel); then
  # What the kernel program calls, for the next attempt.
  grep -rn -A14 "structure FuelConfig" l4l/Lean4Lean || true
  grep -n -B2 -A12 "structure Context\|def replay " l4l/Lean4Lean/Replay.lean || true
  exit 1
fi
install -m 0755 elab/.lake/build/bin/qed-warm-elab l4l/.lake/build/bin/qed-warm-kernel "$work/bin/"
ls -l "$work/bin"
