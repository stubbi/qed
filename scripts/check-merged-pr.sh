#!/usr/bin/env bash
#
# Decides whether the Images workflow publishes a commit of main. It writes publish=true to
# $GITHUB_OUTPUT when all of these hold:
#
# 1. The commit is the tip of main. An older commit is skipped: CI runs on every push to main, and
#    its completion starts the Images workflow for the tip (workflow_run).
# 2. A path in DEPLOY_PATHS changed since the newest release that DEPLOY_WORKFLOW recorded in
#    DEPLOY_ENVIRONMENT (scripts/last-deploy.sh). When that release failed and nothing changed
#    since, it is not tried again on its own. No record means publish.
# 3. The commit is the merge of a pull request into main, and every workflow run on the pull
#    request's head before the merge passed, with each job in REQUIRED_JOBS successful in
#    REQUIRED_WORKFLOW. A CI run whose jobs were skipped tested nothing.
# 4. CI tested the commit's own tree: the pull request's head has the same tree (it was up to date
#    with main when it merged), or REQUIRED_WORKFLOW passed on the commit after the merge. On push,
#    a merge that was behind main waits; the completion of CI on it starts the workflow again.
#
# Otherwise it writes publish=false with the reason in the step summary, or fails when the commit
# must not reach production at all. It judges only the commit it is given. The Images workflow
# gives it github.sha, which its OIDC token, and so its signing certificate, names. The script
# never switches to a newer tip, so an image, its tag and its signature always name one commit.
# The publish job runs it a second time inside its concurrency group, where an earlier run may
# have published the tip already or main may have moved on.
#
# A manual run (workflow_dispatch) or a re-run attempt is a request: it publishes even when nothing
# changed or the last release failed, and it fails when it publishes nothing, so the request does
# not vanish. The repository has no branch protection; this script is what keeps a commit that CI
# did not test, or that did not come through a pull request, out of production.
#
#   GH_TOKEN=<token> scripts/check-merged-pr.sh <commit>
#
# Needs a checkout with main's history up to the commit, gh and jq. The token needs read access
# to contents, pull requests, actions and deployments. Adapted from stubbi/cloud's
# scripts/check-merged-pr.sh.

set -euo pipefail

usage() {
  echo "FAIL: $*" >&2
  echo "usage: GH_TOKEN=<token> scripts/check-merged-pr.sh <full commit>; see the top of the script." >&2
  exit 2
}

[[ $# -eq 1 && "$1" =~ ^[0-9a-f]{40}$ ]] || usage "pass one full commit"
SHA="$1"
BASE="${BASE_BRANCH:-main}"
REQUIRED_WORKFLOW="${REQUIRED_WORKFLOW:-CI}"
for name in REQUIRED_JOBS DEPLOY_PATHS DEPLOY_WORKFLOW DEPLOY_ENVIRONMENT GITHUB_REPOSITORY; do
  [[ -n "${!name:-}" ]] || usage "set $name"
done
jq -e 'type == "array" and length > 0 and all(.[]; type == "string" and length > 0)' \
  <<<"$REQUIRED_JOBS" >/dev/null 2>&1 || usage "REQUIRED_JOBS must be a JSON list of job names"
REPO="$GITHUB_REPOSITORY"
EVENT="${GITHUB_EVENT_NAME:-}"
manual=0
if [[ "${GITHUB_RUN_ATTEMPT:-1}" -gt 1 || "$EVENT" == workflow_dispatch ]]; then
  manual=1
fi

summary() {
  [[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || echo "$*" >>"$GITHUB_STEP_SUMMARY"
}

publish() {
  [[ -z "${GITHUB_OUTPUT:-}" ]] || echo "publish=$1" >>"$GITHUB_OUTPUT"
  exit 0
}

skip() {
  if ((manual)); then
    summary "This run was asked for and publishes nothing. $*"
    echo "FAIL: this run was asked for and publishes nothing. $*" >&2
    exit 1
  fi
  echo "skip: $*"
  summary "$*"
  publish false
}

fail() {
  echo "FAIL: $*" >&2
  echo "Changes reach $BASE only through a pull request whose checks passed (docs/deployment.md)." >&2
  exit 1
}

# A path filter of a workflow trigger as a regular expression: ** crosses directories, * and ?
# do not.
filter_regex() {
  local glob="$1" regex="" i=0 c
  while ((i < ${#glob})); do
    c="${glob:i:1}"
    if [[ "${glob:i:3}" == '**/' ]]; then
      regex+='(.*/)?'
      i=$((i + 3))
      continue
    fi
    if [[ "${glob:i:2}" == '**' ]]; then
      regex+='.*'
      i=$((i + 2))
      continue
    fi
    case "$c" in
    '*') regex+='[^/]*' ;;
    '?') regex+='[^/]' ;;
    '.' | '+' | '(' | ')' | '{' | '}' | '[' | ']' | '|' | '^' | '$' | \\) regex+="\\$c" ;;
    *) regex+="$c" ;;
    esac
    i=$((i + 1))
  done
  printf '^%s$' "$regex"
}

regexes=()
negated=()
while IFS= read -r pattern; do
  [[ -n "$pattern" ]] || continue
  regexes+=("$(filter_regex "${pattern#!}")")
  if [[ "$pattern" == '!'* ]]; then negated+=(1); else negated+=(0); fi
done <<<"$DEPLOY_PATHS"

# Whether a file that differs between two commits matches DEPLOY_PATHS. As in a workflow's paths
# filter, the last pattern that matches a file decides.
changes_deploy_paths() {
  local files file i matched
  # Without rename detection a file moved out of the paths counts as changed.
  files="$(git diff --no-renames --name-only "$1" "$2")" ||
    fail "unable to compare ${1:0:7} with ${2:0:7} in this checkout"
  while IFS= read -r file; do
    [[ -n "$file" ]] || continue
    matched=0
    for i in "${!regexes[@]}"; do
      if [[ "$file" =~ ${regexes[i]} ]]; then
        if ((negated[i])); then matched=0; else matched=1; fi
      fi
    done
    if ((matched)); then return 0; fi
  done <<<"$files"
  return 1
}

# Whether a deploy path differs between a recorded commit and SHA. A commit that is not an
# ancestor of SHA in this checkout counts as different.
differs_from() {
  git cat-file -e "$1^{commit}" 2>/dev/null &&
    git merge-base --is-ancestor "$1" "$SHA" 2>/dev/null &&
    ! changes_deploy_paths "$1" "$SHA" && return 1
  return 0
}

# 1. The tip of main.
tip="$(gh api "repos/$REPO/branches/$BASE" --jq .commit.sha)" || fail "unable to read the tip of $BASE"
if [[ "$SHA" != "$tip" ]]; then
  if ((manual)); then
    skip "${SHA:0:7} is no longer the tip of $BASE, which is ${tip:0:7}. Start the workflow again from the Actions tab."
  fi
  skip "${SHA:0:7} is not the tip of $BASE. The run for ${tip:0:7} publishes it."
fi

# 2. Something to publish.
if ((!manual)); then
  if last="$(bash "$(dirname "${BASH_SOURCE[0]}")/last-deploy.sh" "$DEPLOY_ENVIRONMENT" "$DEPLOY_WORKFLOW")"; then
    read -r state recorded _ <<<"$last"
    case "$state" in
    success)
      differs_from "$recorded" ||
        skip "${recorded:0:7} was handed off already, and ${SHA:0:7} changes nothing that $DEPLOY_WORKFLOW publishes."
      echo "${recorded:0:7} was handed off; ${SHA:0:7} changes what $DEPLOY_WORKFLOW publishes."
      ;;
    failure | error)
      differs_from "$recorded" ||
        skip "The release of ${recorded:0:7} failed, and ${SHA:0:7} changes nothing that $DEPLOY_WORKFLOW publishes. A commit that does, a manual run or a re-run tries again."
      echo "The release of ${recorded:0:7} failed; trying ${SHA:0:7}."
      ;;
    *) echo "No finished release is recorded in $DEPLOY_ENVIRONMENT." ;;
    esac
  else
    echo "Unable to read the records of $DEPLOY_ENVIRONMENT; judging ${SHA:0:7}."
  fi
fi

# 3. A pull request merged with every check green. GitHub links a merge commit to its pull
# request a few seconds after the push.
pr=""
attempts="${PR_LOOKUP_ATTEMPTS:-12}"
for ((attempt = 1; attempt <= attempts; attempt++)); do
  pr="$(gh api "repos/$REPO/commits/$SHA/pulls" --jq \
    "[.[] | select(.merged_at != null and .merge_commit_sha == \"$SHA\" and .base.ref == \"$BASE\")][0] // empty")"
  [[ -n "$pr" ]] && break
  ((attempt == attempts)) || sleep 5
done
[[ -n "$pr" ]] || fail "${SHA:0:7} is not the result of a pull request merged into $BASE."

number="$(jq -r .number <<<"$pr")"
head="$(jq -r .head.sha <<<"$pr")"
merged_at="$(jq -r .merged_at <<<"$pr")"
echo "${SHA:0:7} is the merge of #$number (head ${head:0:7}, merged $merged_at)."

# The newest run of each workflow on the tested head, ignoring runs that started after the merge.
runs="$(bash "$(dirname "${BASH_SOURCE[0]}")/workflow-runs.sh" "$REPO" "$head" pull_request "$merged_at")" ||
  fail "unable to read complete workflow runs for #$number"
jq -r '.[] | "\(.conclusion // .status)\t\(.name)\t\(.html_url)"' <<<"$runs"

jq -e --arg w "$REQUIRED_WORKFLOW" 'any(.[]; .name == $w)' <<<"$runs" >/dev/null ||
  fail "#$number merged without a '$REQUIRED_WORKFLOW' run on its head ${head:0:7}."

required_jobs_passed() {
  local jobs
  jobs="$(gh api --paginate "repos/$REPO/actions/runs/$1/jobs?per_page=100" --jq '.jobs[]' | jq -s '.')" ||
    return 1
  jq -e --argjson required "$REQUIRED_JOBS" \
    '$required - [.[] | select(.conclusion == "success") | .name] | length == 0' <<<"$jobs" >/dev/null
}

required_id="$(jq -r --arg w "$REQUIRED_WORKFLOW" '.[] | select(.name == $w) | .id' <<<"$runs")"
required_jobs_passed "$required_id" ||
  fail "#$number merged without successful $REQUIRED_JOBS jobs in $REQUIRED_WORKFLOW."

bad=()
while IFS=$'\t' read -r name status conclusion; do
  [[ "$status/$conclusion" == completed/success || "$status/$conclusion" == completed/skipped ||
    "$status/$conclusion" == completed/neutral ]] || bad+=("$name")
done < <(jq -r '.[] | [.name, .status, (.conclusion // "-")] | @tsv' <<<"$runs")
((${#bad[@]} == 0)) || fail "#$number merged before these checks passed: $(
  IFS=,
  echo "${bad[*]}"
)."
echo "ok: #$number merged with every check green."

# 4. The commit's own tree. Equal trees mean the pull request was up to date with main when it
# merged, so its checks tested this commit.
tree="$(gh api "repos/$REPO/git/commits/$SHA" --jq .tree.sha)"
tested_tree="$(gh api "repos/$REPO/git/commits/$head" --jq .tree.sha)"
if [[ "$tree" == "$tested_tree" ]]; then
  echo "ok: ${SHA:0:7} has the tree that #$number tested."
  publish true
fi

# Otherwise main moved after the pull request's checks ran, and the merge is a tree nobody tested
# yet. CI runs on every push to main; its completion starts the Images workflow again.
[[ "$EVENT" != push ]] ||
  skip "#$number was behind $BASE when it merged. Waiting for $REQUIRED_WORKFLOW on ${SHA:0:7}; its completion starts this workflow again."

run="$(gh api "repos/$REPO/actions/runs?head_sha=$SHA&event=push&per_page=100" --jq \
  "[.workflow_runs[] | select(.name == \"$REQUIRED_WORKFLOW\")] | max_by(.created_at) // empty")"
[[ -n "$run" && "$(jq -r .status <<<"$run")" == completed ]] ||
  skip "#$number was behind $BASE when it merged, and $REQUIRED_WORKFLOW on ${SHA:0:7} has not finished."

conclusion="$(jq -r .conclusion <<<"$run")"
url="$(jq -r .html_url <<<"$run")"
if [[ "$conclusion" == cancelled &&
  "$(gh api "repos/$REPO/branches/$BASE" --jq .commit.sha)" != "$SHA" ]]; then
  skip "$REQUIRED_WORKFLOW on ${SHA:0:7} was cancelled for a newer commit on $BASE, which is published instead."
fi
[[ "$conclusion" == success ]] ||
  fail "$REQUIRED_WORKFLOW on ${SHA:0:7} ended with $conclusion: $url. Fix $BASE with a pull request; a revert is the fastest."
required_jobs_passed "$(jq -r .id <<<"$run")" ||
  fail "$REQUIRED_WORKFLOW on ${SHA:0:7} has no successful $REQUIRED_JOBS jobs: $url."
echo "ok: $REQUIRED_WORKFLOW passed on ${SHA:0:7}: $url"
publish true
