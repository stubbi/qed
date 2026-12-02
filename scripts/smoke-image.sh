#!/usr/bin/env bash
#
# Checks what the cluster relies on and a unit test cannot see (stubbi/cloud deploy/apps/qed):
# the image runs as uid 65532 on a read-only root filesystem with no capabilities and no network,
# each binary reports the commit and tag it was built from, and the image has no shell.
#
#   scripts/smoke-image.sh <name> <image reference> <commit> <tag>
#
# The reference is a local tag after `scripts/build-image.sh … load`, or name@digest after a push,
# which is pulled first.

set -euo pipefail

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

[[ $# -eq 4 ]] || fail "usage: scripts/smoke-image.sh <name> <image reference> <commit> <tag>"
name="$1"
ref="$2"
commit="$3"
tag="$4"
case "$name" in
web) binaries=(qed-web) ;;
worker) binaries=(qed-worker qed-verify) ;;
*) fail "list the binaries of the image $name in scripts/smoke-image.sh" ;;
esac

docker image inspect "$ref" >/dev/null 2>&1 || docker pull --quiet "$ref" >/dev/null
user="$(docker image inspect --format '{{.Config.User}}' "$ref")"
[[ "$user" == 65532:65532 ]] || fail "$ref runs as '$user', not 65532:65532"

confined() {
  docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges --network none \
    --user 65532:65532 "$@"
}

for binary in "${binaries[@]}"; do
  version="$(confined --entrypoint "/usr/local/bin/$binary" "$ref" --version)" ||
    fail "$binary --version failed in $ref"
  [[ "$version" =~ ^$binary\ [0-9][^\ ]*\ $commit\ $tag$ ]] ||
    fail "$binary reports '$version', not commit $commit and tag $tag"
  echo "ok: $version"
done

if confined --entrypoint /bin/sh "$ref" -c true >/dev/null 2>&1; then
  fail "$ref has a shell"
fi
echo "ok: $ref has no shell"
