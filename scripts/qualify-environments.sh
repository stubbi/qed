#!/usr/bin/env bash
#
# Qualifies core environments in the verify image built from a change (docs/verification.md,
# "Kernels per toolchain"; ADR 0052, decision 3, steps 2, 4 and 5). In each one:
#
# - every counted kernel of the environment that reads an export must accept the release's own
#   `Init` and `Lean`, each exported by qed-export (`qed-verify env-replay --root Init`, then
#   `--root Lean`); the log shows each kernel's verdict, time and memory on both. Advisory kernels
#   run and are shown, and do not decide;
# - the attack corpus must pass (`crates/qed-verify/tests/attacks.rs`): no attack passes, and the
#   good pair passes with every counted kernel and the comparator;
# - the statement corpus must pass (`crates/qed-verify/tests/statements.rs`).
#
# A change qualifies each core environment it adds, edits, renames or copies, and each one whose
# kernels a changed pin of deploy/verify/Dockerfile builds. When it touches another input of the
# verify image (`VERIFY_PATHS` of .github/workflows/ci.yaml: the verifier and its corpora, the
# programs built against each toolchain, the Dockerfile beyond its pins), the newest core
# environment is qualified too, and every other one runs both corpora without the replays: ADR 0052,
# decision 3, runs the corpus again on every serving profile when it grows or the verifier's
# trusted side changes. With the base `all`, or a base that is not a commit (the first push of a
# branch), every core environment is qualified.
#
# Both corpora are built with the Rust image of the verify image's own build stage. Everything runs
# in the verify image with no network, a read-only root, as user 65534 with no capabilities, the
# identity of a production pod. The corpora run each step in a nested bubblewrap sandbox, as a batch
# pod's members do (`QED_TEST_SANDBOX=bwrap-userns`, ADR 0046): several attacks check that the
# sandbox contains what they write. The replays run one at a time, and the corpora of the
# environments side by side; those of the environments that are not replayed start with the
# replays. Run it from the repository's root:
#
#   scripts/qualify-environments.sh <image reference> <base commit | all> <head commit>
#
# The core environments are deploy/verify/environments/env-v*-core.json.

set -euo pipefail

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

[[ $# -eq 3 ]] || fail "usage: scripts/qualify-environments.sh <image reference> <base commit | all> <head commit>"
ref="$1"
base="$2"
head="$3"
dir=deploy/verify/environments

# Each pin of deploy/verify/Dockerfile that builds a kernel, an exporter or a comparator, and the
# core environments that run what it builds. Every `ARG LEAN…` and `ARG CON_LECHE…` of the
# Dockerfile must be here.
pins="LEAN_4_33_1_SHA256 v4.33.1-core
LEAN_4_35_0_SHA256 v4.35.0-core
LEAN_4_36_0_SHA256 v4.36.0-core v4.33.1-core
LEAN_4_37_1_SHA256 v4.37.1-core
LEAN4EXPORT_COMMIT v4.33.1-core
LEAN4LEAN_COMMIT v4.33.1-core
LEAN4LEAN_V4_35_0_COMMIT v4.35.0-core
LEAN4LEAN_V4_35_0_READER_BASE v4.35.0-core
LEAN4LEAN_V4_35_0_READER_SHA256 v4.35.0-core
LEAN4LEAN_V4_35_0_SHA256 v4.35.0-core
CON_LECHE_V4_35_0_COMMIT v4.35.0-core
CON_LECHE_V4_35_0_SHA256 v4.35.0-core"
dockerfile=deploy/verify/Dockerfile
# The value of the pin $1 in the Dockerfile at commit $2, empty when it has none.
pin() { git show "$2:$dockerfile" 2>/dev/null | sed -n "s/^ARG $1=//p"; }
while IFS= read -r name; do
  grep -q "^$name " <<<"$pins" || fail "$dockerfile pins $name, and no core environment is named for it here"
done < <(sed -En 's/^ARG ((LEAN|CON_LECHE)[A-Z0-9_]*)=.*/\1/p' "$dockerfile")

# Every core environment, oldest release first.
core() {
  local path name
  for path in "$dir"/env-v*-core.json; do
    name="${path##*/env-}"
    echo "${name%.json}"
  done | sort -V
}

# The environments to replay and run the corpora in, and those to run the corpora in alone.
envs=()
corpus_only=()
if [[ "$base" =~ ^[0-9a-f]{40}$ ]] && git cat-file -e "$base^{commit}" 2>/dev/null; then
  while IFS= read -r path; do
    [[ "$path" =~ ^$dir/env-(v[0-9]+\.[0-9]+\.[0-9]+-core)\.json$ ]] && envs+=("${BASH_REMATCH[1]}")
  done < <(git diff --name-only --diff-filter=AMRC "$base" "$head" -- "$dir")
  while read -r name named; do
    [[ "$(pin "$name" "$base")" == "$(pin "$name" "$head")" ]] && continue
    for env in $named; do
      [[ -f "$dir/env-$env.json" ]] || fail "the pin $name changed, and $dir/env-$env.json is not in this checkout"
      echo "$name changed; it builds kernels of $env"
      [[ " ${envs[*]-} " == *" $env "* ]] || envs+=("$env")
    done
  done <<<"$pins"
  : "${VERIFY_PATHS:?set VERIFY_PATHS to the inputs of the verify image, as .github/workflows/ci.yaml does}"
  # shellcheck source=scripts/paths.sh
  source scripts/paths.sh
  # Any other input of the verify image, deleted files included. An environment file is qualified
  # on its own, above, and so is a Dockerfile that changed only in its pins.
  others="$VERIFY_PATHS"$'\n'"!$dir/**"
  unpinned() { git show "$1:$dockerfile" 2>/dev/null | sed -E '/^ARG (LEAN|CON_LECHE)[A-Z0-9_]*=/d'; }
  [[ "$(unpinned "$base")" != "$(unpinned "$head")" ]] || others+=$'\n'"!$dockerfile"
  status=0
  paths_changed "$others" "$base" "$head" || status=$?
  ((status != 2)) || fail "git cannot compare $base and $head"
  if ((status == 0)); then
    # The newest core environment is qualified in full, and every other one runs the corpora.
    env="$(core | tail -n 1)"
    echo "the verifier, its corpora or the verify image changed; it is qualified in the newest, $env"
    [[ " ${envs[*]-} " == *" $env "* ]] || envs+=("$env")
    while IFS= read -r name; do
      [[ " ${envs[*]-} " == *" $name "* ]] || corpus_only+=("$name")
    done < <(core)
  fi
else
  while IFS= read -r env; do envs+=("$env"); done < <(core)
fi
if ((${#envs[@]} + ${#corpus_only[@]} == 0)); then
  echo "no core environment and no input of the verify image changed; nothing to qualify"
  exit 0
fi
((${#envs[@]} == 0)) || echo "qualifying: ${envs[*]}"
((${#corpus_only[@]} == 0)) ||
  echo "an input of the verify image changed; the corpora alone run in: ${corpus_only[*]}"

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
# The step user, whose steps run in a nested bubblewrap sandbox: a user namespace of its own, uid
# and gid 65534 inside, no capabilities. Docker's seccomp and AppArmor profiles refuse the user
# namespace and its mounts, and Docker's masked /proc paths stop bubblewrap mounting a fresh /proc,
# so those three are lifted. On Ubuntu the runner's AppArmor must also give /usr/bin/bwrap a user
# namespace (`scripts/install-ci-tools.sh bubblewrap`).
in_sandbox() {
  as_step --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
    --security-opt systempaths=unconfined --env QED_TEST_SANDBOX=bwrap-userns "$@"
}
# Without a working sandbox the corpora would fail at their first step, so the sandbox a step gets
# must start first (`sandbox_argv` for `Sandbox::Nested` in crates/qed-verify/src/local.rs). A
# process in the container starts bwrap, as the corpus does: the runner's AppArmor gives bwrap its
# user namespace when a process runs it, and not when Docker starts it as the entrypoint.
# shellcheck disable=SC2016
in_sandbox --entrypoint /bin/sh "$ref" -c '/usr/bin/bwrap "$@"' bwrap --unshare-user --uid 65534 --gid 65534 --disable-userns \
  --unshare-pid --unshare-ipc --unshare-uts --unshare-cgroup-try --unshare-net --die-with-parent \
  --new-session --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp /bin/true ||
  fail "bubblewrap does not start a sandbox in $ref"
# Who runs the corpus, and who runs a step in its sandbox. The test fails unless a step is user
# 65534 with no capabilities; a test that no longer exists would print nothing.
in_sandbox --env "QED_TEST_ENV=/opt/qed/environments/env-${envs[0]:-${corpus_only[0]}}.json" --workdir /src/crates/qed-verify \
  --entrypoint "/target/$attacks" "$ref" --test-threads=1 --exact step_identity --nocapture \
  >"$work/identity.log" 2>&1 || { cat "$work/identity.log"; fail "the identity of a corpus step could not be read"; }
grep -o 'identity of .*' "$work/identity.log"
grep -q '^identity of a step in sandbox bwrap-userns: Uid: 65534 65534 65534 65534, Gid: 65534 65534 65534 65534, CapEff: 0000000000000000,' \
  "$work/identity.log" || fail "a corpus step does not run as user 65534 without capabilities"

# Attacks with a fetch step. A nested sandbox gives a step no network (a pod gets its own from
# Kubernetes), so these run without bubblewrap, as the step user.
unsandboxed=(n10_dependency_adds_false)

# The module roots each environment's kernels replay, with the release's qed-export: `Init`, then
# `Lean`, which imports it (ADR 0052, decision 3, steps 2 and 5).
roots=(Init Lean)

# Replays <env>'s roots and writes their records and logs to $work/logs. An environment whose
# counted kernels all replay a run's import closure (v4.33.1's) has no export to replay them on:
# the corpora check those kernels in runs of their own.
replay() {
  local env="$1" file="/opt/qed/environments/env-$1.json" root
  if ! jq -e 'any(.kernels[]; .counts and .input == "export")' "$dir/env-$env.json" >/dev/null; then
    echo "$env: no counted kernel reads an export, so there is no replay; the corpora check its kernels"
    return 0
  fi
  for root in "${roots[@]}"; do
    # The image's shell runs the replay and prints its record.
    # shellcheck disable=SC2016
    as_step --entrypoint /bin/sh "$ref" -c '
      status=0
      qed-verify env-replay --env "$1" --root "$2" --out /tmp/replay.json --blobs /tmp/blobs \
        --sandbox none >&2 || status=$?
      cat /tmp/replay.json
      exit "$status"' qualify "$file" "$root" >"$work/logs/$env.$root.replay.json" \
      2>"$work/logs/$env.$root.replay.log" || return 1
    # Every counted kernel that reads the export must accept it, each in a step of its own: the
    # counted steps that ran must be exactly those kernels. An advisory kernel may reject or fault:
    # it is shown in the log and decides nothing.
    jq -e --slurpfile e "$dir/env-$env.json" '.result == "pass" and
      ([.steps[] | select(.kind == "kernel" and .counts and .verdict != "not_applicable") | .name]
        | sort) == ([$e[0].kernels[] | select(.counts and .input == "export") | "kernel:" + .name] | sort)
      and all(.steps[] | select(.kind == "kernel" and .counts and .verdict != "not_applicable");
        .verdict == "ok")' "$work/logs/$env.$root.replay.json" >/dev/null || return 1
  done
}

# Runs the attack corpus and the statement corpus of <env>, and writes their log to $work/logs.
# Copies a corpus's output to the log of <env> and, line by line, to the step's log, so that a
# corpus that runs out of time shows the test it was in.
live() {
  tee -a "$work/logs/$1.tests.log" | sed -u "s/^/$1: /"
}

corpora() {
  local env="$1" status=0
  # Cargo runs a test binary in its crate's directory, and Lean names a module by its path from
  # there.
  local corpus=(--env "QED_TEST_ENV=/opt/qed/environments/env-$env.json" --workdir /src/crates/qed-verify)
  in_sandbox "${corpus[@]}" --entrypoint "/target/$attacks" "$ref" --test-threads=1 \
    "${unsandboxed[@]/#/--skip=}" 2>&1 | live "$env" || return 1
  as_step "${corpus[@]}" --entrypoint "/target/$attacks" "$ref" --test-threads=1 --exact \
    "${unsandboxed[@]}" >"$work/logs/$env.unsandboxed.log" 2>&1 || status=1
  cat "$work/logs/$env.unsandboxed.log" >>"$work/logs/$env.tests.log"
  # A name that no longer matches a test would run nothing and pass.
  grep -q "^test result: ok. ${#unsandboxed[@]} passed;" "$work/logs/$env.unsandboxed.log" || return 1
  ((status == 0)) || return 1
  in_sandbox "${corpus[@]}" --entrypoint "/target/$statements" "$ref" --test-threads=1 \
    2>&1 | live "$env" || return 1
}

failed=()
# In the order their corpora start.
all=("${corpus_only[@]}" "${envs[@]}")
for env in "${all[@]}"; do
  [[ -f "$dir/env-$env.json" ]] || fail "$dir/env-$env.json is not in this checkout"
done
# The corpora of the environments that are not replayed start at once and run beside the replays:
# each run of a corpus holds a small export. One replay at a time: a kernel on `Lean` can need most
# of the runner's memory. The corpora of the replayed environments start after the replays. All
# corpora run side by side.
pids=()
for env in "${corpus_only[@]}"; do
  corpora "$env" &
  pids+=("$!")
done
for env in "${envs[@]}"; do
  replay "$env" || failed+=("$env")
done
for env in "${envs[@]}"; do
  corpora "$env" &
  pids+=("$!")
done
for i in "${!all[@]}"; do
  wait "${pids[$i]}" || failed+=("${all[$i]}")
done

for env in "${all[@]}"; do
  replayed=0
  [[ " ${envs[*]-} " == *" $env "* ]] && replayed=1
  if ((replayed)); then
    for root in "${roots[@]}"; do
      echo "::group::$env: $root replay log"
      cat "$work/logs/$env.$root.replay.log" 2>/dev/null || true
      echo "::endgroup::"
    done
  fi
  echo "::group::$env: attack and statement corpora"
  cat "$work/logs/$env.tests.log" 2>/dev/null || true
  echo "::endgroup::"
  # Each step of each replay: verdict, wall and CPU time, peak memory, and what it recorded.
  if ((replayed)); then
    for root in "${roots[@]}"; do
      jq -r --arg env "$env" --arg root "$root" '.steps[] | "\($env) \($root) \(.name): \(.verdict), counts \(.counts), "
        + "\(.wall_ms / 1000 | floor) s wall, \(.cpu_ms / 1000 | floor) s CPU, "
        + "\(.peak_memory_bytes / 1048576 | floor) MiB, \(.outputs | tojson)"' \
        "$work/logs/$env.$root.replay.json" 2>/dev/null || echo "$env: no $root replay record"
    done
  else
    echo "$env: corpora alone, no replay"
  fi
  grep -E '^test result:' "$work/logs/$env.tests.log" 2>/dev/null | sed "s/^/$env /" || true
done
((${#failed[@]} == 0)) || fail "qualification failed in $(printf '%s\n' "${failed[@]}" | sort -u | xargs)"
((${#envs[@]} == 0)) ||
  echo "ok: ${envs[*]} accept their own ${roots[*]} with every counted kernel and pass the attack and statement corpora"
((${#corpus_only[@]} == 0)) || echo "ok: ${corpus_only[*]} pass the attack and statement corpora"
