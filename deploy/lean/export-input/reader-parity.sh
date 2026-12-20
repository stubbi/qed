#!/bin/sh
# The reader's writer against the module and the kernels (ADR 0056, decision 5). QED's reader reads
# the delta export of fixture modules (`qed-export --delta`, then `qed-verify read-delta`) and writes
# their canonical export and their registry entries (docs/export-format.md, "The canonical form" and
# "Units"). For each module:
# - the reader's canonical export must be, byte for byte, what qed-canonical-dump writes from the
#   compiled module with qed-leanchecker-export's writer;
# - the reader's entries, each a submission unit as the kernels read them, must be the dump's units
#   of one declaration each (`--split`), byte for byte;
# - each export input must accept both kernel inputs and write each back as it is (`--rewrite`).
# A slip in the reader's writer (one field written for another, such as an application's function
# for its argument) would have the reading record one term where the kernels check another; here it
# stops the image build.
#
#   sh deploy/lean/export-input/reader-parity.sh <qed-canonical-dump> <export input>...
#
# Run with the toolchain's `lean`, qed-export and qed-verify on PATH.
set -eu
dump=$1
shift
[ "$#" -ge 1 ] || { echo "usage: reader-parity.sh <qed-canonical-dump> <export input>..." >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
replay=$here/../replay
unset LEAN_PATH
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/run"
compile() { # <source root> <module>
  LEAN_PATH=$tmp/run lean -R "$1" -o "$tmp/run/$2.olean" "$1/$2.lean"
}
for m in QedC1 QedC2 QedC3 QedC4 QedC5 QedC6; do compile "$replay/fixtures" "$m"; done
for m in QedIndB QedTree QedForms; do compile "$here/fixtures" "$m"; done

fail() {
  printf 'reader-parity: %s: %s\n' "$m" "$1" >&2
  exit 1
}

environment=reader-parity
# Each module with the library its table is made of: its imports.
for case in "QedForms Init" "QedIndB Init" "QedTree Init" "QedC6 QedC5"; do
  m=${case%% *}
  library=${case#* }
  LEAN_PATH=$tmp/run qed-export --library "$library" > "$tmp/$m.library"
  qed-verify name-table --image leanprover/lean4:v4.33.1 --environment "$environment" \
    --out "$tmp/$m.table" < "$tmp/$m.library" > /dev/null
  LEAN_PATH=$tmp/run qed-export --delta "$m" > "$tmp/$m.delta"
  qed-verify read-delta --table "$tmp/$m.table" --export "$tmp/$m.delta" --environment "$environment" \
    --canonical-out "$tmp/$m.canonical" --entries-out "$tmp/$m.entries" > "$tmp/$m.reading" 2>&1 ||
    fail "the reader did not read it: $(head -c 2000 "$tmp/$m.reading")"

  LEAN_PATH=$tmp/run "$dump" "$m" --leave-out-unsafe-rec > "$tmp/$m.whole.input"
  tail -n +3 "$tmp/$m.whole.input" > "$tmp/$m.dumped"
  cmp -s "$tmp/$m.dumped" "$tmp/$m.canonical" ||
    fail "the reader's canonical export is not the module's: $(diff "$tmp/$m.dumped" "$tmp/$m.canonical" | head -n 6)"
  LEAN_PATH=$tmp/run "$dump" "$m" --leave-out-unsafe-rec --split > "$tmp/$m.split.input"
  LEAN_PATH=$tmp/run "$dump" "$m" --entries-from "$tmp/$m.entries" > "$tmp/$m.entries.input"
  cmp -s "$tmp/$m.split.input" "$tmp/$m.entries.input" ||
    fail "the reader's entries are not the module's declarations, one unit each: $(diff "$tmp/$m.split.input" "$tmp/$m.entries.input" | head -n 6)"

  for kernel in "$@"; do
    for input in whole entries; do
      out=$(LEAN_PATH=$tmp/run "$kernel" < "$tmp/$m.$input.input" 2>&1) ||
        fail "$kernel did not accept the reader's $input: $out"
      LEAN_PATH=$tmp/run "$kernel" --rewrite < "$tmp/$m.$input.input" > "$tmp/rewritten" ||
        fail "$kernel could not read the reader's $input"
      cmp -s "$tmp/$m.$input.input" "$tmp/rewritten" || fail "$kernel wrote the reader's $input back otherwise"
    done
  done
  echo "reader-parity: $m: $(grep -c . "$tmp/$m.entries") entries; the reader writes what the module holds and both kernels read"
done
