#!/usr/bin/env bash
#
# Checks what the cluster relies on and a unit test cannot see (stubbi/cloud deploy/apps/qed):
# the image runs as its user on a read-only root filesystem with no capabilities and no network,
# each binary reports the commit and tag it was built from, and qed-web and qed-worker have no
# shell. qed-verify runs the steps' scripts and git as uid 65534
# (docs/decisions/0007-verify-image-runtime.md), so its image must have both, and each Lean
# toolchain, kernel and exporter the environments name must start.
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
web) binaries=(qed-web); user=65532:65532; shell=no ;;
worker) binaries=(qed-worker qed-verify); user=65532:65532; shell=no ;;
verify) binaries=(qed-verify); user=65534:65534; shell=yes ;;
*) fail "list the binaries, the user and the shell of the image $name in scripts/smoke-image.sh" ;;
esac

docker image inspect "$ref" >/dev/null 2>&1 || docker pull --quiet "$ref" >/dev/null
actual="$(docker image inspect --format '{{.Config.User}}' "$ref")"
[[ "$actual" == "$user" ]] || fail "$ref runs as '$actual', not $user"

confined() {
  docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges --network none \
    --user "$user" "$@"
}

for binary in "${binaries[@]}"; do
  version="$(confined --entrypoint "/usr/local/bin/$binary" "$ref" --version)" ||
    fail "$binary --version failed in $ref"
  [[ "$version" =~ ^$binary\ [0-9][^\ ]*\ $commit\ $tag$ ]] ||
    fail "$binary reports '$version', not commit $commit and tag $tag"
  echo "ok: $version"
done

if [[ "$shell" == no ]]; then
  if confined --entrypoint /bin/sh "$ref" -c true >/dev/null 2>&1; then
    fail "$ref has a shell"
  fi
  echo "ok: $ref has no shell"
  exit 0
fi

# The steps of the verify image: a shell, git, lean and lake of each toolchain, started as the step
# user with HOME on the only writable path, and the exporters and kernels the environments name.
# shellcheck disable=SC2016 # the image's shell expands these
checks='set -e
git --version
for v in 4.33.1 4.36.0; do
  /opt/lean/v$v/bin/lean --version | grep -q "version $v"
  /opt/lean/v$v/bin/lake --version >/dev/null
  test -x /opt/qed-export/v$v/bin/qed-export
done
for k in leanchecker leanchecker-paranoid lean4lean nanoda_bin con-leche con-ron; do
  test -x /opt/lean/v4.36.0/bin/$k
done
test -x /opt/lean/v4.33.1/bin/leanchecker
test -x /opt/lean4lean/v4.33.1/bin/lean4lean
echo toolchains'
out="$(confined --tmpfs /tmp --env HOME=/tmp --entrypoint /bin/sh "$ref" -c "$checks")" ||
  fail "the shell, git or a toolchain does not start in $ref: $out"
[[ "$out" == *toolchains ]] || fail "the toolchain check in $ref ended early: $out"
echo "ok: $ref has /bin/sh, git and both Lean toolchains with their kernels and exporters"
