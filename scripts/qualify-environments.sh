#!/usr/bin/env bash
#
# Qualifies each core environment that a change adds or edits, in the verify image built from that
# change (docs/verification.md, "Kernels per toolchain"). In each one:
#
# - every counted kernel of the environment must accept the release's own `Init`, exported by
#   qed-export (`qed-verify env-replay --root Init`); the log shows each kernel's time and memory;
# - the attack corpus must pass (`crates/qed-verify/tests/attacks.rs`): no attack passes, and the
#   good pair passes with every counted kernel and the comparator;
# - the statement corpus must pass (`crates/qed-verify/tests/statements.rs`).
#
# Both corpora are built with the Rust image of the verify image's own build stage. Everything runs
# in the verify image with no network and a read-only root. The Init replay runs as the step user.
# The corpora run each step in bubblewrap, as `qed-verify run --sandbox bwrap` does: several attacks
# check that the sandbox contains what they write. Bubblewrap needs root, CAP_SYS_ADMIN and
# CAP_NET_ADMIN there, so the corpora get them, in a container of their own. The environments run
# side by side. Run it from the repository's root:
#
#   scripts/qualify-environments.sh <image reference> <base commit> <head commit>
#
# The core environments are deploy/verify/environments/env-v*-core.json. With a base that is not a
# commit (the first push of a branch), every core environment is qualified.

set -euo pipefail

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

[[ $# -eq 3 ]] || fail "usage: scripts/qualify-environments.sh <image reference> <base commit> <head commit>"
ref="$1"
base="$2"
head="$3"
dir=deploy/verify/environments

envs=()
if [[ "$base" =~ ^[0-9a-f]{40}$ ]] && git cat-file -e "$base^{commit}" 2>/dev/null; then
  while IFS= read -r path; do
    [[ "$path" =~ ^$dir/env-(v[0-9]+\.[0-9]+\.[0-9]+-core)\.json$ ]] && envs+=("${BASH_REMATCH[1]}")
  done < <(git diff --name-only --diff-filter=AM "$base" "$head" -- "$dir")
else
  for path in "$dir"/env-v*-core.json; do
    name="${path##*/env-}"
    envs+=("${name%.json}")
  done
fi
if ((${#envs[@]} == 0)); then
  echo "no core environment changed; nothing to qualify"
  exit 0
fi
echo "qualifying: ${envs[*]}"

# The test binaries are built with the compiler of the image's own qed-verify, on the same Debian,
# so they run in the image. Their fixtures are read from /src, where they were compiled.
rust="$(sed -n 's/^FROM \([^ ]*rust:[^ ]*\) AS verify$/\1/p' deploy/verify/Dockerfile)"
[[ -n "$rust" ]] || fail "deploy/verify/Dockerfile names no Rust image for the verify stage"
work="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir -m 0755 "$work/target" "$work/logs"
docker run --rm --user "$(id -u):$(id -g)" --volume "$PWD:/src:ro" --volume "$work/target:/target" \
  --env HOME=/tmp --env CARGO_HOME=/target/cargo-home --env CARGO_TARGET_DIR=/target --workdir /src "$rust" \
  cargo test --locked -p qed-verify --test attacks --test statements --no-run --message-format=json \
  >"$work/build.json" || fail "the attack and statement corpora did not build"
binary() {
  jq -r --arg name "$1" 'select(.reason == "compiler-artifact" and .target.name == $name and .profile.test)
    | .executable' "$work/build.json" | sed 's|^/target/||'
}
attacks="$(binary attacks)"
statements="$(binary statements)"
[[ -n "$attacks" && -n "$statements" ]] || fail "cargo named no attack or statement test binary"
chmod -R a+rX "$work/target"

confined() {
  docker run --rm --read-only --network none --tmpfs /tmp:rw,exec,size=4g --tmpfs /var/tmp:rw,exec,size=4g \
    --env HOME=/tmp --volume "$PWD:/src:ro" --volume "$work/target:/target:ro" "$@"
}
# The step user, with no capabilities.
as_step() {
  confined --cap-drop ALL --security-opt no-new-privileges --user 65534:65534 "$@"
}
# Root with Docker's default capabilities, CAP_SYS_ADMIN, which bubblewrap needs to make the
# namespaces and mounts of a sandbox, and CAP_NET_ADMIN, to bring up the loopback of its network
# namespace. A fresh /proc cannot be mounted over Docker's masked paths.
with_bwrap() {
  confined --user 0:0 --cap-add SYS_ADMIN --cap-add NET_ADMIN --security-opt seccomp=unconfined \
    --security-opt apparmor=unconfined --security-opt systempaths=unconfined "$@"
}
# Without a working bubblewrap the corpora would run their steps unconfined and fail for that, so
# the sandbox a step gets must start first (the namespaces of `bwrap_argv` in
# crates/qed-verify/src/local.rs).
with_bwrap --entrypoint /usr/bin/bwrap "$ref" --unshare-pid --unshare-ipc --unshare-uts \
  --unshare-cgroup-try --unshare-net --die-with-parent --new-session --ro-bind / / --dev /dev \
  --proc /proc --tmpfs /tmp /bin/true || fail "bubblewrap does not start a sandbox in $ref"

# Attacks with a fetch step. Bubblewrap gives a step a network through slirp4netns, which the image
# does not carry (pods get theirs from Kubernetes), so these run without bubblewrap, as the step user.
unsandboxed=(n10_dependency_adds_false)

# Writes the Init replay, the attack corpus and the statement corpus of <env> to $work/logs.
qualify() {
  local env="$1" file="/opt/qed/environments/env-$1.json" status=0
  # Cargo runs a test binary in its crate's directory, and Lean names a module by its path from
  # there.
  local corpus=(--env "QED_TEST_ENV=$file" --workdir /src/crates/qed-verify)
  # The image's shell runs the replay and prints its record.
  # shellcheck disable=SC2016
  as_step --entrypoint /bin/sh "$ref" -c '
    status=0
    qed-verify env-replay --env "$1" --root Init --out /tmp/replay.json --blobs /tmp/blobs \
      --sandbox none >&2 || status=$?
    cat /tmp/replay.json
    exit "$status"' qualify "$file" >"$work/logs/$env.replay.json" 2>"$work/logs/$env.replay.log" || return 1
  # A pass needs every counted kernel; this also needs every kernel the environment names, each
  # with its own step and an accepting verdict.
  jq -e --slurpfile e "$dir/env-$env.json" '.result == "pass" and
    ([.steps[] | select(.kind == "kernel") | .name] | sort) == ([$e[0].kernels[].name | "kernel:" + .] | sort) and
    all(.steps[] | select(.kind == "kernel"); .verdict == "ok")' "$work/logs/$env.replay.json" >/dev/null || return 1
  with_bwrap "${corpus[@]}" --entrypoint "/target/$attacks" "$ref" --test-threads=1 \
    "${unsandboxed[@]/#/--skip=}" >>"$work/logs/$env.tests.log" 2>&1 || return 1
  as_step "${corpus[@]}" --entrypoint "/target/$attacks" "$ref" --test-threads=1 --exact \
    "${unsandboxed[@]}" >"$work/logs/$env.unsandboxed.log" 2>&1 || status=1
  cat "$work/logs/$env.unsandboxed.log" >>"$work/logs/$env.tests.log"
  # A name that no longer matches a test would run nothing and pass.
  grep -q "^test result: ok. ${#unsandboxed[@]} passed;" "$work/logs/$env.unsandboxed.log" || return 1
  ((status == 0)) || return 1
  with_bwrap "${corpus[@]}" --entrypoint "/target/$statements" "$ref" --test-threads=1 \
    >>"$work/logs/$env.tests.log" 2>&1 || return 1
}

pids=()
for env in "${envs[@]}"; do
  [[ -f "$dir/env-$env.json" ]] || fail "$dir/env-$env.json is not in this checkout"
  qualify "$env" &
  pids+=("$!")
done
failed=()
for i in "${!envs[@]}"; do
  wait "${pids[$i]}" || failed+=("${envs[$i]}")
done

for env in "${envs[@]}"; do
  echo "::group::$env: Init replay log"
  cat "$work/logs/$env.replay.log" 2>/dev/null || true
  echo "::endgroup::"
  echo "::group::$env: attack and statement corpora"
  cat "$work/logs/$env.tests.log" 2>/dev/null || true
  echo "::endgroup::"
  # Each step of the Init replay: verdict, wall and CPU time, peak memory, and what it recorded.
  jq -r --arg env "$env" '.steps[] | "\($env) Init \(.name): \(.verdict), counts \(.counts), "
    + "\(.wall_ms / 1000 | floor) s wall, \(.cpu_ms / 1000 | floor) s CPU, "
    + "\(.peak_memory_bytes / 1048576 | floor) MiB, \(.outputs | tojson)"' \
    "$work/logs/$env.replay.json" 2>/dev/null || echo "$env: no Init replay record"
  grep -E '^test result:' "$work/logs/$env.tests.log" 2>/dev/null | sed "s/^/$env /" || true
done
((${#failed[@]} == 0)) || fail "qualification failed in ${failed[*]}"
echo "ok: ${envs[*]} accept their own Init with every counted kernel and pass the attack and statement corpora"
