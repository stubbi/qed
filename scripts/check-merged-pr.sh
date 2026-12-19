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
#    REQUIRED_WORKFLOW. A CI run whose jobs were skipped tested nothing. Ship label
#    (.github/workflows/ship-label.yaml) only wakes the merge train and checks nothing; its runs
#    do not count.
# 4. REQUIRED_WORKFLOW passed on the commit's exact tree. Pull request CI checks out GitHub's
#    synthetic merge of the head onto main, and its job `tested <tree>` names that merge's tree
#    once every other job passed. When it names this commit's tree, main did not move between that
#    run and the merge, and the commit is published at once. Otherwise REQUIRED_WORKFLOW must pass
#    on the exact main commit after the merge; the completed push CI run starts Images.
#
# Otherwise it writes publish=false with the reason in the step summary, or fails when the commit
# must not reach production at all. It judges only the commit it is given. The Images workflow
# gives it github.sha, which its OIDC token, and so its signing certificate, names. The script
# never switches to a newer tip, so an image, its tag and its signature always name one commit.
# Each image's publish job runs it a second time inside its concurrency group, where an earlier
# run may have published the tip already or main may have moved on.
#
# CI on the commit that failed only in GitHub's set-up of its jobs tested nothing: a runner, an
# action or a service container image could not be had, and no step of a job's own failed. The
# gate says so instead of blaming main (setup_failures). With RERUN_SETUP_FAILURES=true and on the
# run's first attempt, it writes publish=false and rerun=<run id>, and the Images workflow reruns
# the failed jobs once (scripts/rerun-ci.sh). Otherwise it fails and names the rerun command.
# Either way the commit is published only after CI passed on it.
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

# shellcheck source=scripts/paths.sh
source "$(dirname "${BASH_SOURCE[0]}")/paths.sh"

# Whether a file that differs between two commits matches DEPLOY_PATHS.
changes_deploy_paths() {
  local status=0
  paths_changed "$DEPLOY_PATHS" "$1" "$2" || status=$?
  ((status != 2)) || fail "unable to compare ${1:0:7} with ${2:0:7} in this checkout"
  return "$status"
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
# A Ship label run that was cancelled, failed in set-up or waits for approval says nothing of the head.
runs="$(jq '[.[] | select(.name != "Ship label")]' <<<"$runs")" || fail "unable to read the workflow runs for #$number"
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

# GitHub runs "Set up job" (a runner, the actions) and "Initialize containers" (the service
# container images) before any step of the job's own. A job that failed in them, or that never got
# a step, failed before the commit was tested. Prints each failed job and where it failed, and
# succeeds, when every job of the run's latest attempt that did not pass failed that way. A job
# with a failed step of its own, or one that was cancelled or timed out, is a failure of the
# commit, and this fails.
setup_failures() {
  local jobs
  jobs="$(gh api --paginate "repos/$REPO/actions/runs/$1/jobs?per_page=100" --jq '.jobs[]' | jq -s '.')" ||
    return 1
  jq -er '
    def setup: IN("Set up job", "Initialize containers");
    def failed_steps: [(.steps // [])[] | select(.conclusion == "failure") | .name];
    def in_setup: .conclusion == "failure" and
      (((.steps // []) | length) == 0 or (failed_steps | length > 0 and all(.[]; setup)));
    [.[] | select(.conclusion | IN("success", "skipped", "neutral") | not)] as $failed
    | if ($failed | length) > 0 and all($failed[]; in_setup) then
        $failed | map("\(.name) (\(failed_steps | first // "before its first step"))") | join(", ")
      else empty end' <<<"$jobs"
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

# 4. CI on this exact tree. Pull request CI names the tree it tested once every job passed.
tree="$(git rev-parse "$SHA^{tree}")" || fail "unable to read the tree of ${SHA:0:7} in this checkout"
if gh api --paginate "repos/$REPO/actions/runs/$required_id/jobs?per_page=100" --jq '.jobs[]' |
  jq -se --arg name "tested $tree" 'any(.[]; .name == $name and .conclusion == "success")' >/dev/null; then
  echo "ok: $REQUIRED_WORKFLOW on #$number tested tree ${tree:0:7}, the tree of ${SHA:0:7}."
  publish true
fi
echo "$REQUIRED_WORKFLOW on #$number did not test tree ${tree:0:7}: main moved before the merge."

# Otherwise CI on the release SHA. The push event leaves publication to the run triggered when CI
# finishes, so both events do not race to build the same release.
[[ "$EVENT" != push ]] || ((manual)) ||
  skip "Waiting for $REQUIRED_WORKFLOW on ${SHA:0:7}; its completion starts this workflow again."

push_runs="$(bash "$(dirname "${BASH_SOURCE[0]}")/workflow-runs.sh" \
  "$REPO" "$SHA" push "" "$BASE" ".github/workflows/ci.yaml")" ||
  fail "unable to read complete push CI history for ${SHA:0:7} on $BASE"
run="$(jq -rc --arg w "$REQUIRED_WORKFLOW" '.[] | select(.name == $w)' <<<"$push_runs")"
[[ -n "$run" && "$(jq -r .status <<<"$run")" == completed ]] ||
  skip "$REQUIRED_WORKFLOW on ${SHA:0:7} has not finished."

conclusion="$(jq -r .conclusion <<<"$run")"
url="$(jq -r .html_url <<<"$run")"
if [[ "$conclusion" == cancelled &&
  "$(gh api "repos/$REPO/branches/$BASE" --jq .commit.sha)" != "$SHA" ]]; then
  skip "$REQUIRED_WORKFLOW on ${SHA:0:7} was cancelled for a newer commit on $BASE, which is published instead."
fi
id="$(jq -r .id <<<"$run")"
if [[ "$conclusion" == failure ]] && where="$(setup_failures "$id")"; then
  attempt="$(jq -r '.run_attempt // 1' <<<"$run")"
  what="$REQUIRED_WORKFLOW on ${SHA:0:7} failed in GitHub's set-up of $where, before any step of its own ran: a runner, an action or a service container image could not be had. That is infrastructure. No test of ${SHA:0:7} ran, and none failed"
  rerun="gh run rerun $id --failed -R $REPO"
  # The rerun job of the Images workflow takes a manual run's request over: it starts Images
  # again once the rerun passed.
  if [[ "$attempt" == 1 && "${RERUN_SETUP_FAILURES:-}" == true ]]; then
    [[ -z "${GITHUB_OUTPUT:-}" ]] || echo "rerun=$id" >>"$GITHUB_OUTPUT"
    echo "$what: $url"
    summary "$what. Its failed jobs run once more ($url), and ${SHA:0:7} is published when they pass."
    publish false
  fi
  [[ "$attempt" != 1 ]] ||
    fail "$what: $url. Rerun its failed jobs: \`$rerun\`. Once they pass, CI's completion starts Images again."
  fail "$what, again on attempt $attempt: $url. Rerun its failed jobs once the runner or the registry works again: \`$rerun\`. If they keep failing in set-up, check the job's service images and actions."
fi
[[ "$conclusion" == success ]] ||
  fail "$REQUIRED_WORKFLOW on ${SHA:0:7} ended with $conclusion: $url. Fix $BASE with a pull request; a revert is the fastest."
required_jobs_passed "$id" ||
  fail "$REQUIRED_WORKFLOW on ${SHA:0:7} has no successful $REQUIRED_JOBS jobs: $url."
echo "ok: $REQUIRED_WORKFLOW passed on ${SHA:0:7}: $url"
publish true
