#!/bin/sh
# The differential test of the export inputs' parsers (ADR 0056, decision 5, rule 2).
#
#   sh deploy/lean/export-input/differential.sh <qed-canonical-dump> <export input>...
#
# Run with the toolchain's `lean` on PATH. For each base input, written by qed-canonical-dump from
# compiled fixtures, every export input must write the base back byte for byte with `--rewrite`.
# Then qed-canonical-dump makes mutants of the base's submission, one change each: a digit, a
# literal, a key, a binder kind, a spelling the canonical form does not have, a line removed,
# repeated or moved. For every mutant the export inputs must agree on whether their reader and
# writer give the mutant's own bytes back (one may refuse a line the other reads and writes
# otherwise: both are a refusal under rule 1). For every tenth mutant they must also agree on
# whether the kernel accepts it. An unexpected exit fails the test even if both programs crash.
set -eu
dump=$1
shift
[ "$#" -ge 2 ] || { echo "usage: differential.sh <qed-canonical-dump> <export input> <export input>..." >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
replay=$here/../replay
count=${QED_DIFFERENTIAL_MUTANTS:-150}
unset LEAN_PATH
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/lib" "$tmp/run"
compile() { # <source root> <module>
  LEAN_PATH=$tmp/lib:$tmp/run lean -R "$1" -o "$tmp/run/$2.olean" "$1/$2.lean"
}
for m in QedC1 QedC2 QedC3 QedC4 QedC5 QedC6; do compile "$replay/fixtures" "$m"; done
for m in QedIndB QedOnIndB QedTree QedForms; do compile "$here/fixtures" "$m"; done

fail() {
  printf 'differential: %s: %s\n' "$label" "$1" >&2
  exit 1
}

seed=1
mutants=0
canonical=0
checked=0
held=0
for base in "QedForms" "QedOnIndB QedIndB" \
  "QedTree --leave-out QedTree.size._unsafe_rec --leave-out QedTree.sizes._unsafe_rec" \
  "QedC6 QedC1 QedC2 QedC3 QedC4 QedC5"; do
  label=$base
  # shellcheck disable=SC2086 # module names have no spaces
  LEAN_PATH=$tmp/lib:$tmp/run "$dump" $base > "$tmp/base.input"
  for kernel in "$@"; do
    "$kernel" --rewrite < "$tmp/base.input" > "$tmp/rewritten" || fail "$kernel could not read the base"
    cmp -s "$tmp/base.input" "$tmp/rewritten" || fail "$kernel wrote the base back otherwise"
  done
  rm -rf "$tmp/mutants"
  "$dump" --mutants "$seed" "$count" "$tmp/mutants" < "$tmp/base.input"
  seed=$((seed + 1))
  k=0
  while [ "$k" -lt "$count" ]; do
    m=$tmp/mutants/mutant-$k.input
    label="$base, mutant $k"
    first=""
    for kernel in "$@"; do
      if "$kernel" --rewrite < "$m" > "$tmp/rewritten" 2>/dev/null; then
        if cmp -s "$m" "$tmp/rewritten"; then same=yes; else same=no; fi
      else
        status=$?
        [ "$status" -eq 2 ] || fail "$kernel --rewrite failed with exit $status"
        same=no
      fi
      [ -z "$first" ] || [ "$first" = "$same" ] ||
        fail "the export inputs disagree on whether it is canonical: $(diff "$tmp/base.input" "$m" | head -n 4)"
      first=$same
    done
    [ "$same" = no ] || canonical=$((canonical + 1))
    if [ $((k % 10)) -eq 0 ]; then
      verdict=""
      for kernel in "$@"; do
        status=0
        LEAN_PATH=$tmp/lib:$tmp/run "$kernel" < "$m" > /dev/null 2>&1 || status=$?
        case "$status" in
          0) v=accepted ;;
          2|10) v=refused ;;
          *) fail "$kernel failed with exit $status" ;;
        esac
        [ -z "$verdict" ] || [ "$verdict" = "$v" ] ||
          fail "the export inputs disagree on whether it holds: $(diff "$tmp/base.input" "$m" | head -n 4)"
        verdict=$v
      done
      checked=$((checked + 1))
      [ "$verdict" = refused ] || held=$((held + 1))
    fi
    mutants=$((mutants + 1))
    k=$((k + 1))
  done
  echo "differential: $base: $count mutants, the export inputs agree"
done
echo "differential: $mutants mutants, no disagreement; $canonical written back as they are;" \
  "$checked given to the kernels, $held of them accepted"
