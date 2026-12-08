#!/usr/bin/env bash
# Use only a disposable GitHub-hosted PR runner. No image build or credentials.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "${GITHUB_EVENT_NAME:-}" == pull_request && "${GITHUB_REPOSITORY:-}" == stubbi/qed ]] || {
  echo 'Run only in the QED GitHub-hosted pull request profiling job.' >&2
  exit 2
}
report="${RUNNER_TEMP:?}/step-profile"
mkdir -p "$report"
verify=ghcr.io/stubbi/qed-verify@sha256:d27fb97538f2b9a189795a59e0dd9a4e1833951e2b056e447554a1dbc5e4ff00
verify_commit=04289421c7562cc751760107dbb85b76a80e7236
library=ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef
library_commit=55f022f036bfcff6ed32034c968fa2e20ec6e16d
library_build_commit=fcec8c6f47d25c462e084820823b75a17adbb546
jq -n --arg verify "$verify" --arg verify_commit "$verify_commit" \
  --arg library "$library" --arg library_commit "$library_commit" --arg library_build_commit "$library_build_commit" --arg merge "$(git rev-parse HEAD)" \
  '{verify:$verify,verify_commit:$verify_commit,library:$library,library_commit:$library_commit,library_build_commit:$library_build_commit,merge:$merge}' \
  > "$report/ci-inputs.json"
scripts/free-runner-disk.sh | tee "$report/disk.txt"
export TOOLS_DIR="$RUNNER_TEMP/profile-tools"
scripts/install-ci-tools.sh cosign
export PATH="$TOOLS_DIR/bin:$PATH"

# Reuse kernel qualification's pinned gVisor, sidecars, and finite host FD limits.
# The measured commands themselves provide the runtime check after signature verification.
bash scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime"

python3 scripts/bench/step-profile/profile.py \
  --verify "$verify" --verify-commit "$verify_commit" \
  --library "$library" --library-commit "$library_commit" --library-build-commit "$library_build_commit" \
  --runtime runc --runtime runsc --runs 1 --timeout 600 --measure-compression --out "$report/results"
