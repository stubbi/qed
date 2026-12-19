#!/usr/bin/env bash
#
# Copies each image of scripts/ci/mirrored-images.txt to its copy under ghcr.io/stubbi/qed-mirror,
# byte for byte: the multi-platform index, every manifest it lists and every blob, so the copy has
# the upstream digest. A copy that holds the digest under its tag already is left alone. After a
# copy it reads the index back by digest and by tag and checks its SHA-256. A copy that would not
# keep the digest fails, so a reference to a copy can only ever name the pinned bytes.
#
#   scripts/mirror-images.sh [<list>]
#
# Needs skopeo, which GitHub's Ubuntu runners have, sha256sum, and a login to ghcr.io that may push
# to ghcr.io/stubbi/qed-mirror. The upstream registries are read without a login; a refused read
# fails the run, which can be run again, and never reaches CI.

set -euo pipefail

list="${1:-$(dirname "${BASH_SOURCE[0]}")/ci/mirrored-images.txt}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# The SHA-256 of the manifest that a registry returns for <reference>. Fails when it has none.
manifest_sha256() {
  skopeo inspect --raw --retry-times 3 "docker://$1" >"$work/manifest" 2>"$work/error" || return 1
  sha256sum "$work/manifest" | cut -d' ' -f1
}

copied=0
while read -r source copy rest; do
  [[ -z "$source" || "$source" == \#* ]] && continue
  [[ -n "$copy" && -z "$rest" ]] || fail "'$source': each line is an upstream image and its copy"
  [[ "$source" =~ ^([a-z0-9.-]+\.[a-z]+/[a-z0-9._/-]+):([A-Za-z0-9._-]+)@sha256:([0-9a-f]{64})$ ]] ||
    fail "'$source' is not <registry>/<name>:<tag>@sha256:<digest>"
  upstream="${BASH_REMATCH[1]}"
  tag="${BASH_REMATCH[2]}"
  sha="${BASH_REMATCH[3]}"
  [[ "$copy" =~ ^(ghcr\.io/stubbi/qed-mirror/[a-z0-9._/-]+):([A-Za-z0-9._-]+)$ ]] ||
    fail "'$copy' is not ghcr.io/stubbi/qed-mirror/<name>:<tag>"
  name="${BASH_REMATCH[1]}"
  [[ "${BASH_REMATCH[2]}" == "$tag" ]] || fail "$copy does not keep the tag $tag of $source"

  if [[ "$(manifest_sha256 "$name@sha256:$sha")" == "$sha" && "$(manifest_sha256 "$copy")" == "$sha" ]]; then
    echo "ok: $copy is sha256:$sha already"
    continue
  fi
  # Containers' references take a tag or a digest, not both: the digest decides what is copied.
  skopeo copy --all --preserve-digests --retry-times 3 "docker://$upstream@sha256:$sha" "docker://$copy" >&2 ||
    fail "unable to copy $upstream@sha256:$sha to $copy"
  [[ "$(manifest_sha256 "$name@sha256:$sha")" == "$sha" ]] || fail "$name has no sha256:$sha after the copy"
  [[ "$(manifest_sha256 "$copy")" == "$sha" ]] || fail "$copy does not name sha256:$sha after the copy"
  echo "copied: $upstream@sha256:$sha to $copy"
  copied=$((copied + 1))
done <"$list"
echo "$copied copied"
