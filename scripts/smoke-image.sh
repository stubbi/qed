#!/usr/bin/env bash
#
# Checks what the cluster relies on and a unit test cannot see (stubbi/cloud deploy/apps/qed):
# the image runs as its user on a read-only root filesystem with no capabilities and no network,
# each binary reports the commit and tag it was built from, and qed-web and qed-worker have no
# shell. The qed-verify image needs a shell and git for steps running as uid 65534
# (docs/decisions/0007-verify-image-runtime.md). The smoke test checks the toolchains and their
# binaries and verifies a pair in each core environment. Run it from the repository's root.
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
# user with HOME on the only writable path, and the binaries the environments name.
# shellcheck disable=SC2016 # the image's shell expands these
checks='set -e
git --version
for v in 4.33.1 4.36.0; do
  /opt/lean/v$v/bin/lean --version | grep -q "version $v"
  /opt/lean/v$v/bin/lake --version >/dev/null
  test -x /opt/qed-export/v$v/bin/qed-export
  test -x /opt/qed-export/v$v/bin/qed-modcheck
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
echo "ok: $ref has /bin/sh, git and both Lean toolchains with their kernels, exporters and module checkers"

# One verification in each core environment the image carries, as a step pod's user with a
# read-only root: the corpus's good pair must pass. This also reads the environment files and
# reference tables the worker loads from the image.
spec="$(mktemp -d)"
trap 'rm -rf "$spec"' EXIT
good=crates/qed-verify/tests/fixtures/good
jq -n --rawfile statement "$good/Statement.lean" --rawfile proof "$good/Proof.lean" '{
  kind: "pair", source: "smoke", external_id: "good",
  challenge: [{module: "QedStatement", path: "Statement.lean", text: $statement}],
  solution: {module: "QedSubmission", path: "Proof.lean", text: $proof},
  target: "QED.Statement.main", target_module: "QedStatement",
  candidates: ["QED.solution", "QED.disproof"], style: "statement"}' >"$spec/pair.json"
chmod -R a+rX "$spec"
for env in v4.36.0-core v4.33.1-core; do
  out="$(confined --tmpfs /tmp:rw,exec,size=4g --env HOME=/tmp --volume "$spec:/spec:ro" "$ref" \
    run --env "/opt/qed/environments/env-$env.json" --spec /spec/pair.json --out /tmp/a.json \
    --blobs /tmp/blobs --work /tmp/run --sandbox none)" || fail "the good pair did not pass in $env: $out"
  [[ "$out" == pass\ * ]] || fail "the good pair did not pass in $env: $out"
  echo "ok: the good pair passes in $env"
done
