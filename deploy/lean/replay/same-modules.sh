#!/bin/sh
# Check that a checker with QED's module lookup replays the modules its upstream program replays.
#
#   sh deploy/lean/replay/same-modules.sh <upstream checker> <checker with QedModules.under>
#
# Run with the toolchain's `lean` on PATH. The targets are:
# - the toolchain's own modules (no LEAN_PATH): a name with modules under it, a name with only a
#   directory, a single module, a fresh replay;
# - small modules compiled here into two LEAN_PATH directories, one package each (Lean finds a
#   module in the first directory that holds its package): a package in the second directory,
#   nested two deep, and a module of the first;
# - a name with no modules.
# For each, the output's lines (sorted: both programs print modules in the order they found them)
# and the exit code must be the same, upstream must succeed on every target but the last and fail
# on that one, and the positive targets must replay at least one module. lean4lean's `adding`
# lines (one per declaration, from tasks that run at once) and its timing lines are left out; its
# count of checked declarations stays. The image build runs this, so a lookup that drifts from
# upstream stops the build (docs/decisions/0022-module-lookup-without-a-scan.md).
set -eu
upstream=$1
ours=$2
unset LEAN_PATH
run() {
  out=$("$@" 2>&1) && status=0 || status=$?
  printf '%s\n' "$out" | grep -v -e '^adding ' -e ': lean4lean took [0-9]*$' | sort
  echo "exit $status"
}
compare() {
  want=$1
  shift
  a=$(run "$upstream" "$@")
  b=$(run "$ours" "$@")
  if [ "$a" != "$b" ]; then
    printf 'same-modules: %s and %s differ on %s\n--- upstream\n%s\n--- ours\n%s\n' \
      "$upstream" "$ours" "$*" "$a" "$b" >&2
    exit 1
  fi
  n=$(printf '%s\n' "$a" | grep -c '^replaying' || true)
  case "$want" in
    ok)
      if [ "$(printf '%s\n' "$a" | tail -n 1)" != "exit 0" ] || [ "$n" -lt 1 ]; then
        printf 'same-modules: %s did not replay %s: %s\n' "$upstream" "$*" "$a" >&2
        exit 1
      fi
      ;;
    fails)
      if [ "$(printf '%s\n' "$a" | tail -n 1)" = "exit 0" ]; then
        printf 'same-modules: %s accepted %s\n' "$upstream" "$*" >&2
        exit 1
      fi
      ;;
  esac
  echo "same-modules: $*: $n modules, $(printf '%s\n' "$a" | grep -v '^replaying' | tr '\n' ' ')"
}

compare ok -v Init.Data.Array.Lex
compare ok -v Std.Data.DHashMap.Internal
compare ok -v Init.Prelude
compare ok -v --fresh Init.Data.Array.Lex.Basic

# Package QedAlpha in one directory, QedBeta in the next.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for m in a/QedAlpha a/QedAlpha/One b/QedBeta b/QedBeta/One b/QedBeta/Two/Deep; do
  dir=${m%%/*}
  mod=${m#*/}
  mkdir -p "$(dirname "$tmp/src/$mod")" "$(dirname "$tmp/$dir/$mod")"
  printf 'def %s : Nat := 0\n' "$(printf '%s' "$mod" | tr '/' '_')" > "$tmp/src/$mod.lean"
  lean -R "$tmp/src" -o "$tmp/$dir/$mod.olean" "$tmp/src/$mod.lean"
done
export LEAN_PATH="$tmp/a:$tmp/b"
compare ok -v QedBeta
compare ok -v QedBeta.Two
compare ok -v QedAlpha.One
unset LEAN_PATH

compare fails No.Such.Module
