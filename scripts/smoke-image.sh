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
size="$(docker image inspect --format '{{.Size}}' "$ref")"
[[ "$size" =~ ^[0-9]+$ && "$size" != 0 ]] || fail "cannot measure the size of $ref"
echo "image uncompressed size: $size bytes ($name)"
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

# A directory-scoped project can contain a challenge and solution that declare the
# same theorem. Exercise the real kernels, export ownership and final comparison.
project_fixtures=crates/qed-verify/tests/fixtures/projects
for env in v4.36.0-core v4.33.1-core; do
  for case_name in accepted weaker linked; do
    repo="$spec/$env-$case_name"
    mkdir -p "$repo/proof"
    fixture=a_projects_comparison_records_each_name
    path=proof
    case "$case_name" in
    weaker) fixture=n16_comparison_weaker_statement ;;
    linked) ln -s proof "$repo/link"; path="link" ;;
    esac
    cp "$project_fixtures/$fixture/"* "$repo/proof/"
    if [[ "$case_name" == accepted ]]; then
      cp "$repo/proof/comparator.json" "$repo/proof/second.json"
    fi
    echo "leanprover/lean4:${env%-core}" >"$repo/proof/lean-toolchain"
    git -C "$repo" init -q
    git -C "$repo" add .
    git -C "$repo" -c user.name=QED -c user.email=smoke@example.invalid commit -qm fixture
    file="$env-$case_name.json"
    jq -n --arg repo "/spec/$env-$case_name" --arg path "$path" \
      --arg commit "$(git -C "$repo" rev-parse HEAD)" --arg case_name "$case_name" \
      '{kind:"project", source:"smoke", external_id:"project", $repo, $commit, $path,
        comparators: (if $case_name == "accepted" then ["comparator.json","second.json"] else [] end)}' >"$spec/$file"
    chmod -R a+rX "$repo" "$spec/$file"
    # The image shell expands the profile and spec arguments.
    # shellcheck disable=SC2016
    out="$(confined --tmpfs /tmp:rw,exec,size=4g --env HOME=/tmp --volume "$spec:/spec:ro" \
      --entrypoint /bin/sh "$ref" -c '
        qed-verify run --env "/opt/qed/environments/env-$1.json" --spec "/spec/$2" \
          --out /tmp/a.json --blobs /tmp/blobs --work /tmp/run --sandbox none >&2
        cat /tmp/a.json' smoke "$env" "$file")" || fail "no project attestation for $env $case_name"
    case "$case_name" in
    accepted)
      jq -e '.claim.result == "pass" and (.claim.comparisons | length == 2) and
        (.claim.comparisons[0].theorems[0] | .name == "Cmp.main" and .verdict == "ok") and
        ([.steps[] | select(.kind == "kernel" and .counts)] |
          length >= 2 and all(.verdict == "ok" and
            (if .outputs.input == "fresh" then .outputs.roots == ["QedRoot","Challenge"]
             else .outputs.challenge_exports[0].module == "Challenge" and
                  .outputs.solution_exports[0].module == "Solution" end)))' <<<"$out" >/dev/null ;;
    weaker)
      jq -e '.claim.result == "fail" and
        (.claim.comparisons[0].theorems[0] | .name == "Cmp.main" and .verdict == "rejected")' <<<"$out" >/dev/null ;;
    linked)
      jq -e '.claim.result == "fault" and (.claim.reason | contains("is a link"))' <<<"$out" >/dev/null ;;
    esac
    echo "ok: $env project $case_name"
  done
done
