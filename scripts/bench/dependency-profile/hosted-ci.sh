#!/usr/bin/env bash
# Read-only profiling of ordinary fixture sources on a disposable GitHub-hosted runner.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "${GITHUB_EVENT_NAME:-}" == pull_request && "${GITHUB_REPOSITORY:-}" == stubbi/qed ]] || {
  echo 'Run only in the QED GitHub-hosted pull request dependency profile job.' >&2
  exit 2
}
report="${RUNNER_TEMP:?}/dependency-profile"
mkdir -p "$report"
verify=ghcr.io/stubbi/qed-verify@sha256:a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b
verify_commit=7a8b18d48dcd9050ef6ed9d91358210415bf4041
scripts/free-runner-disk.sh | tee "$report/disk.txt"
export TOOLS_DIR="$RUNNER_TEMP/dependency-profile-tools"
scripts/install-ci-tools.sh cosign
export PATH="$TOOLS_DIR/bin:$PATH"
bash scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime"
python3 scripts/bench/dependency-profile/profile.py \
  --verify "$verify" --verify-commit "$verify_commit" \
  --runs 2 --timeout 900 --out "$report/experiment"
