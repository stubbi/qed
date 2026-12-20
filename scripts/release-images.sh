#!/usr/bin/env bash
#
# Chooses the images a release of <commit> publishes and writes images=<names> to $GITHUB_OUTPUT,
# in the order of IMAGES. Every image is published, except one with inputs of its own
# (<NAME>_PATHS: WORKER_PATHS for worker, VERIFY_PATHS for verify) none of which changed since the
# newest successful release that DEPLOY_WORKFLOW recorded in DEPLOY_ENVIRONMENT
# (scripts/last-deploy.sh). Every attestation names the verify image's digest, and a new worker pin
# stops the runs under way, so a release that changes only the site must make neither
# (docs/decisions/0007-verify-image-runtime.md, docs/deployment.md "Worker inputs"). A run started
# by hand, or run again, publishes the worker whatever changed, as before; the verifier follows its
# inputs either way. stubbi/cloud's hand-off makes the final choice against what it has pinned: it
# keeps a pinned worker or verifier whose inputs did not change since that pin's commit, even when
# a release publishes one, and refuses a release that leaves one out whose inputs did change.
#
# When no release succeeded yet, the recorded commit is not an ancestor of <commit> here, or the
# records cannot be read, every image is published: an image released again needlessly is better
# than one left out.
#
#   GH_TOKEN=<token> scripts/release-images.sh <full commit>
#
# Needs a checkout with main's history up to the commit, gh and jq. The token needs read access to
# deployments and actions.

set -euo pipefail

# shellcheck source=scripts/paths.sh
source "$(dirname "${BASH_SOURCE[0]}")/paths.sh"

usage() {
  echo "FAIL: $*" >&2
  echo "usage: GH_TOKEN=<token> scripts/release-images.sh <full commit>; see the top of the script." >&2
  exit 2
}

[[ $# -eq 1 && "$1" =~ ^[0-9a-f]{40}$ ]] || usage "pass one full commit"
SHA="$1"
for name in IMAGES DEPLOY_WORKFLOW DEPLOY_ENVIRONMENT; do
  [[ -n "${!name:-}" ]] || usage "set $name"
done

since=""
if last="$(bash "$(dirname "${BASH_SOURCE[0]}")/last-deploy.sh" "$DEPLOY_ENVIRONMENT" "$DEPLOY_WORKFLOW" success)"; then
  read -r _ since _ <<<"$last"
  [[ -n "$since" ]] || echo "No successful release is recorded in $DEPLOY_ENVIRONMENT; publishing every image."
else
  echo "Unable to read the records of $DEPLOY_ENVIRONMENT; publishing every image."
fi
if [[ -n "$since" ]] && ! { git cat-file -e "$since^{commit}" 2>/dev/null &&
  git merge-base --is-ancestor "$since" "$SHA" 2>/dev/null; }; then
  echo "The last successful release, ${since:0:7}, is not an ancestor of ${SHA:0:7} here; publishing every image."
  since=""
fi

routine=0
if [[ "${GITHUB_EVENT_NAME:-}" != workflow_dispatch && "${GITHUB_RUN_ATTEMPT:-1}" == 1 ]]; then routine=1; fi

# Manual requests retain the explicit rebuild behaviour. Routine web releases need only web.
if [[ -n "$since" ]] && ((routine)); then
  scope="$(python3 "$(dirname "${BASH_SOURCE[0]}")/web-change.py" "$since" "$SHA")"
  known=1
  for name in $IMAGES; do case "$name" in web | worker | verify) ;; *) known=0 ;; esac; done
  if ((known)) && [[ "$scope" == web || "$scope" == docs ]]; then
    chosen=""
    if [[ "$scope" == web && " $IMAGES " == *" web "* ]]; then chosen=web; fi
    echo "Publishing: $chosen (input scope=$scope since ${since:0:7})"
    [[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || echo "Images of this release: $chosen." >>"$GITHUB_STEP_SUMMARY"
    [[ -z "${GITHUB_OUTPUT:-}" ]] || echo "images=$chosen" >>"$GITHUB_OUTPUT"
    exit 0
  fi
fi

chosen=()
for name in $IMAGES; do
  [[ "$name" =~ ^[a-z]+$ ]] || usage "'$name' in IMAGES is not an image name"
  inputs="${name^^}_PATHS"
  if [[ "$name" == worker ]] && ! ((routine)); then
    echo "worker: a run started by hand or run again publishes it."
    chosen+=("$name")
    continue
  fi
  if [[ -n "$since" && -n "${!inputs:-}" ]]; then
    status=0
    paths_changed "${!inputs}" "$since" "$SHA" || status=$?
    if ((status == 1)); then
      echo "$name: nothing in $inputs changed since ${since:0:7}, the last successful release; not published."
      continue
    fi
    ((status == 0)) || echo "$name: unable to compare ${since:0:7} with ${SHA:0:7}; publishing it."
  fi
  chosen+=("$name")
done

echo "Publishing: ${chosen[*]}"
[[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || echo "Images of this release: ${chosen[*]}." >>"$GITHUB_STEP_SUMMARY"
[[ -z "${GITHUB_OUTPUT:-}" ]] || echo "images=${chosen[*]}" >>"$GITHUB_OUTPUT"
