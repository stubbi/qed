#!/usr/bin/env bash
# Run on a disposable GitHub-hosted Linux runner after the candidate image passed
# its ordinary smoke test. No login, publication, deployment or cluster access.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "${GITHUB_EVENT_NAME:-}" == pull_request ]] || {
  echo 'Run only in the GitHub-hosted pull request verifier image job.' >&2
  exit 2
}
[[ $# == 2 ]] || exit 2
sha="$1"; tag="$2"
[[ "$sha" =~ ^[0-9a-f]{40}$ && "$(git rev-parse HEAD)" == "$sha" &&
   "$tag" =~ ^main-[0-9]{14}-[0-9a-f]{7}$ && "$tag" == *"${sha:0:7}" ]] || exit 2
base_commit=2125eba2b02f980ea89052af4ae25ba0d7c8c4fd
before=ghcr.io/stubbi/qed-verify@sha256:5a0d83d1a5fa05c0f031a4b4f230f1d19c5a5a0c902ffb2f6b9d7aa2c3187d4b
library_commit=3806fb83ecaf3dcba09f975f56f3d8b927de472e
library=ghcr.io/stubbi/qed-env@sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6
report="${RUNNER_TEMP:?}/kernel-qualification"
mkdir "$report"

conf=""
summary() {
  result=$?
  trap - EXIT
  if [[ -n "$conf" ]]; then rm -f "$conf" "$conf.new"; fi
  # Preserve the failure status, and show the raw evidence even for a fault.
  {
    printf '\n## Shared import replay on a hosted runner\n\n'
    printf 'One repetition per case in each of three modes, 2 CPU, 10 GiB, 600 s per step. '
    printf 'This is a Docker runtime measurement, not a production pod qualification.\n\n'
    printf 'Merge commit: %s.\n\n' "$sha"
    if [[ -f "$report/results/summary.json" ]]; then
      printf 'Every cell lists legacy singleton / candidate singleton / candidate shared.\n\n'
      printf '| Runtime | Kernel | Case | Wall (s) | Peak RSS (KiB) | Peak cgroup (bytes) |\n'
      printf '| --- | --- | --- | --- | --- | --- |\n'
      jq -r '.[] | if .qualified then
        .["candidate-per-module"] as $single |
        "| \(.runtime) | \(.kernel) | \(.case) | \(.before.wall_s_median) / \($single.wall_s_median) / \(.after.wall_s_median) | \(.before.rss_kib_max) / \($single.rss_kib_max) / \(.after.rss_kib_max) | \(.before.cgroup_peak_bytes_max) / \($single.cgroup_peak_bytes_max) / \(.after.cgroup_peak_bytes_max) |"
        else "| \(.runtime) | \(.kernel) | \(.case) | No qualification | | |" end' \
        "$report/results/summary.json"
    else
      printf 'Qualification did not finish. See the partial evidence and job log.\n'
    fi
    printf '\nExit status: %s. Evidence: kernel-qualification artifact.\n' "$result"
  } >> "${GITHUB_STEP_SUMMARY:?}"
  exit "$result"
}
trap summary EXIT

candidate_tag="ghcr.io/stubbi/qed-verify:$tag"
candidate="$(docker image inspect --format '{{.Id}}' "$candidate_tag")"
[[ "$candidate" =~ ^sha256:[0-9a-f]{64}$ ]]
[[ "$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$candidate")" == "$sha" ]]
jq -n --arg merge "$sha" --arg tree "$(git rev-parse 'HEAD^{tree}')" \
  --arg before "$before" --arg library "$library" --arg candidate "$candidate" \
  '{merge_commit:$merge,tree:$tree,before:$before,library:$library,candidate:$candidate}' \
  > "$report/ci-inputs.json"

# The loaded image is in Docker, separate from the disposable BuildKit builder.
# Release the latter's large build cache before pulling the other images.
docker buildx rm qed
df -h / > "$report/disk-before.txt"
TOOLS_DIR="${TOOLS_DIR:-$RUNNER_TEMP/tools}" scripts/install-ci-tools.sh cosign
cosign="${TOOLS_DIR:-$RUNNER_TEMP/tools}/bin/cosign"
issuer=https://token.actions.githubusercontent.com
identity=https://github.com/stubbi/qed/.github/workflows
scope=(--certificate-oidc-issuer "$issuer" --certificate-github-workflow-repository stubbi/qed
       --certificate-github-workflow-ref refs/heads/main)
"$cosign" verify "${scope[@]}" --certificate-identity "$identity/images.yaml@refs/heads/main" \
  --certificate-github-workflow-sha "$base_commit" "$before" > "$report/before-signature.json"
"$cosign" verify "${scope[@]}" --certificate-identity "$identity/library-images.yaml@refs/heads/main" \
  --certificate-github-workflow-sha "$library_commit" "$library" > "$report/library-signature.json"

# Reuse the checked release and SHA-512 already in the gVisor benchmark.
# This modifies only the disposable runner. No workload container is privileged.
export GVI_WORK="$RUNNER_TEMP/qed-gvisor"
[[ ! -e "$GVI_WORK" ]] # The hosted runner must use a freshly checked archive.
# runsc in this release requires its sibling gvisor-bin executables. Install
# the complete checked bundle into an accessible, root-owned directory.
runtime="$(PYTHONPATH=scripts/bench/gvisor-imports python3 -c '
from pathlib import Path
from setup import install_runsc_tree, runsc
print(install_runsc_tree(runsc(), Path("/usr/local/lib/qed-qualification-gvisor"),
                         ("sudo", "install")))
')"
"$runtime" --version > "$report/runsc-version.txt"
conf="$(mktemp)"
if sudo test -f /etc/docker/daemon.json; then
  # Read the daemon configuration as root into a user-owned temporary file.
  # shellcheck disable=SC2024
  sudo cat /etc/docker/daemon.json > "$conf"
else
  printf '{}\n' > "$conf"
fi
jq --arg executable "$runtime" \
  '.runtimes.runsc = {"path":$executable,"runtimeArgs":["--platform=systrap"]}' \
  "$conf" > "$conf.new"
sudo install -m 0644 "$conf.new" /etc/docker/daemon.json
rm -f "$conf" "$conf.new"
conf=""
sudo systemctl restart docker
docker info --format '{{json .Runtimes}}' > "$report/docker-runtimes.json"
docker run --rm --runtime runsc --network none --cap-drop ALL --security-opt no-new-privileges \
  --read-only --user 65534:65534 --cpus 2 --memory 10g --memory-swap 10g \
  --entrypoint /bin/true "$candidate"

python3 scripts/bench/kernel-replay/qualify.py \
  --library "$library" --before "$before" --after "$candidate" \
  --runs 1 --timeout 600 --out "$report/results"
