#!/usr/bin/env bash
# Measures the registry's search on MathlibQR, on a statement set and on premise retrieval
# (docs/research/search-evaluation.md, docs/research/premise-retrieval.md). Fetches the pinned
# corpus and benchmark, checks their SHA-256, loads the corpus into the empty database
# DATABASE_URL names and writes report.md, records.jsonl and premises.jsonl to OUT_DIR.
#
#   DATABASE_URL=postgres://qed:qed@localhost:5432/qed scripts/search-eval.sh OUT_DIR [ARGS...]
#
# Further ARGS go to qed-search-eval. Needs curl, tar, zstd and sha256sum. OUT_DIR/data keeps the
# downloads, so a second run fetches nothing.
set -euo pipefail

out=${1:?usage: scripts/search-eval.sh OUT_DIR [ARGS...]}
shift

# The Lean declarations of Lean v4.36.0 with Mathlib 54500a67 and the libraries beside it, as one
# public search index exported them, MIT or Apache-2.0 (its NOTICE is kept beside the report).
corpus_url=https://github.com/aqora-io/pisa/releases/download/index-v4.36.0-54500a67/corpus.tar.zst
corpus_sha256=5dba98f17b19843826f58e9a07a04911118cec73a762a07a8e9d07345e8e19dc
# MathlibQR: 946 questions about 200 Mathlib declarations, Apache-2.0. The same digest is in
# crates/qed-search-eval/src/sets.rs, which refuses any other file.
qr_url=https://raw.githubusercontent.com/frenzymath/LeanSearch-v2/94f4888cbaf9f4322535755f86cbac690ec18080/benchmark/MathlibQR.json
qr_sha256=0ce093ebb9da90c046d10b4e50a901edd8237a5aef357df1a3e08f5f5c1a1294

data="$out/data"
mkdir -p "$data"

# fetch URL SHA256 FILE: downloads URL to FILE unless FILE already has SHA256, then checks it.
fetch() {
  if [[ -f "$3" ]] && echo "$2  $3" | sha256sum --check --quiet - 2>/dev/null; then
    return
  fi
  curl --fail --silent --show-error --location --retry 3 --output "$3.part" "$1"
  mv "$3.part" "$3"
  echo "$2  $3" | sha256sum --check --quiet -
}

fetch "$corpus_url" "$corpus_sha256" "$data/corpus.tar.zst"
fetch "$qr_url" "$qr_sha256" "$data/MathlibQR.json"
tar --zstd --extract --file "$data/corpus.tar.zst" --directory "$data" \
  --no-same-owner --no-same-permissions corpus/decls.ndjson.zst NOTICE
cp "$data/NOTICE" "$out/NOTICE"

zstd --decompress --stdout --quiet "$data/corpus/decls.ndjson.zst" |
  cargo run --release --locked -p qed-search-eval -- \
    --corpus - \
    --mathlib-qr "$data/MathlibQR.json" \
    --report "$out/report.md" \
    --records "$out/records.jsonl" \
    --premise-records "$out/premises.jsonl" \
    --commit "$(git rev-parse HEAD)" \
    "$@"
