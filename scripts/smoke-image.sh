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

# The worker parses a pair's exports in a child of its own binary (docs/verification.md, "A pair's
# analysis in a child"). Confined as in the cluster, the image's binary reads the request on its
# standard input and refuses one of another schema.
if [[ "$name" == worker ]]; then
  status=0
  answer="$(echo '{"schema":"qed.analysis/v0","ask":{}}' |
    docker run --rm -i --read-only --cap-drop ALL --security-opt no-new-privileges --network none \
      --user "$user" --entrypoint /usr/local/bin/qed-worker "$ref" analyze 2>&1)" || status=$?
  [[ "$status" == 2 && "$answer" == *"not qed.analysis/v1"* ]] ||
    fail "qed-worker analyze exited $status with: $answer"
  echo "ok: qed-worker analyze answers on its standard input"
fi

if [[ "$shell" == no ]]; then
  if confined --entrypoint /bin/sh "$ref" -c true >/dev/null 2>&1; then
    fail "$ref has a shell"
  fi
  echo "ok: $ref has no shell"
  exit 0
fi

# The steps of the verify image: a shell, git, lean and lake of each toolchain, started as the step
# user with HOME on the only writable path, and the binaries the environments name. The batch pod's
# bubblewrap is the pinned package, and not setuid (docs/decisions/0046-multi-pair-runs.md).
# qed-modcheck and the counted module kernels key the library replay
# (docs/decisions/0048-library-environment-replay.md), qed-export of each release that bundles
# LeanExport writes the export every kernel reads, and the counted kernels QED builds from source
# are pinned by their SHA-256 (ADR 0052, decision 3): the image must have exactly the SHA-256 that
# deploy/verify/keyed-binaries.sha256 names. A change that moves one moves that file too. The Lean
# each bundled lean4lean and con-leche was built with is printed: the commits and release names its
# binary holds, next to each toolchain's own commit.
bubblewrap="$(sed -n 's/^ARG BUBBLEWRAP_VERSION=//p' deploy/verify/Dockerfile)"
[[ -n "$bubblewrap" ]] || fail "deploy/verify/Dockerfile pins no BUBBLEWRAP_VERSION"
keyed_file=deploy/verify/keyed-binaries.sha256
mapfile -t expected <"$keyed_file"
keyed=()
for line in "${expected[@]}"; do
  [[ "$line" =~ ^[0-9a-f]{64}\ \ (/opt/[^ ]+)$ ]] || fail "$keyed_file has a line that is no SHA-256 and path: $line"
  keyed+=("${BASH_REMATCH[1]}")
done
((${#keyed[@]} > 0)) || fail "$keyed_file names no binary"
# shellcheck disable=SC2016 # the image's shell expands these
checks='set -e
git --version
test "$(dpkg-query -W -f "\${Version}" bubblewrap)" = "$BUBBLEWRAP_VERSION"
test "$(bwrap --version)" = "bubblewrap ${BUBBLEWRAP_VERSION%%-*}"
test ! -u /usr/bin/bwrap && test ! -g /usr/bin/bwrap
sha256sum '"${keyed[*]}"'
for v in 4.33.1 4.35.0 4.36.0 4.37.1; do
  /opt/lean/v$v/bin/lean --version | grep -q "version $v"
  /opt/lean/v$v/bin/lake --version >/dev/null
  test -x /opt/qed-export/v$v/bin/qed-export
  test -x /opt/qed-export/v$v/bin/qed-modcheck
done
for v in 4.35.0 4.36.0 4.37.1; do
  for k in leanchecker leanchecker-paranoid lean4lean nanoda_bin con-leche con-ron; do
    test -x /opt/lean/v$v/bin/$k
  done
done
test -x /opt/qed-export/v4.33.1/bin/qed-leanchecker
test -x /opt/lean4lean/v4.33.1/bin/qed-lean4lean
test -x /opt/lean4lean/v4.35.0/bin/lean4lean
test -x /opt/qed-export/v4.35.0/bin/con-leche
for v in 4.33.1 4.35.0 4.36.0 4.37.1; do
  echo "built-by: lean $v $(/opt/lean/v$v/bin/lean --githash)"
done
for b in /opt/lean/v4.35.0/bin/con-leche /opt/lean/v4.36.0/bin/con-leche /opt/lean/v4.37.1/bin/con-leche \
    /opt/qed-export/v4.35.0/bin/con-leche /opt/lean/v4.35.0/bin/lean4lean /opt/lean4lean/v4.35.0/bin/lean4lean; do
  commits="$(grep -aoE "[0-9a-f]{40,}" "$b" | grep -xE "[0-9a-f]{40}" | sort -u | head -n 8 | tr "\n" " ")"
  names="$(grep -aoE "nightly-20[0-9]{2}-[0-9]{2}-[0-9]{2}|v4\.[0-9]{2}\.[0-9]+(-rc[0-9]+)?" "$b" | sort -u | head -n 8 | tr "\n" " ")"
  echo "built-by: $b commits: $commits names: $names"
done
test -x /opt/qed-export/v4.33.1/bin/qed-view-report
test -x /opt/lean4lean/v4.33.1/bin/qed-lean4lean-view-report
# Qualify the exact pinned readers on ordinary, freshly built compiled bytes. No
# verifier mode or trust decision changes here.
mkdir -p /tmp/qed-view-smoke/objects /tmp/qed-view-smoke/root
printf "import Init\ntheorem qedViewSmoke : True := True.intro\n" > /tmp/qed-view-smoke/QedSmokeView.lean
export LEAN_SYSROOT=/opt/lean/v4.33.1
export LEAN_PATH=/opt/lean/v4.33.1/lib/lean:/tmp/qed-view-smoke/objects:/tmp/qed-view-smoke/root
/opt/lean/v4.33.1/bin/lean -R /tmp/qed-view-smoke -o /tmp/qed-view-smoke/objects/QedSmokeView.olean /tmp/qed-view-smoke/QedSmokeView.lean
/opt/qed-export/v4.33.1/bin/qed-modcheck --root /tmp/qed-view-smoke/root/QedRoot.olean QedSmokeView
for reader in /opt/qed-export/v4.33.1/bin/qed-view-report /opt/lean4lean/v4.33.1/bin/qed-lean4lean-view-report; do
  for target in QedRoot QedSmokeView; do
    mode=--module
    [ "$target" != QedRoot ] || mode=--fresh
    "$reader" "$mode" "$target" --root /opt/lean/v4.33.1/lib/lean --root /tmp/qed-view-smoke/objects --root /tmp/qed-view-smoke/root > /tmp/qed-view-smoke/report.json
    grep -q "\"ordinary_names_disjoint\":true" /tmp/qed-view-smoke/report.json
    grep -q "\"ordinary_selected_constants_match\":true" /tmp/qed-view-smoke/report.json
    grep -q "module-import-observation/v2" /tmp/qed-view-smoke/report.json
  done
done
echo toolchains'
out="$(confined --tmpfs /tmp --env HOME=/tmp --env "BUBBLEWRAP_VERSION=$bubblewrap" --entrypoint /bin/sh "$ref" \
  -c "$checks")" || fail "the shell, git, bubblewrap or a toolchain does not start in $ref: $out"
[[ "$out" == *toolchains ]] || fail "the toolchain check in $ref ended early: $out"
for line in "${expected[@]}"; do
  binary="${line#*  }"
  actual="$(grep -E "^[0-9a-f]{64}  $binary\$" <<<"$out")" || fail "$ref gave no SHA-256 of $binary: $out"
  [[ "$actual" == "$line" ]] ||
    fail "$binary in $ref has SHA-256 ${actual%%  *}, not the ${line%%  *} that $keyed_file names"
  echo "sha256: $actual"
done
grep "^built-by: " <<<"$out" || true
echo "ok: $ref has /bin/sh, git, bubblewrap $bubblewrap and every Lean toolchain with its kernels, exporters and module checkers"

# The verifications below are independent, and each kernel uses one core: they run side by side,
# at most one per core, the slowest first. Each is judged once all have finished, in a fixed order,
# with its log.
spec="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$spec"' EXIT
parallel="${SMOKE_JOBS:-$(nproc)}"
[[ "$parallel" =~ ^[1-9][0-9]*$ ]] || fail "SMOKE_JOBS is '$parallel', not a positive number"
runs=()

# Starts `confined <arguments>` as the run <case>, writing its output, log and exit status to $spec.
start() {
  local case="$1"
  shift
  while (($(jobs -rp | wc -l) >= parallel)); do wait -n || true; done
  (
    status=0
    confined "$@" >"$spec/$case.out" 2>"$spec/$case.log" || status=$?
    echo "$status" >"$spec/$case.status"
  ) &
  runs+=("$case")
}

# Prints the log of <case> and succeeds when the run exited 0.
finished() {
  cat "$spec/$1.log" >&2
  [[ "$(cat "$spec/$1.status")" == 0 ]]
}

# One verification in each core environment the image carries, as a step pod's user with a
# read-only root: the corpus's good pair must pass. This also reads the environment files and
# reference tables the worker loads from the image.
good=crates/qed-verify/tests/fixtures/good
jq -n --rawfile statement "$good/Statement.lean" --rawfile proof "$good/Proof.lean" '{
  kind: "pair", source: "smoke", external_id: "good",
  challenge: [{module: "QedStatement", path: "Statement.lean", text: $statement}],
  solution: {module: "QedSubmission", path: "Proof.lean", text: $proof},
  target: "QED.Statement.main", target_module: "QedStatement",
  candidates: ["QED.solution", "QED.disproof"], style: "statement"}' >"$spec/pair.json"
chmod -R a+rX "$spec"

# A directory-scoped project can contain a challenge and solution that declare the
# same theorem. Exercise the real kernels, export ownership and final comparison.
project_fixtures=crates/qed-verify/tests/fixtures/projects
core_envs=(v4.37.1-core v4.36.0-core v4.35.0-core v4.33.1-core)
for env in "${core_envs[@]}"; do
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
  done
done

pair() {
  start "pair-$1" --tmpfs /tmp:rw,exec,size=4g --env HOME=/tmp --volume "$spec:/spec:ro" "$ref" \
    run --env "/opt/qed/environments/env-$1.json" --spec /spec/pair.json --out /tmp/a.json \
    --blobs /tmp/blobs --work /tmp/run --sandbox none
}
project() {
  # The image shell expands the profile and spec arguments.
  # shellcheck disable=SC2016
  start "project-$1-$2" --tmpfs /tmp:rw,exec,size=4g --env HOME=/tmp --volume "$spec:/spec:ro" \
    --entrypoint /bin/sh "$ref" -c '
      qed-verify run --env "/opt/qed/environments/env-$1.json" --spec "/spec/$2" \
        --out /tmp/a.json --blobs /tmp/blobs --work /tmp/run --sandbox none >&2
      case "$2" in
        *-accepted.json)
          grep -Fq "\"name\": \"Cmp.extra\"" /tmp/a.declarations.json || exit 1
          if grep -Fq "\"name\": \"Cmp.runtimeOnly\"" /tmp/a.declarations.json; then exit 1; fi
          if grep -Fq "\"name\": \"Cmp.InventoryChoice.ctorIdx._impl\"" /tmp/a.declarations.json; then exit 1; fi
          ;;
      esac
      cat /tmp/a.json' smoke "$1" "$1-$2.json"
}
# The kernels of v4.33.1 replay all of Init: those runs take minutes, the others seconds.
project v4.33.1-core accepted
project v4.33.1-core weaker
pair v4.33.1-core
project v4.36.0-core accepted
project v4.36.0-core weaker
pair v4.36.0-core
project v4.35.0-core accepted
project v4.35.0-core weaker
pair v4.35.0-core
project v4.37.1-core accepted
project v4.37.1-core weaker
pair v4.37.1-core
project v4.33.1-core linked
project v4.36.0-core linked
project v4.35.0-core linked
project v4.37.1-core linked
wait
[[ "${#runs[@]}" == 16 ]] || fail "started ${#runs[@]} verifications, not 16"

for env in "${core_envs[@]}"; do
  out="$(cat "$spec/pair-$env.out")"
  finished "pair-$env" || fail "the good pair did not pass in $env: $out"
  [[ "$out" == pass\ * ]] || fail "the good pair did not pass in $env: $out"
  echo "ok: the good pair passes in $env"
done

for env in "${core_envs[@]}"; do
  for case_name in accepted weaker linked; do
    finished "project-$env-$case_name" || fail "no project attestation for $env $case_name"
    out="$(cat "$spec/project-$env-$case_name.out")"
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
