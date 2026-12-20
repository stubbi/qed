#!/bin/sh
# same-verdicts.sh in export mode (ADR 0056, decision 5): each case of
# deploy/lean/replay/same-verdicts.sh whose modules can be written as a kernel input, with the
# verdict the module path gives it, and the cases decision 5 and the attack corpus add for the
# export input (forged constructors and recursors, new and as entries; names outside the closure;
# a `rfl` across an image change; malformed and non-canonical lines; the slot modes).
#
#   sh deploy/lean/export-input/export-verdicts.sh <qed-canonical-dump> <export input>...
#
# Run with the toolchain's `lean` on PATH. It compiles the modules of deploy/lean/replay/fixtures
# and deploy/lean/export-input/fixtures, rewrites some with deploy/lean/replay/Forge.lean as
# same-verdicts.sh does, writes each case's kernel input with qed-canonical-dump and gives it to
# every export input. Every export input must give each case the verdict it expects, and all of
# them the same exit code (README.md, "Exit codes"):
# - `ok`: exit 0, `ready` before anything else, and `checked <n> declarations`;
# - `fails <text>`: exit 40 with the export input's report of the problem, holding the text;
# - `refused <name>`: exit 40 with the kernel's error for a name the environment holds
#   (`already been declared '<name>'`, rule 4);
# - `malformed`: exit 41 (an input no export input reads, a closure other than a pool's, or one
#   without Init.Prelude);
# - `rejected`: exit 40 or 41 (a line one reader reads and another refuses to);
# - `crashed`: exit 43 and no report of a problem (a fault of the run after `ready`, such as an
#   import that is not on LEAN_PATH), never the rejection of a valid input.
# Every input that passes is also read and written back with `--rewrite`, which must give its bytes.
# The image build runs this, so an export input that judges a case otherwise stops the build.
set -eu
dump=$1
shift
[ "$#" -ge 1 ] || { echo "usage: export-verdicts.sh <qed-canonical-dump> <export input>..." >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
replay=$here/../replay
unset LEAN_PATH
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/lib" "$tmp/run" "$tmp/lib-e" "$tmp/lib-s"
compile() { # <dir> <source root> <module> [LEAN_PATH]
  LEAN_PATH=${4:-$tmp/lib:$tmp/run} lean -R "$2" -o "$tmp/$1/$3.olean" "$2/$3.lean"
}
for m in QedX QedY; do compile lib "$replay/fixtures" "$m"; done
for m in QedR QedC1 QedC2 QedC3 QedC4 QedC5 QedC6 QedD0 QedD1 QedD2 QedD3 QedU2 QedU3 QedL1 QedT1 \
  QedT2 QedOnT2 QedBad QedO1 QedP0 QedS0 QedDupT QedDupS QedDupI QedA0 QedDupA; do
  compile run "$replay/fixtures" "$m"
done
for m in QedIndB QedOnIndB QedTree QedForms; do compile run "$here/fixtures" "$m"; done
compile lib-e "$here/fixtures/lib-e" QedLibC "$tmp/lib-e"
compile lib-s "$here/fixtures/lib-s" QedLibC "$tmp/lib-s"
compile run "$here/fixtures" QedLibX "$tmp/lib-e:$tmp/run"
compile run "$here/fixtures" QedLibF "$tmp/lib-s:$tmp/run"
forge() {
  LEAN_PATH=$tmp/lib:$tmp/run lean --run "$replay/Forge.lean" "$1" "$tmp/run/$2.olean" "$tmp/forged.olean" "$2" "$3" ${4:+"$4"}
  mv "$tmp/forged.olean" "$tmp/run/$2.olean"
}
forge value QedBad QedBad.t False
forge value QedT1 QedTwice.same False
forge value QedO1 QedO1.w Lean.Json
forge import QedR QedY
forge import QedDupT QedT2
forge value QedDupT QedTwice.same False
forge import QedDupS QedS0
forge import QedDupI QedT2
forge import QedDupA QedA0

# The library a case's kernels read: lib (the default), lib-e or lib-s, each with run.
library=lib
# Extra arguments of the export inputs: a pool's or a generic slot's modules.
kargs=""
# A rewrite of the case's input, for the cases of lines a reader may read otherwise.
edit=""

fail() {
  printf 'export-verdicts: %s (%s): %s\n--- %s (exit %s)\n%s\n' "$label" "$what" "$1" "$kernel" "$status" "$out" >&2
  exit 1
}

check() { # <want> <what> <dump arguments>...
  want=$1
  what=$2
  shift 2
  label="$*${kargs:+ [$kargs]}${edit:+ [$(printf '%s' "$edit" | tr '\n' ' ')]} in $library"
  LEAN_PATH=$tmp/lib:$tmp/lib-e:$tmp/run "$dump" "$@" > "$tmp/case.input"
  if [ -n "$edit" ]; then
    sed -e "$edit" "$tmp/case.input" > "$tmp/edited.input"
    cmp -s "$tmp/case.input" "$tmp/edited.input" && { echo "export-verdicts: $label: the edit changed nothing" >&2; exit 1; }
    mv "$tmp/edited.input" "$tmp/case.input"
  fi
  first=""
  for kernel in $kernels; do
    # shellcheck disable=SC2086 # module names have no spaces
    out=$(LEAN_PATH=$tmp/$library:$tmp/run "$kernel" $kargs < "$tmp/case.input" 2>&1) && status=0 || status=$?
    case "$want" in
      ok)
        [ "$status" -eq 0 ] || fail "it did not pass"
        [ "$(printf '%s\n' "$out" | head -n 1)" = ready ] || fail "it did not print ready first"
        printf '%s\n' "$out" | grep -q '^checked [0-9]* declarations$' || fail "it did not count what it checked"
        LEAN_PATH=$tmp/$library:$tmp/run "$kernel" --rewrite < "$tmp/case.input" > "$tmp/rewritten" ||
          fail "it could not read and write the input back"
        cmp -s "$tmp/case.input" "$tmp/rewritten" || fail "it wrote the input back otherwise"
        ;;
      fails)
        [ "$status" -eq 40 ] || fail "it did not fail with exit 40"
        printf '%s\n' "$out" | grep -q 'export found a problem in' || fail "it did not report the problem"
        printf '%s\n' "$out" | grep -qF "$what" || fail "it did not name $what"
        ;;
      refused)
        [ "$status" -eq 40 ] || fail "it did not refuse with exit 40"
        printf '%s\n' "$out" | grep -qF "already been declared '$what'" || fail "it did not name $what"
        ;;
      malformed)
        [ "$status" -eq 41 ] || fail "it did not refuse the input with exit 41"
        ;;
      rejected)
        [ "$status" -eq 40 ] || [ "$status" -eq 41 ] || fail "it did not reject the input"
        ;;
      crashed)
        [ "$status" -eq 43 ] || fail "it did not end with exit 43"
        printf '%s\n' "$out" | grep -q 'found a problem' && fail "it reported a problem with the input"
        ;;
    esac
    if [ "$want" != rejected ]; then
      [ -z "$first" ] || [ "$first" = "$status" ] || fail "the export inputs exit with $first and $status"
      first=$status
    fi
  done
  echo "export-verdicts: $label: $want"
}
kernels="$*"

# The cases of same-verdicts.sh. A module path's run of several modules is here one submission,
# the last module, with the modules before it as registry entries or as the library.
check ok "a module alone" QedC1
check ok "a chain of two, the first an entry" QedC2 QedC1
check ok "a chain of six, five entries" QedC6 QedC1 QedC2 QedC3 QedC4 QedC5
check ok "a diamond of entries" QedD3 QedD0 QedD1 QedD2
check ok "a diamond from the library" QedD3
check ok "unconnected modules with other imports" QedU2
check ok "a module with other imports" QedU3
# A closure without Init.Prelude holds none of the constants rule 4 must keep a unit from declaring.
check malformed "no imports, so no Init.Prelude" QedP0
# The kernels see only the closure: the reader refuses a new name any library module declares
# (decision 2), inside the closure or outside it.
check ok "a name a library module declares, outside the module's imports" QedL1
check fails QedBad.t QedBad
check fails QedTwice.same QedT1
# A name outside the exact closure: QedO1.w names Lean.Json, which its imports do not reach.
check fails QedO1.w QedO1
# QedR's module file forged to import QedY too: two modules of the closure declare QedDup.x, so the
# library cannot be imported. A broken library image is a fault of the run, never a verdict.
check crashed "a closure whose modules declare one name twice" QedR
check refused QedDup.x QedR QedX QedY
check refused QedTwice.same QedDupT
check refused QedTwice.same QedDupT QedT2
check refused QedSorry.t QedDupS
check refused QedAx.t QedDupA
# A theorem the library has the same is left out by the reader (decision 2). Given to the kernels,
# it is a name the environment holds.
check refused QedTwice.same QedDupI
# An entry marked as a copy of a theorem the environment holds the same is left out; one with
# another proof is refused.
check ok "an entry marked as a copy of a library theorem" QedOnT2 QedDupI --copy QedTwice.same
check refused QedTwice.same QedOnT2 QedDupT --copy QedTwice.same

# Inductive types, and the constructs whose reading the canonical form fixes.
check ok "an inductive type" QedIndB
check ok "an inductive entry" QedOnIndB QedIndB
# Lean adds an unsafe `_unsafe_rec` definition for each recursive definition, for its compiled code.
# The reader refuses unsafe declarations (decision 4), and so does the export input.
check malformed "a recursive definition with its _unsafe_rec" QedTree
check ok "a nested inductive type, its _unsafe_rec left out" QedTree \
  --leave-out QedTree.size._unsafe_rec --leave-out QedTree.sizes._unsafe_rec
check ok "the same, every _unsafe_rec left out" QedTree --leave-out-unsafe-rec
check ok "literals, let, projections, imax and quoted names" QedForms

# A submission as the registry stores it: one unit for each entry it gives, each checked by the
# kernel in the environment of the units before it.
check ok "a submission as one unit for each entry" QedC6 QedC1 QedC2 QedC3 QedC4 QedC5 --split
check ok "an inductive type and its use, one unit for each" QedOnIndB QedIndB --split
check ok "a nested inductive type and a mutual block, one unit for each" QedTree --leave-out-unsafe-rec --split
check ok "literals, let and projections, one unit for each declaration" QedForms --split
check fails QedBad.t QedBad --split
check refused QedDup.x QedR QedX QedY --split
# An entry enters without a check, so each constant it uses must be in the environment already:
# here QedC1.t's QedC1.n is not, and the submission could otherwise define it.
check fails "QedC1.t uses QedC1.n, which the environment does not hold" QedC2 QedC1 --leave-out QedC1.n

# Rule 3: a constructor or recursor line that differs from the one the kernel generates, new and as
# an entry, whose other declarations enter without a check.
check fails QedB.rec QedIndB --forge-rec QedB.rec
check fails QedB.a QedIndB --forge-ctor QedB.a
check fails QedB.rec QedOnIndB QedIndB --forge-rec QedB.rec
check fails QedB.a QedOnIndB QedIndB --forge-ctor QedB.a

# A `rfl` across an image change: the same lines pass in image E and fail in image S.
library=lib-e
check ok "a theorem by rfl in the image it was made in" QedLibX
library=lib-s
check fails QedLibX.x QedLibX
# Entries enter without a check (decision 5): an entry made in E that does not hold in S proves
# False here. The trusted side refuses such an import at intake, because QedLib.c's closure hash
# differs in S (decisions 2 and 6), and re-checks the entry in S (decision 8).
check ok "an entry from another image, which only intake refuses" QedLibF QedLibX
library=lib

# Lines the canonical form does not have, and spellings it does not have.
edit='s/{"thm":{/{"axiom":{/'
check malformed "an axiom" QedC1
edit='1,/,"ie":0}$/s/,"ie":0}$/,"ie":0,"mdata":{"data":{},"expr":0}}/'
check malformed "mdata" QedC1
edit='1,/"const":{"name":/s/"const":{"name":/"const":{ "name":/'
check rejected "a space" QedC1
edit='s/"githash":"[0-9a-f]*"/"githash":"0000000000000000000000000000000000000000"/'
check malformed "a unit made for another Lean" QedC1
edit='s/"nondep":false/"nondep":true/'
check rejected "a let marked as non-dependent" QedForms
edit='s/"natVal":"12345678901234567890123"/"natVal":"012345678901234567890123"/'
check rejected "a natural number literal with a leading zero" QedForms
edit='s/\\u0009/\\t/'
check rejected "a string literal with an escape the canonical form spells otherwise" QedForms
edit='1,/"str":"QedC1"/s/"str":"QedC1"/"str":"Qed\\u0043\\u0031"/'
check rejected "a name part spelled with escapes" QedC1
edit='s/"units":1/"units":2/'
check malformed "a header with another count of units" QedC1
edit='s/"kind":"submission"/"kind":"entries"/'
check malformed "no submission" QedC1
edit='s/"copies":\[\]/"copies":[0]/'
check fails "copy" QedC1
# The second submission unit marked as entries: entries come before the submission, never in it.
edit='/"kind":"submission"/{
x
s/^/x/
/^xx$/{
x
s/"kind":"submission"/"kind":"entries"/
b
}
x
}'
check malformed "entries after a submission unit" QedForms --split
# A fault after `ready` is no verdict on the input: an import no module file on LEAN_PATH has.
edit='1s/\[\["Init"\]\]/[["QedNowhere"]]/'
check crashed "an import that is not on LEAN_PATH" QedC1
edit=""

# The slot modes: a pool's closure finalized before the input, and module files read before it.
kargs="--pool QedD1 QedD2"
check ok "a pool of the input's closure" QedD3
kargs="--pool QedD1"
check malformed "a pool of another closure" QedD3
kargs="--generic QedD1 QedD2 QedU3"
check ok "a generic slot" QedD3
kargs=""
