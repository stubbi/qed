#!/usr/bin/env bash
# Use only a disposable GitHub-hosted PR runner. No image build or credentials.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "${GITHUB_EVENT_NAME:-}" == pull_request && "${GITHUB_REPOSITORY:-}" == stubbi/qed ]] || {
  echo 'Run only in the QED GitHub-hosted pull request memory tier experiment.' >&2
  exit 2
}
report="${RUNNER_TEMP:?}/memory-tiers"
mkdir -p "$report"
scripts/free-runner-disk.sh | tee "$report/disk.txt"
export TOOLS_DIR="$RUNNER_TEMP/memory-tier-tools"
scripts/install-ci-tools.sh cosign
export PATH="$TOOLS_DIR/bin:$PATH"
bash scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime"
python3 scripts/bench/memory-tiers/measure.py --timeout 600 --out "$report/results"
