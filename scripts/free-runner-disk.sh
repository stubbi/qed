#!/usr/bin/env bash
#
# Deletes software a GitHub-hosted ubuntu-24.04 runner brings and no QED job uses, so the verify
# image fits: its build cache, the image itself and its copy in Docker take about 25 GB, and the
# runner starts with less free. Runs only in GitHub Actions.
#
#   scripts/free-runner-disk.sh

set -euo pipefail

[[ "${GITHUB_ACTIONS:-}" == true ]] || {
  echo "FAIL: this deletes system directories; it runs only on a GitHub-hosted runner" >&2
  exit 2
}
df -h /
sudo rm -rf /usr/local/lib/android /usr/share/dotnet /opt/ghc /usr/local/.ghcup \
  /opt/hostedtoolcache/CodeQL /usr/local/share/boost /usr/share/swift /usr/local/share/powershell
docker system prune --all --force >/dev/null
df -h /
