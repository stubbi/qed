#!/usr/bin/env bash
#
# Checks the public version and database health even before the first image hand-off.
# Compares production with main's latest release when a hand-off exists. It reads the newest release
# the Images workflow handed to stubbi/cloud (scripts/last-deploy.sh, environment image-handoff)
# and the commit that $SITE/api/v1/version reports. It passes when production runs that commit or
# a later one, and while the release is younger than LAG_MINUTES. It fails when production still
# runs an older commit LAG_MINUTES after the hand-off, or does not answer; GitHub then notifies
# the repository's watchers of the failed run.
#
#   GH_TOKEN=<token> QED_PRODUCTION=held|live scripts/check-production.sh
#
# While QED_PRODUCTION is `held` (stubbi/cloud has not activated QED) it reports what it finds and
# exits 0. Needs a checkout with main's history, curl, gh and jq; the token needs read access to
# deployments and actions.

set -euo pipefail

SITE="${SITE:-https://qedsquare.com}"
LAG_MINUTES="${LAG_MINUTES:-60}"
QED_PRODUCTION="${QED_PRODUCTION:-held}"
now="${NOW:-$(date -u +%s)}"
[[ "$QED_PRODUCTION" == held || "$QED_PRODUCTION" == live ]] || {
  echo "FAIL: QED_PRODUCTION is '$QED_PRODUCTION'; use held or live" >&2
  exit 2
}

say() {
  echo "$*"
  [[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || echo "$*" >>"$GITHUB_STEP_SUMMARY"
}

problem() {
  if [[ "$QED_PRODUCTION" == held ]]; then
    say "held: $* QED is held in stubbi/cloud, so this does not fail."
    exit 0
  fi
  say "FAIL: $*"
  exit 1
}

version="$(curl -fsS --max-time 10 --retry 2 "$SITE/api/v1/version" 2>/dev/null)" ||
  problem "$SITE/api/v1/version does not answer."
running="$(jq -r '.commit // empty' <<<"$version" 2>/dev/null || true)"
[[ "$running" =~ ^[0-9a-f]{40}$ ]] ||
  problem "$SITE/api/v1/version names no commit: $(head -c 200 <<<"$version")"

curl -fsS --max-time 10 --retry 2 "$SITE/healthz" >/dev/null 2>&1 ||
  problem "$SITE/healthz does not answer successfully. Check the web service and database."

last="$(bash "$(dirname "${BASH_SOURCE[0]}")/last-deploy.sh" image-handoff images.yaml success)" ||
  problem "Unable to read the releases recorded in image-handoff."
if [[ -z "$last" ]]; then
  say "ok: production runs ${running:0:7} and its database health check passes. The Images workflow has not handed off a release yet, so release freshness cannot be compared."
  exit 0
fi
read -r _ released written <<<"$last"
age=$(((now - $(date -u -d "$written" +%s)) / 60))

if [[ "$running" == "$released" ]]; then
  say "ok: production runs ${running:0:7}, main's latest release, handed off $age minutes ago."
  exit 0
fi
if git merge-base --is-ancestor "$released" "$running" 2>/dev/null; then
  say "ok: production runs ${running:0:7}, which is later than the last recorded release ${released:0:7}."
  exit 0
fi
if ((age < LAG_MINUTES)); then
  say "ok: production runs ${running:0:7}; ${released:0:7} was handed off $age minutes ago and has until $LAG_MINUTES minutes."
  exit 0
fi
problem "production runs ${running:0:7}, but main's latest release ${released:0:7} was handed off $age minutes ago (limit $LAG_MINUTES). Look at the hand-off pull request in stubbi/cloud, its CI, the merge train and the Deploy workflow (docs/deployment.md)."
