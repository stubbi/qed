#!/usr/bin/env bash
# Inside the pinned verifier image. The library and root list are read-only.
set -euo pipefail
export PATH=/opt/qed-export/v4.33.1/bin:/opt/lean/v4.33.1/bin:/usr/local/bin:/usr/bin:/bin
export HOME=/tmp LEAN_PATH=/input/lean LEAN_SYSROOT=/opt/lean/v4.33.1 LEAN_ABORT_ON_PANIC=1
environment=$1 image=$2 lean_commit=$3 expected=$4
[[ "$(lean --githash)" == "$lean_commit" ]] || { echo "unexpected Lean commit" >&2; exit 1; }
mapfile -t roots </input/modules
qed-export --library "${roots[@]}" |
  qed-verify name-table --environment "$environment" --image "$image" --out table
digest=$(sha256sum table | cut -d' ' -f1)
if [[ -n "$expected" && "$digest" != "$expected" ]]; then
  echo "table SHA-256 differs from the operator pin" >&2
  exit 1
fi

# As in scripts/export-delta-check.sh, compare a real delta with its whole export, then
# require the bounded analysis child to accept it with the explicit table hash.
cat >QedTableProbe.lean <<'LEAN'
import Mathlib.Data.Nat.Prime.Basic
theorem QedTableProbe.prime (n : Nat) (h : Nat.Prime n) : Nat.Prime n := h
LEAN
lean -o QedTableProbe.olean QedTableProbe.lean
export LEAN_PATH="/work:$LEAN_PATH"
qed-export --delta QedTableProbe >probe.delta
qed-export QedTableProbe >probe.whole
qed-verify delta-check --table table --delta probe.delta --whole probe.whole
qed-verify read-delta --table table --environment "$environment" --name-table-sha256 "$digest" \
  --export probe.delta --canonical-out canonical --entries-out entries >reading
