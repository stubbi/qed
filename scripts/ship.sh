#!/usr/bin/env bash
#
# Ships a branch the only way changes reach main: it pushes the branch, opens its pull request
# into main or takes the open one, labels it `ship`, and waits until the merge train merged it.
# From there the Images workflow publishes the merge and stubbi/cloud deploys it
# (docs/deployment.md).
#
#   scripts/ship.sh <branch> [--title <text>] [--body-file <file>] [--merge-commit] [--no-wait] [--dry-run]
#
#   --title, --body-file  for a new pull request; the default is gh's --fill (the commits)
#   --merge-commit        keep the branch's commits instead of squashing them
#   --no-wait             stop once the pull request carries `ship`
#   --dry-run             print the commands that change something and run none
#
# A draft is refused: mark it ready first (gh pr ready <number>). So is a pull request that
# conflicts with main: GitHub runs no pull_request workflow while it does, so neither CI nor the
# Ship label workflow would start, and nothing would wake the merge train. When a check fails, the
# train takes the label off and comments; this script then stops with that comment. Needs git, jq
# and gh signed in.

set -euo pipefail

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

branch="${1:-}"
[[ -n "$branch" && "$branch" != -* ]] ||
  fail "usage: scripts/ship.sh <branch> [--title <text>] [--body-file <file>] [--merge-commit] [--no-wait] [--dry-run]"
shift
title=""
body_file=""
labels=(ship)
wait_for_merge=1
dry_run=0
while (($#)); do
  case "$1" in
  --title)
    title="${2:?--title needs a text}"
    shift 2
    ;;
  --body-file)
    body_file="${2:?--body-file needs a file}"
    shift 2
    ;;
  --merge-commit)
    labels+=(merge-commit)
    shift
    ;;
  --no-wait)
    wait_for_merge=0
    shift
    ;;
  --dry-run)
    dry_run=1
    shift
    ;;
  *) fail "unknown option $1" ;;
  esac
done

run() {
  echo "+ $*"
  ((dry_run)) || "$@"
}

for tool in gh git jq; do command -v "$tool" >/dev/null || fail "$tool is not installed"; done
gh auth status >/dev/null 2>&1 || fail "gh is not signed in: run gh auth login"
[[ "$branch" != main ]] || fail "ship a branch, not main"
git rev-parse --verify --quiet "refs/heads/$branch" >/dev/null || fail "there is no local branch $branch"
[[ -z "$body_file" || -r "$body_file" ]] || fail "cannot read $body_file"
repo="$(gh repo view --json nameWithOwner --jq .nameWithOwner)"

# A plain push: when the remote branch has commits this one lacks, it fails and nothing is lost.
run git push origin "refs/heads/$branch:refs/heads/$branch"

pr="$(gh pr list -R "$repo" --head "$branch" --base main --state open --json number,isDraft,url --jq '.[0] // empty')"
if [[ -z "$pr" ]]; then
  create=(gh pr create -R "$repo" --base main --head "$branch")
  if [[ -n "$title" ]]; then create+=(--title "$title"); fi
  if [[ -n "$body_file" ]]; then create+=(--body-file "$body_file"); fi
  if [[ -z "$title" || -z "$body_file" ]]; then create+=(--fill); fi
  run "${create[@]}"
  ((dry_run)) && exit 0
  pr="$(gh pr list -R "$repo" --head "$branch" --base main --state open --json number,isDraft,url --jq '.[0]')"
fi
number="$(jq -r .number <<<"$pr")"
[[ "$(jq -r .isDraft <<<"$pr")" == false ]] ||
  fail "#$number is a draft; the merge train skips drafts. Mark it ready with: gh pr ready $number"

# GitHub computes mergeability in the background; null means "not yet".
mergeable=null
for _ in 1 2 3 4 5 6; do
  mergeable="$(gh api "repos/$repo/pulls/$number" --jq .mergeable)" || mergeable=null
  [[ "$mergeable" == null ]] || break
  sleep "${SHIP_MERGEABLE_WAIT:-5}"
done
[[ "$mergeable" != false ]] ||
  fail "#$number conflicts with main, and GitHub runs no pull_request workflow on it while it does, so the merge train would not start. Merge main into $branch, resolve the conflicts, and ship again."
[[ "$mergeable" == true ]] ||
  echo "GitHub has not said yet whether #$number conflicts with main; labelling it anyway." >&2

for label in "${labels[@]}"; do run gh pr edit "$number" -R "$repo" --add-label "$label"; done
echo "#$number carries ship: $(jq -r .url <<<"$pr")"
((wait_for_merge && !dry_run)) || exit 0

echo "Waiting for the merge train (it runs when the label's Ship label run or a check finishes, and every six hours)."
deadline=$((SECONDS + ${SHIP_WAIT_SECONDS:-7200}))
while ((SECONDS < deadline)); do
  view="$(gh pr view "$number" -R "$repo" --json state,mergeCommit,labels)"
  case "$(jq -r .state <<<"$view")" in
  MERGED)
    merge="$(jq -r .mergeCommit.oid <<<"$view")"
    echo "#$number merged as ${merge:0:7}."
    echo "Images: https://github.com/$repo/actions/workflows/images.yaml"
    echo "Production: https://github.com/$repo/actions/workflows/production-check.yaml"
    exit 0
    ;;
  CLOSED) fail "#$number was closed without a merge" ;;
  esac
  if ! jq -e '[.labels[].name] | index("ship")' <<<"$view" >/dev/null; then
    gh pr view "$number" -R "$repo" --json comments --jq '.comments[-1].body // empty' >&2
    fail "the merge train took #$number off; its comment is above"
  fi
  sleep 30
done
fail "#$number did not merge within ${SHIP_WAIT_SECONDS:-7200} seconds; see its checks and whether it conflicts with main"
