#!/usr/bin/env bash
#
# Builds the image that deploy/<name>/Dockerfile defines, for linux/amd64, from the repository
# root at <commit>.
#
#   scripts/build-image.sh <name> <commit> <tag> load   into the local Docker as ghcr.io/stubbi/qed-<name>:<tag>
#   scripts/build-image.sh <name> <commit> <tag> push   to ghcr.io/stubbi/qed-<name>:<tag>; prints the digest
#   scripts/build-image.sh <name> <commit> <tag> cache  save web/worker build layers after main CI smoke tests
#
# CI builds every pull request with `load`, and the Images workflow publishes main with `push`.
# Both run this script, so CI tests the build that main publishes. <tag> is
# main-<UTC yyyymmddhhmmss>-<first 7 characters of commit>: the hand-off in stubbi/cloud orders
# releases by its time, and the production check reads the commit from it. The checkout must be
# <commit> with a clean tree, so the image is built from exactly the commit it names. Needs git, jq
# and docker buildx with a docker-container builder.

set -euo pipefail

fail() {
  echo "FAIL: $*" >&2
  exit 2
}

[[ $# -eq 4 ]] || fail "usage: scripts/build-image.sh <name> <commit> <tag> load|push|cache"
name="$1"
commit="$2"
tag="$3"
mode="$4"
[[ "$name" =~ ^[a-z]+$ && -f "deploy/$name/Dockerfile" ]] || fail "there is no deploy/$name/Dockerfile"
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "'$commit' is not a full commit"
[[ "$tag" =~ ^main-([0-9]{14})-([0-9a-f]{7})$ && "$commit" == "${BASH_REMATCH[2]}"* ]] ||
  fail "'$tag' is not main-<UTC yyyymmddhhmmss>-<first 7 characters of $commit>"
time="${BASH_REMATCH[1]}"
[[ "$mode" == load || "$mode" == push || "$mode" == cache ]] || fail "the last argument is load, push or cache, not '$mode'"
if [[ "$mode" == cache ]]; then
  [[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_REPOSITORY:-}" == stubbi/qed &&
    "${GITHUB_EVENT_NAME:-}" == push && "${GITHUB_REF:-}" == refs/heads/main &&
    ("$name" == web || "$name" == worker) ]] || fail 'cache exports require web/worker CI on a main push in stubbi/qed'
fi
[[ "$(git rev-parse HEAD)" == "$commit" ]] || fail "the checkout is at $(git rev-parse HEAD), not $commit"
[[ -z "$(git status --porcelain --untracked-files=all)" ]] || fail "the checkout has changes; build from a clean tree"

image="ghcr.io/stubbi/qed-$name"
# Docker includes SOURCE_DATE_EPOCH in WORKDIR's cache key. Keep cached runtime
# layers stable across commits; release identity remains in the binary and OCI labels.
epoch=0
if [[ "$name" != web && "$name" != worker ]]; then
  epoch="$(git show -s --format=%ct "$commit")"
fi
metadata="$(mktemp)"
trap 'rm -f "$metadata"' EXIT
args=(
  buildx build
  --progress plain
  --file "deploy/$name/Dockerfile"
  --platform linux/amd64
  --provenance=false
  --sbom=false
  --build-arg "QED_COMMIT=$commit"
  --build-arg "QED_TAG=$tag"
  # Both timestamp policies reproduce the same commit and tag exactly.
  --build-arg "SOURCE_DATE_EPOCH=$epoch"
  # The source label links the package to this repository; it inherits its access from there.
  --label "org.opencontainers.image.source=https://github.com/stubbi/qed"
  --label "org.opencontainers.image.title=qed-$name"
  --label "org.opencontainers.image.revision=$commit"
  --label "org.opencontainers.image.version=$tag"
  --label "org.opencontainers.image.created=${time:0:4}-${time:4:2}-${time:6:2}T${time:8:2}:${time:10:2}:${time:12:2}Z"
  --label "org.opencontainers.image.licenses=Apache-2.0"
  --metadata-file "$metadata"
)

cache=false
if [[ "${GITHUB_ACTIONS:-}" == true && -n "${ACTIONS_RUNTIME_TOKEN:-}" && -n "${ACTIONS_RESULTS_URL:-}" &&
  ("$name" == web || "$name" == worker) ]]; then
  cache=true
  args+=(--cache-from "type=gha,scope=qed-$name-v1,version=2,timeout=1m")
fi
if [[ "$mode" == cache ]]; then
  if [[ "$cache" == true ]]; then
    # The image has already passed its smoke test. Cache service loss must not fail CI.
    if ! docker "${args[@]}" --cache-to "type=gha,scope=qed-$name-v1,mode=max,version=2,ignore-error=true,timeout=2m" \
      --output type=cacheonly . >&2; then
      echo 'Cache export unavailable; the next build can run cold.' >&2
    fi
  fi
  exit 0
fi

if [[ "$mode" == load ]]; then
  # Smoke tests load the image locally. Use fast compression for this transfer.
  docker "${args[@]}" --tag "$image:$tag" --output type=docker,compression=gzip,compression-level=1 . >&2
  exit 0
fi
docker "${args[@]}" --output "type=image,name=$image:$tag,push=true,rewrite-timestamp=true" . >&2
digest="$(jq -er '."containerimage.digest"' "$metadata")"
[[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || fail "buildx reported the digest '$digest'"
echo "$digest"
