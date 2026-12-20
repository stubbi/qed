#!/usr/bin/env bash
#
# Reruns the failed jobs of a CI run on main once, waits for the run to end, and starts the Images
# workflow on main when the run passed and its commit is still the tip. The Images gate
# (scripts/check-merged-pr.sh) asks for this when CI on the commit failed only in GitHub's set-up
# of its jobs, before any step of their own ran, on the run's first attempt.
#
# A run that a workflow's GITHUB_TOKEN started may start no workflow_run in turn, so the end of the
# rerun might not start Images by itself. This script starts Images with workflow_dispatch, unless
# an Images run on the commit began after the rerun ended or is still queued or running: two runs
# would publish the commit twice, under two tags. Whoever starts Images, it publishes only what its
# gate accepts: a commit whose CI passed.
#
# A rerun joins CI's concurrency group on main, which cancels CI on a newer commit there. So it
# reads the tip of main again just before it asks for the rerun, and asks for none when main moved.
#
#   GH_TOKEN=<token with actions: write> scripts/rerun-ci.sh <CI run id> <commit>
#
# RERUN_WAIT_SECONDS bounds the wait: 11100 by default, as the slowest CI job may take 180 minutes
# and `tested` 5 more. RERUN_POLL_SECONDS (60) is the interval between reads, and
# RERUN_GRACE_SECONDS (60) is how long a workflow_run of Images may take to appear.

set -euo pipefail

usage() {
  echo "FAIL: $*" >&2
  echo "usage: GH_TOKEN=<token> scripts/rerun-ci.sh <CI run id> <full commit>" >&2
  exit 2
}

[[ $# -eq 2 && "$1" =~ ^[1-9][0-9]*$ && "$2" =~ ^[0-9a-f]{40}$ ]] || usage "pass a run id and one full commit"
id="$1"
SHA="$2"
REPO="${GITHUB_REPOSITORY:?set GITHUB_REPOSITORY}"
BASE="${BASE_BRANCH:-main}"
RELEASE_WORKFLOW="${RELEASE_WORKFLOW:-images.yaml}"
wait="${RERUN_WAIT_SECONDS:-11100}"
poll="${RERUN_POLL_SECONDS:-60}"
grace="${RERUN_GRACE_SECONDS:-60}"
start_images="gh workflow run $RELEASE_WORKFLOW --ref $BASE -R $REPO"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

say() {
  echo "$*"
  [[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || echo "$*" >>"$GITHUB_STEP_SUMMARY"
}

field() {
  jq -r "$1" <<<"$run"
}

run="$(gh api "repos/$REPO/actions/runs/$id")" || fail "unable to read CI run $id"
url="$(field .html_url)"
jq -e --arg sha "$SHA" --arg base "$BASE" '.head_sha == $sha and .event == "push" and .head_branch == $base and
  (.path | test("^\\.github/workflows/ci\\.yaml(@.*)?$"))' <<<"$run" >/dev/null ||
  fail "$url is not CI on the push of ${SHA:0:7} to $BASE"

# Once: only a first attempt that failed is rerun here.
if [[ "$(field .run_attempt)" == 1 ]]; then
  [[ "$(field .status)/$(field .conclusion)" == completed/failure ]] ||
    fail "$url is $(field .status) with $(field .conclusion) on its first attempt; there is nothing to rerun"
  tip="$(gh api "repos/$REPO/branches/$BASE" --jq .commit.sha)" || fail "unable to read the tip of $BASE"
  if [[ "$tip" != "$SHA" ]]; then
    say "$BASE moved on to ${tip:0:7}, so CI on ${SHA:0:7} is not rerun: the rerun would cancel CI on ${tip:0:7}, which starts the next release."
    exit 0
  fi
  if gh api -X POST "repos/$REPO/actions/runs/$id/rerun-failed-jobs" >/dev/null; then
    say "The failed jobs of $url run once more."
  else
    run="$(gh api "repos/$REPO/actions/runs/$id")" || fail "unable to read CI run $id"
    [[ "$(field .run_attempt)" -gt 1 ]] || fail "unable to rerun the failed jobs of $url"
    say "The failed jobs of $url run again already."
  fi
else
  say "$url is at attempt $(field .run_attempt) already; it is not rerun again."
fi

deadline=$((SECONDS + wait))
while :; do
  if run="$(gh api "repos/$REPO/actions/runs/$id")" &&
    [[ "$(field .run_attempt)" -gt 1 && "$(field .status)" == completed ]]; then
    break
  fi
  ((SECONDS < deadline)) ||
    fail "$url has not finished its rerun after $((wait / 60)) minutes. Once it passes, start Images: $start_images"
  sleep "$poll"
done
attempt="$(field .run_attempt)"
conclusion="$(field .conclusion)"
ended="$(field .updated_at)"

tip="$(gh api "repos/$REPO/branches/$BASE" --jq .commit.sha)" || fail "unable to read the tip of $BASE"
if [[ "$tip" != "$SHA" ]]; then
  say "$BASE moved on to ${tip:0:7} while CI on ${SHA:0:7} ran again; it ended with $conclusion on attempt $attempt. CI on ${tip:0:7} starts the next release."
  exit 0
fi
[[ "$conclusion" == success ]] ||
  fail "CI on ${SHA:0:7} ended with $conclusion on attempt $attempt as well: $url. Nothing is published. The run says why; if it failed in set-up again, rerun its failed jobs once the runner or the registry works again: gh run rerun $id --failed -R $REPO"

sleep "$grace"
# Another Images run on the commit that began after the rerun ended, or that is still queued or
# running, publishes it. The run's updated_at may be later than the start of the Images run its end
# triggered, so a run that has not finished counts whenever it began.
images="$(gh api --paginate "repos/$REPO/actions/runs?head_sha=$SHA&per_page=100" --jq \
  "[.workflow_runs[] | select((.path | startswith(\".github/workflows/$RELEASE_WORKFLOW\"))
    and (.event == \"workflow_run\" or .event == \"workflow_dispatch\")
    and (.created_at >= \"$ended\" or .status != \"completed\") and .id != ${GITHUB_RUN_ID:-0}) | .html_url][0] // empty")" ||
  fail "unable to read the runs of ${SHA:0:7}. Start Images: $start_images"
if [[ -n "$images" ]]; then
  say "CI passed on ${SHA:0:7} on attempt $attempt: $url. ${images%%$'\n'*} publishes it."
  exit 0
fi
gh api -X POST "repos/$REPO/actions/workflows/$RELEASE_WORKFLOW/dispatches" -f ref="$BASE" >/dev/null ||
  fail "CI passed on ${SHA:0:7} on attempt $attempt, and Images did not start: $start_images"
say "CI passed on ${SHA:0:7} on attempt $attempt: $url. Started $RELEASE_WORKFLOW on $BASE to publish it."
