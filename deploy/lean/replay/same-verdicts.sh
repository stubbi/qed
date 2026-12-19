#!/bin/sh
# Check that a checker that replays a run's modules in one process gives every run the verdict its
# upstream program gives when each module is replayed in a process of its own, as QED's module
# kernels did before ADR 0026.
#
#   sh deploy/lean/replay/same-verdicts.sh <upstream checker> <checker with QedModules.Imports>
#
# Run with the toolchain's `lean` on PATH. It compiles the modules in fixtures/ (QedX and QedY into
# a library directory, the rest into a run directory), rewrites eight of them with Forge.lean, and
# for each case below runs, with the modules in the order given and, for several, in the reverse
# order:
# - upstream, one process per module, one after another, stopping at the first that fails (the
#   loop QED ran before ADR 0026);
# - ours, one process with every module.
# Both programs replay a process's modules in the reverse of the order given (`targetModules` is
# built with `List.insert`, which puts a new module first). A module's environment could only take
# something from a module replayed before it in the same process, so each case runs in both orders.
# The exit codes must be the same, and must say what the case expects: `ok` (0) or `fails` (not 0,
# and both outputs name the constant or module that fails), or `same` (the two programs disagree
# on it, so only the comparison counts). A case that passes must replay the same modules in both,
# and lean4lean's count of checked declarations must be the sum of the per-module counts.
# Two expectations depart from upstream, for a module that declares a name its imports have
# (QedModules.lean, stubbi/qed#176), which upstream leanchecker skips unchecked when it is a
# theorem with the same statement and upstream lean4lean always refuses: `refused` (ours exits
# with 1 and prints the kernel's error for that name, `already been declared '<name>'`) and `kept`
# (the theorem is the imported one, proof and all, and ours exits 0 and replays every module),
# whatever upstream does. The image build runs this, so a
# checker that judges a run otherwise stops the build.
set -eu
upstream=$1
ours=$2
here=$(cd "$(dirname "$0")" && pwd)
unset LEAN_PATH
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/lib" "$tmp/run"
export LEAN_PATH="$tmp/lib:$tmp/run"
for m in lib/QedX lib/QedY run/QedR run/QedC1 run/QedC2 run/QedC3 run/QedC4 run/QedC5 run/QedC6 \
  run/QedD0 run/QedD1 run/QedD2 run/QedD3 run/QedU1 run/QedU2 run/QedU3 run/QedK1 run/QedK2 \
  run/QedL1 run/QedT1 run/QedT2 run/QedOnT2 run/QedBad run/QedOnBad run/QedO1 run/QedP0 \
  run/QedS0 run/QedDupT run/QedDupS run/QedDupI run/QedA0 run/QedDupA; do
  lean -R "$here/fixtures" -o "$tmp/$m.olean" "$here/fixtures/${m#*/}.lean"
done
forge() {
  lean --run "$here/Forge.lean" "$1" "$tmp/run/$2.olean" "$tmp/forged.olean" "$2" "$3" ${4:+"$4"}
  mv "$tmp/forged.olean" "$tmp/run/$2.olean"
}
forge value QedBad QedBad.t False
forge value QedT1 QedTwice.same False
forge value QedO1 QedO1.w Lean.Json
forge import QedR QedY
# Each Dup module declares a name of the module it is made to import: a theorem with another
# proof, which does not check, with a proof where the import's is `sorry`, with the same proof, and
# a theorem where the import has an axiom.
forge import QedDupT QedT2
forge value QedDupT QedTwice.same False
forge import QedDupS QedS0
forge import QedDupI QedT2
forge import QedDupA QedA0

run() {
  out=$("$@" 2>&1) && status=0 || status=$?
  printf '%s\n' "$out"
  return "$status"
}
# The lines both programs print the same way, sorted: tasks and processes print in other orders.
modules() { printf '%s\n' "$1" | grep '^replaying ' | sort -u; }
count() { printf '%s\n' "$1" | sed -n 's/^checked \([0-9]*\) declarations$/\1/p' | awk '{ n += $1 } END { print n + 0 }'; }

fail() {
  printf 'same-verdicts: %s (%s): %s\n--- upstream, one process per module (exit %s)\n%s\n--- ours, one process (exit %s)\n%s\n' \
    "$mods" "$what" "$1" "$old_status" "$old" "$new_status" "$new" >&2
  exit 1
}

check() {
  want=$1
  what=$2
  shift 2
  compare "$@"
  if [ "$#" -gt 1 ]; then
    reversed=""
    for m in "$@"; do reversed="$m $reversed"; done
    # shellcheck disable=SC2086 # module names have no spaces
    compare $reversed
  fi
}

compare() {
  mods="$*"
  old=""
  old_status=0
  for m in "$@"; do
    out=$(run "$upstream" -v "$m") && s=0 || s=$?
    old="$old$out
"
    if [ "$s" -ne 0 ]; then
      old_status=$s
      break
    fi
  done
  new=$(run "$ours" -v "$@") && new_status=0 || new_status=$?
  case "$want" in
    refused | kept)
      if [ "$want" = refused ]; then
        [ "$new_status" -eq 1 ] || fail "ours did not refuse it"
        printf '%s\n' "$new" | grep -qF "already been declared '$what'" ||
          fail "ours did not name $what"
      else
        [ "$new_status" -eq 0 ] || fail "ours did not keep it"
        [ "$(modules "$new" | wc -l)" -eq "$#" ] || fail "a module was not replayed"
      fi
      echo "same-verdicts: $*: exit $new_status, upstream exit $old_status"
      return
      ;;
  esac
  [ "$old_status" -eq "$new_status" ] || fail "the exit codes differ"
  case "$want" in
    ok)
      [ "$old_status" -eq 0 ] || fail "upstream did not pass it"
      [ "$(modules "$old")" = "$(modules "$new")" ] || fail "they replayed other modules"
      [ "$(modules "$new" | wc -l)" -eq "$#" ] || fail "a module was not replayed"
      [ "$(count "$old")" -eq "$(count "$new")" ] || fail "they checked other declarations"
      ;;
    fails)
      [ "$old_status" -ne 0 ] || fail "upstream passed it"
      printf '%s\n' "$old" | grep -qF "$what" || fail "upstream did not name $what"
      printf '%s\n' "$new" | grep -qF "$what" || fail "ours did not name $what"
      ;;
    same) ;;
  esac
  echo "same-verdicts: $*: exit $new_status"
}

check ok "a chain of one" QedC1
check ok "a chain of two" QedC1 QedC2
check ok "a chain of three" QedC1 QedC2 QedC3
check ok "a chain of four" QedC1 QedC2 QedC3 QedC4
check ok "a chain of five" QedC1 QedC2 QedC3 QedC4 QedC5
check ok "a chain of six" QedC1 QedC2 QedC3 QedC4 QedC5 QedC6
check ok "a diamond" QedD0 QedD1 QedD2 QedD3
check ok "unconnected modules with other imports" QedU1 QedU2 QedU3
check ok "one name in two unconnected modules" QedK1 QedK2
check ok "a name a library module declares, outside the module's imports" QedU2 QedL1
check fails QedBad.t QedBad
check fails QedBad.t QedC1 QedBad QedC2
check fails QedBad.t QedOnBad QedBad
check fails QedTwice.same QedT2 QedT1
check fails QedTwice.same QedT1 QedOnT2
check fails QedO1.w QedO1 QedU3
check fails QedDup.x QedR
check fails QedDup.x QedC1 QedR
check refused QedTwice.same QedDupT
check refused QedTwice.same QedT2 QedDupT
check refused QedSorry.t QedDupS
check refused QedAx.t QedDupA
check refused QedAx.t QedA0 QedDupA
check kept "a theorem the imports have the same" QedDupI
check kept "a theorem the imports have the same, with the module it imports" QedT2 QedDupI
check same "no imports" QedP0 QedC1
