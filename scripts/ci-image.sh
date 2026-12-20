#!/usr/bin/env bash
# Reuse an unchanged image check only when an ancestor passed the full main CI contract.
set -euo pipefail
[[ $# == 3 ]] || { echo 'usage: ci-image.sh <image> <head> <base>' >&2; exit 2; }
image="$1"; head="$2"; base="$3"
case "$image" in web | worker | verify) ;; *) echo "Unknown image: $image" >&2; exit 2 ;; esac
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo="${GITHUB_REPOSITORY:?set GITHUB_REPOSITORY}"
required='["rust", "pipeline", "wasm", "image (web)", "image (worker)", "image (verify)"]'
build=true
scope=full
if [[ "$base" =~ ^[0-9a-f]{40}$ && "$head" =~ ^[0-9a-f]{40}$ ]] &&
  git merge-base --is-ancestor "$base" "$head" 2>/dev/null &&
  runs="$(bash "$root/scripts/workflow-runs.sh" "$repo" "$base" push '' main .github/workflows/ci.yaml 2>/dev/null)" &&
  id="$(jq -er '.[] | select(.name == "CI" and .status == "completed" and .conclusion == "success") | .id' <<<"$runs")" &&
  jobs="$(gh api --paginate "repos/$repo/actions/runs/$id/jobs?per_page=100" --jq '.jobs[]' | jq -s '.')" &&
  jq -e --argjson required "$required" \
    '$required - [.[] | select(.conclusion == "success") | .name] | length == 0' <<<"$jobs" >/dev/null; then
  scope="$(python3 "$root/scripts/web-change.py" "$base" "$head")"
  if [[ "$scope" == docs || ("$scope" == web && "$image" != web) ]]; then build=false; fi
  # The verify image has inputs of its own (VERIFY_PATHS). When none changed, it is the image the
  # ancestor tested, and Images does not publish a new one either.
  if [[ "$build" == true && "$image" == verify && -n "${VERIFY_PATHS:-}" ]]; then
    # shellcheck source=scripts/paths.sh
    source "$root/scripts/paths.sh"
    status=0
    paths_changed "$VERIFY_PATHS" "$base" "$head" || status=$?
    if ((status == 1)); then build=false; scope="$scope, no verify input changed"; fi
  fi
fi
printf 'build=%s\n' "$build" >>"${GITHUB_OUTPUT:?set GITHUB_OUTPUT}"
echo "$image: build=$build, input scope=$scope, ancestor baseline=$base"
