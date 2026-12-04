#!/usr/bin/env bash
#
# Reads the records that scripts/record-deploy.sh writes.
#
#   scripts/last-deploy.sh <environment> <workflow file> [success]
#     prints "<success|failure> <commit> <recorded at>" for the newest finished record, or nothing
#     when there is none. With `success`, the newest successful one.
#
# A record counts only when its status links a run of <workflow file> on main and was written
# while that run existed. Records are not authenticated: anyone who can write deployments can
# forge one. A forged record can make the gate skip a release or make the production check wait
# for the wrong commit; it can never publish a tree CI did not test, because the gate judges the
# tip of main on its own. A record whose run GitHub no longer keeps is skipped. Any other API error
# fails. Taken from stubbi/cloud's scripts/last-deploy.sh.

set -euo pipefail

environment="$1"
workflow="$2"
only="${3:-}"
REPO="${GITHUB_REPOSITORY:-$(gh repo view --json nameWithOwner --jq .nameWithOwner)}"
BASE="${BASE_BRANCH:-main}"
errors="$(mktemp)"
trap 'rm -f "$errors"' EXIT

deployments="$(gh api "repos/$REPO/deployments?environment=$environment&per_page=30" \
  --jq '.[] | [.id, .sha] | @tsv')"
while IFS=$'\t' read -r id sha; do
  [[ -n "$id" ]] || continue
  status="$(gh api "repos/$REPO/deployments/$id/statuses?per_page=1" \
    --jq '.[0] | [.state // "", .log_url // "", .created_at // ""] | @tsv')"
  IFS=$'\t' read -r state log_url written <<<"$status"
  [[ "$state" == success || "$state" == failure || "$state" == error ]] || continue
  [[ -z "$only" || "$state" == "$only" ]] || continue
  run="${log_url##*/actions/runs/}"
  run="${run%%/*}"
  [[ "$run" =~ ^[0-9]+$ ]] || continue
  if ! writer="$(gh api "repos/$REPO/actions/runs/$run" \
    --jq '[.head_branch, .path, .created_at, .updated_at] | @tsv' 2>"$errors")"; then
    grep -q 'HTTP 404' "$errors" && continue
    cat "$errors" >&2
    exit 1
  fi
  IFS=$'\t' read -r branch path created updated <<<"$writer"
  if [[ "$branch $path" != "$BASE .github/workflows/$workflow" ||
    "$written" < "$created" || "$written" > "$updated" ]]; then
    echo "Ignoring record $id of $environment: not written by $workflow on $BASE." >&2
    continue
  fi
  echo "$state $sha $written"
  exit 0
done <<<"$deployments"
