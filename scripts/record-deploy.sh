#!/usr/bin/env bash
#
# Records the outcome of a release as a GitHub deployment of <commit> to DEPLOY_ENVIRONMENT with
# the status success or failure. The Images workflow records every release it handed to
# stubbi/cloud in `image-handoff`; check-merged-pr.sh reads the newest record to tell whether the
# tip of main still needs publishing, and check-production.sh reads it to tell how long production
# has had to catch up. The environment exists only for these records: no job runs in it, so it has
# no secrets and no protection rules.
#
#   GH_TOKEN=<token> DEPLOY_ENVIRONMENT=<name> scripts/record-deploy.sh <commit> success|failure
#
# The token needs write access to deployments. Taken from stubbi/cloud's scripts/record-deploy.sh.

set -euo pipefail

sha="$1"
state="$2"
[[ "$sha" =~ ^[0-9a-f]{40}$ && ("$state" == success || "$state" == failure) ]] || {
  echo "usage: scripts/record-deploy.sh <full commit> success|failure" >&2
  exit 2
}
REPO="${GITHUB_REPOSITORY:-$(gh repo view --json nameWithOwner --jq .nameWithOwner)}"
log_url="${GITHUB_SERVER_URL:-https://github.com}/$REPO/actions/runs/${GITHUB_RUN_ID:-0}"

# required_contexts is empty: the gate decided already, and a failed check on the commit must not
# stop the record.
id="$(jq -n --arg ref "$sha" --arg environment "$DEPLOY_ENVIRONMENT" \
  '{ref: $ref, environment: $environment, auto_merge: false, required_contexts: [],
    production_environment: false, description: "Recorded by scripts/record-deploy.sh"}' |
  gh api "repos/$REPO/deployments" --method POST --input - --jq .id)"
gh api "repos/$REPO/deployments/$id/statuses" --method POST \
  -f state="$state" -f log_url="$log_url" --jq .state >/dev/null
echo "Recorded the release of ${sha:0:7} to $DEPLOY_ENVIRONMENT as $state."
