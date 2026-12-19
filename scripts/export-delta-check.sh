#!/usr/bin/env bash
# Checks qed-export's delta export against QED's reader (docs/export-format.md), with qed-export
# and qed-verify on PATH and Lean v4.33.1 the toolchain `lean` runs. It builds the library name
# table of the toolchain's Init, then for a module of Init and for a small module of its own:
# writes the delta export and the whole export, and has `qed-verify delta-check` compare every
# declaration's closure and statement hashes between the two. Then it reads both delta exports
# as intake does, in an analysis child with the reader's limits (`qed-verify read-delta`), and
# reports the reader's time and peak memory; and, when DIR/limits holds one, a made-up export at
# every limit of the reader at once (the ignored test `a_reading_at_the_limits_stays_within_its_cpu`
# writes it). Run by .github/workflows/export-delta.yaml.
#
#   scripts/export-delta-check.sh DIR
set -euo pipefail
[[ $# == 1 ]] || { echo "usage: scripts/export-delta-check.sh DIR" >&2; exit 2; }
dir=$1
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$dir/lib"

qed-export --library Init >"$dir/library.ndjson"
echo "library stream: $(wc -l <"$dir/library.ndjson") lines, $(grep -c '^{"meta"' "$dir/library.ndjson") modules"
/usr/bin/time -v qed-verify name-table --image "leanprover/lean4:v4.33.1" --environment "toolchain-v4.33.1" \
  --out "$dir/init.table" <"$dir/library.ndjson" 2>"$dir/name-table.time"
grep -E "Elapsed|Maximum resident" "$dir/name-table.time"
head -c 600 "$dir/init.table"; echo

# A module of its own, compiled here, with the constructs the reader treats apart.
cp "$here/../crates/qed-verify/tests/fixtures/delta/Submission.lean" "$dir/lib/Submission.lean"
(cd "$dir/lib" && LEAN_PATH="$dir/lib" lean -o Submission.olean Submission.lean)

for module in Init.Data.List.Lemmas Submission; do
  LEAN_PATH="$dir/lib" qed-export --delta "$module" >"$dir/$module.delta.ndjson"
  LEAN_PATH="$dir/lib" qed-export "$module" >"$dir/$module.whole.ndjson"
  echo "$module: delta $(wc -c <"$dir/$module.delta.ndjson") bytes, $(grep -c '^{"extern"' "$dir/$module.delta.ndjson") extern lines; whole $(wc -c <"$dir/$module.whole.ndjson") bytes"
  head -1 "$dir/$module.delta.ndjson"
  if ! qed-verify delta-check --table "$dir/init.table" --delta "$dir/$module.delta.ndjson" \
    --whole "$dir/$module.whole.ndjson"; then
    # Lean.Syntax, a nested inductive of Init.Prelude, as the library stream and the whole
    # export each have it.
    awk 'NR > 1 && /^\{"meta"/ { exit } { print }' "$dir/library.ndjson" >"$dir/prelude.ndjson"
    echo "Lean.Syntax in the library stream:"
    qed-verify export-block --export "$dir/prelude.ndjson" --name Lean.Syntax
    echo "Lean.Syntax in the whole export:"
    qed-verify export-block --export "$dir/$module.whole.ndjson" --name Lean.Syntax
    exit 1
  fi
done

# The reader, on the same real exports. A module of Init reads against a table of its imports
# alone, since the Init table already declares it; the module of its own is refused for its
# `partial def`. The step summary gets the reader's time and peak memory.
summary=${GITHUB_STEP_SUMMARY:-/dev/null}
echo "| export | delta bytes | outcome | wall | CPU | peak memory | nodes walked | statement bytes | entry bytes | reading bytes |" >>"$summary"
echo "|---|---|---|---|---|---|---|---|---|---|" >>"$summary"
read_delta() { # MODULE TABLE ENVIRONMENT [--expect CODE]
  local module=$1 table=$2 environment=$3
  shift 3
  if ! qed-verify read-delta --table "$table" --export "$dir/$module.delta.ndjson" \
    --environment "$environment" --canonical-out "$dir/$module.canonical.ndjson" \
    --entries-out "$dir/$module.entries.ndjson" "$@" >"$dir/$module.reading.txt"; then
    head -c 4000 "$dir/$module.reading.txt"
    tail -3 "$dir/$module.reading.txt"
    return 1
  fi
  local last outcome field
  last=$(tail -1 "$dir/$module.reading.txt")
  outcome=$(grep -m1 '"outcome"' "$dir/$module.reading.txt" | tr -d ' ",' | cut -d: -f2)
  grep -m1 '"code"' "$dir/$module.reading.txt" || true
  echo "$module: $outcome; $last"
  field() { grep -m1 "^  \"$1\"" "$dir/$module.reading.txt" | tr -dc '0-9' || true; }
  # "read in W ms wall, C ms CPU, peak memory M KiB (in a child)"
  read -r -a f <<<"$last"
  echo "| $module | $(wc -c <"$dir/$module.delta.ndjson") | $outcome | ${f[2]} ms | ${f[5]} ms | $((f[10] / 1024)) MiB | $(field walked) | $(field statement_bytes) | $(field entry_bytes) | $(($(wc -c <"$dir/$module.reading.txt"))) |" >>"$summary"
}
imports=$(head -1 "$dir/Init.Data.List.Lemmas.delta.ndjson" | jq -r '.meta.qed.imports[] | join(".")')
# shellcheck disable=SC2086 # one argument per import
qed-export --library $imports >"$dir/lemmas-imports.ndjson"
qed-verify name-table --image "leanprover/lean4:v4.33.1" --environment "toolchain-v4.33.1" \
  --out "$dir/lemmas-imports.table" <"$dir/lemmas-imports.ndjson"
read_delta Init.Data.List.Lemmas "$dir/lemmas-imports.table" toolchain-v4.33.1
head -c 400 "$dir/Init.Data.List.Lemmas.canonical.ndjson"; echo
read_delta Submission "$dir/init.table" toolchain-v4.33.1 --expect unsafe_or_partial
if [[ -f "$dir/limits/export.ndjson" ]]; then
  cp "$dir/limits/export.ndjson" "$dir/AtTheLimits.delta.ndjson"
  read_delta AtTheLimits "$dir/limits/table" "$(cat "$dir/limits/environment")"
fi
