#!/usr/bin/env bash
# Held, credentialless research on a disposable GitHub-hosted pull request runner.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "${GITHUB_EVENT_NAME:-}" == pull_request && "${GITHUB_REPOSITORY:-}" == stubbi/qed &&
   "${GITHUB_HEAD_REF:-}" == bench/generic-policy-replay-codex &&
   "${QED_GENERIC_POLICY_RESEARCH:-}" == 1 ]] || {
  echo 'Run only in the explicitly enabled hosted generic policy research job.' >&2
  exit 2
}
[[ "$(id -u)" != 0 && "$(id -g)" != 0 ]]
report="${RUNNER_TEMP:?}/generic-policy"
mkdir -p "$report"
verify=ghcr.io/stubbi/qed-verify@sha256:a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b
verify_commit=7a8b18d48dcd9050ef6ed9d91358210415bf4041

# Use the same signed verifier and qualification runtime as the counted dependency experiment.
scripts/free-runner-disk.sh | tee "$report/disk.txt"
export TOOLS_DIR="$RUNNER_TEMP/generic-policy-tools"
scripts/install-ci-tools.sh cosign
export PATH="$TOOLS_DIR/bin:$PATH"
timeout 120 cosign verify --certificate-identity https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-github-workflow-repository stubbi/qed --certificate-github-workflow-ref refs/heads/main \
  --certificate-github-workflow-sha "$verify_commit" "$verify" > "$report/verify-signature.json"
timeout 3600 docker pull --platform linux/amd64 "$verify"
docker image inspect "$verify" > "$report/verify-image.json"
jq -e --arg revision "$verify_commit" 'length == 1 and .[0].Os == "linux" and .[0].Architecture == "amd64" and .[0].Config.Labels["org.opencontainers.image.revision"] == $revision' "$report/verify-image.json" >/dev/null
image_id="$(jq -re '.[0].Id | select(test("^sha256:[a-f0-9]{64}$"))' "$report/verify-image.json")"
bash scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime" "$image_id"

# The trusted Rust pipeline computes tool/reference hashes and enumerates signed toolchain
# roots locally. Mirror those directories byte-for-byte from the *same* image without
# running its binaries on the host. The step containers use the image's own read-only copy,
# not the mirror. Refuse any preexisting destination. This runner is disposable.
for dir in lean qed-export lean4lean qed; do
  [[ ! -e "/opt/$dir" && ! -L "/opt/$dir" ]]
done
mirror="$(mktemp -d "$RUNNER_TEMP/qed-policy-mirror.XXXXXX")"
container="$(docker create --pull never --entrypoint /bin/true "$verify")"
trap 'docker rm -f "$container" >/dev/null 2>&1 || true' EXIT
for dir in lean qed-export lean4lean qed; do
  timeout 600 docker cp "$container:/opt/$dir" "$mirror/$dir"
  sudo mv -- "$mirror/$dir" "/opt/$dir"
  sudo chown -hR root:root "/opt/$dir"
  sudo chmod -R a-w "/opt/$dir"
done
docker rm "$container"
trap - EXIT

# The orchestrator is compiled from the exact checked-out research commit. It uses the
# existing pipeline and signed tool binaries; do not conflate the two revisions.
git rev-parse HEAD > "$report/orchestrator-commit.txt"
rustup toolchain install 1.100.1 --profile minimal --component rustfmt,clippy
rustup default 1.100.1
cargo test --locked -p qed-verify --example generic_policy_profile
cargo clippy --locked -p qed-verify --example generic_policy_profile -- -D warnings
cargo build --locked --release -p qed-verify --example generic_policy_profile
scratch="$(mktemp -d /var/tmp/qed-generic-policy.XXXXXX)"
cleanup_steps() {
  mapfile -t containers < <(docker ps -aq -f 'name=^/qed-policy-')
  if (( ${#containers[@]} > 0 )); then
    timeout 30 docker rm -f "${containers[@]}" >/dev/null || true
  fi
}
trap cleanup_steps EXIT
timeout 5400 target/release/examples/generic_policy_profile "$scratch" "$report" "$image_id"
