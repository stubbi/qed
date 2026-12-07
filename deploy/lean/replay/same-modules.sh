#!/bin/sh
# Check that a checker with QED's module lookup replays the modules its upstream program replays.
#
#   deploy/lean/replay/same-modules.sh <upstream checker> <checker with QedModules.under>
#
# Both run on the toolchain's own modules (no LEAN_PATH), with targets that are a module with
# modules under it, modules under a name with no module of its own, a single module, a fresh
# replay and a name with no modules. For each, the output's lines, sorted because both programs
# print modules in the order they found them, and the exit code must be the same. lean4lean's
# `adding` lines, one per declaration from tasks that run at once, are left out; its count of
# checked declarations stays. The image build runs this, so a lookup that drifts from upstream
# stops the build (docs/decisions/0022-module-lookup-without-a-scan.md).
set -eu
upstream=$1
ours=$2
unset LEAN_PATH
run() {
  out=$("$@" 2>&1) && status=0 || status=$?
  printf '%s\n' "$out" | grep -v '^adding ' | sort
  echo "exit $status"
}
for target in "-v Init.Data.Array.Lex" "-v Std.Data.DHashMap.Internal" "-v Init.Prelude" \
  "-v --fresh Init.Data.Array.Lex.Basic" "No.Such.Module"; do
  # shellcheck disable=SC2086 # each target is a flag and a module name
  a=$(run "$upstream" $target)
  # shellcheck disable=SC2086
  b=$(run "$ours" $target)
  if [ "$a" != "$b" ]; then
    printf 'same-modules: %s and %s differ on %s\n--- upstream\n%s\n--- ours\n%s\n' \
      "$upstream" "$ours" "$target" "$a" "$b" >&2
    exit 1
  fi
  n=$(printf '%s\n' "$a" | grep -c '^replaying' || true)
  echo "same-modules: $target: $n modules, $(printf '%s\n' "$a" | grep -v '^replaying' | tr '\n' ' ')"
done
