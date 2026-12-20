#!/usr/bin/env bash
#
# Merges pull requests labelled `ship` into main when every check on their head is green. The
# repository has no branch protection or merge queue, so this is ours. A pull request need not be
# up to date with main: CI runs again on the merge commit, and the Images workflow publishes it
# only when that run passes (scripts/check-merged-pr.sh).
#
# Each run takes every open, non-draft `ship` pull request, oldest first:
#   conflicts with main  -> label `conflict`, comment, drop `ship`
#   checks running       -> wait for the next run
#   a check failed       -> comment, drop `ship`
#   green                -> merge (squash; a merge commit with the label `merge-commit`)
# Green means every workflow run on the head passed and each job in REQUIRED_JOBS succeeded in
# REQUIRED_WORKFLOW: the rule check-merged-pr.sh applies to the result. Ship label
# (.github/workflows/ship-label.yaml) only wakes the train and checks nothing, so its runs do not
# count. Then every open pull request into main is checked for conflicts, so a conflict shows when
# main moves.
#
#   GH_TOKEN=<app token> REQUIRED_JOBS='["rust", …]' scripts/merge-train.sh [--dry-run]
#
# The token must be a GitHub App's: a merge made with the workflow's own GITHUB_TOKEN starts no
# workflow, so nothing would be published. Adapted from stubbi/cloud's scripts/merge-train.sh.

set -euo pipefail

REPO="${GITHUB_REPOSITORY:?set GITHUB_REPOSITORY}"
BASE="${BASE_BRANCH:-main}"
REQUIRED_WORKFLOW="${REQUIRED_WORKFLOW:-CI}"
# A run of it that was cancelled, failed in set-up or waits for approval says nothing of the head.
RELAY_WORKFLOW="Ship label"
: "${REQUIRED_JOBS:?set REQUIRED_JOBS to the JSON list of CI jobs that must succeed}"
jq -e 'type == "array" and length > 0' <<<"$REQUIRED_JOBS" >/dev/null || {
  echo "FAIL: REQUIRED_JOBS must be a JSON list of job names" >&2
  exit 2
}
dry_run=0
[[ "${1:-}" == "--dry-run" ]] && dry_run=1

run() {
  if ((dry_run)); then
    echo "dry-run: $*"
  else
    "$@"
  fi
}

comment() {
  run gh pr comment "$1" -R "$REPO" --body "$2" >/dev/null
}

# GitHub computes mergeability in the background; null means "not yet".
mergeable() {
  local state
  for _ in 1 2 3 4 5 6; do
    state="$(gh api "repos/$REPO/pulls/$1" --jq '.mergeable')"
    [[ "$state" != "null" ]] && {
      echo "$state"
      return
    }
    sleep "${MERGEABLE_WAIT:-5}"
  done
  echo unknown
}

# pending, green, or the names of the workflows that failed.
checks() {
  local head="$1" runs bad=() name status conclusion required_id jobs
  runs="$(bash "$(dirname "${BASH_SOURCE[0]}")/workflow-runs.sh" "$REPO" "$head" pull_request)" || return
  runs="$(jq --arg relay "$RELAY_WORKFLOW" '[.[] | select(.name != $relay)]' <<<"$runs")" || return
  jq -e --arg w "$REQUIRED_WORKFLOW" 'any(.[]; .name == $w)' <<<"$runs" >/dev/null || {
    echo pending
    return
  }
  while IFS=$'\t' read -r name status conclusion; do
    case "$status/$conclusion" in
    completed/success | completed/skipped | completed/neutral) ;;
    completed/*) bad+=("$name") ;;
    *)
      echo pending
      return
      ;;
    esac
  done < <(jq -r '.[] | [.name, .status, (.conclusion // "-")] | @tsv' <<<"$runs")
  if ((${#bad[@]})); then
    (
      IFS=,
      echo "${bad[*]}"
    )
    return
  fi
  # A CI run whose jobs were skipped tested nothing.
  required_id="$(jq -r --arg w "$REQUIRED_WORKFLOW" '.[] | select(.name == $w) | .id' <<<"$runs")"
  jobs="$(gh api --paginate "repos/$REPO/actions/runs/$required_id/jobs?per_page=100" --jq '.jobs[]' | jq -s '.')" ||
    return
  if jq -e --argjson required "$REQUIRED_JOBS" \
    '$required - [.[] | select(.conclusion == "success") | .name] | length == 0' <<<"$jobs" >/dev/null; then
    echo green
  else
    echo pending
  fi
}

step() {
  local pr="$1" number head labels state result method
  number="$(jq -r .number <<<"$pr")"
  head="$(jq -r .headRefOid <<<"$pr")"
  labels="$(jq -r '[.labels[].name] | join(" ")' <<<"$pr")"
  echo "#$number at ${head:0:7}"

  state="$(mergeable "$number")"
  if [[ "$state" == "false" ]]; then
    run gh pr edit "$number" -R "$REPO" --add-label conflict --remove-label ship >/dev/null
    comment "$number" "The merge train took this off: it conflicts with \`$BASE\`. Merge \`$BASE\` into the branch, resolve the conflicts, and label it \`ship\` again."
    return
  fi

  result="$(checks "$head")" || return
  case "$result" in
  pending) echo "#$number: checks are still running." ;;
  green)
    method=squash
    [[ " $labels " == *" merge-commit "* ]] && method=merge
    echo "#$number is green; merging ($method)."
    # sha makes GitHub refuse the merge when the head moved after the checks above.
    run gh api -X PUT "repos/$REPO/pulls/$number/merge" -f merge_method="$method" -f sha="$head" >/dev/null ||
      echo "#$number did not merge; the next run tries again."
    ;;
  *)
    run gh pr edit "$number" -R "$REPO" --remove-label ship >/dev/null
    comment "$number" "The merge train took this off: these checks failed on ${head:0:7}: $result. Fix them and label it \`ship\` again."
    ;;
  esac
}

scan() {
  local number labels state
  while IFS=$'\t' read -r number labels; do
    state="$(mergeable "$number")"
    if [[ "$state" == "false" && " $labels " != *" conflict "* ]]; then
      echo "#$number conflicts with $BASE."
      run gh pr edit "$number" -R "$REPO" --add-label conflict >/dev/null
      comment "$number" "This conflicts with \`$BASE\`. Merge \`$BASE\` into the branch and resolve it now, while it is small."
    elif [[ "$state" == "true" && " $labels " == *" conflict "* ]]; then
      run gh pr edit "$number" -R "$REPO" --remove-label conflict >/dev/null
    fi
  done < <(gh pr list -R "$REPO" --base "$BASE" --state open --json number,labels \
    --jq '.[] | [.number, ([.labels[].name] | join(" "))] | @tsv')
}

prs="$(gh pr list -R "$REPO" --base "$BASE" --label ship --state open \
  --json number,headRefOid,labels,createdAt,isDraft --jq 'sort_by(.createdAt) | .[] | select(.isDraft == false)')"
if [[ -z "$prs" ]]; then
  echo "No pull request is labelled ship."
fi
while IFS= read -r pr <&3; do
  if [[ -n "$pr" ]]; then step "$pr"; fi
done 3<<<"$prs"
scan
