#!/usr/bin/env bash
# The existing verifier image job already builds the exact pull request merge tree.
# Only a change to the replay implementation or its performance inputs needs the
# additional library pulls and qualification.
set -euo pipefail
[[ $# == 2 ]] || exit 2
changed="$(git diff --name-only "$1" "$2" -- \
  scripts/bench/kernel-replay/ \
  scripts/bench/gvisor-imports/hosted-runtime.sh \
  scripts/bench/gvisor-imports/fd_evidence.py \
  deploy/lean/replay/QedModules.lean \
  deploy/lean/replay/leanchecker.patch \
  deploy/lean/replay/lean4lean.patch)"
if [[ -n "$changed" ]]; then
  printf 'requested=true\n'
else
  printf 'requested=false\n'
fi
