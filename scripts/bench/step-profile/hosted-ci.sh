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
library=ghcr.io/stubbi/qed-env@sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6
library_commit=3806fb83ecaf3dcba09f975f56f3d8b927de472e
jq -n --arg verify "$verify" --arg verify_commit "$verify_commit" \
  --arg library "$library" --arg library_commit "$library_commit" --arg merge "$(git rev-parse HEAD)" \
  '{verify:$verify,verify_commit:$verify_commit,library:$library,library_commit:$library_commit,merge:$merge}' \
  > "$report/ci-inputs.json"
scripts/free-runner-disk.sh | tee "$report/disk.txt"
export TOOLS_DIR="$RUNNER_TEMP/profile-tools"
scripts/install-ci-tools.sh cosign
export PATH="$TOOLS_DIR/bin:$PATH"

# Keep the checksum-verified gVisor release and its executable sidecars together.
export GVI_WORK="$RUNNER_TEMP/step-profile-gvisor"
[[ ! -e "$GVI_WORK" ]]
runtime="$(PYTHONPATH=scripts/bench/gvisor-imports python3 -c '
from pathlib import Path
from setup import install_runsc_tree, runsc
print(install_runsc_tree(runsc(), Path("/usr/local/lib/qed-profile-gvisor"), ("sudo", "install")))
')"
"$runtime" --version > "$report/runsc-version.txt"
conf="$(mktemp)"
trap 'rm -f "$conf" "$conf.new"' EXIT
if sudo test -f /etc/docker/daemon.json; then
  # The input may be readable only by root; the temporary copy is ours.
  # shellcheck disable=SC2024
  sudo cat /etc/docker/daemon.json > "$conf"
else
  printf '{}\n' > "$conf"
fi
jq --arg executable "$runtime" \
  '.runtimes.runsc = {"path":$executable,"runtimeArgs":["--platform=systrap"]}' \
  "$conf" > "$conf.new"
sudo install -m 0644 "$conf.new" /etc/docker/daemon.json
sudo systemctl restart docker
docker info --format '{{json .Runtimes}}' > "$report/docker-runtimes.json"

python3 scripts/bench/step-profile/profile.py \
  --verify "$verify" --verify-commit "$verify_commit" \
  --library "$library" --library-commit "$library_commit" \
  --runtime runc --runtime runsc --runs 1 --timeout 600 --out "$report/results"
