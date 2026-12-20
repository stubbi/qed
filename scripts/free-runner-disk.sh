#!/usr/bin/env bash
#
# Deletes software a GitHub-hosted ubuntu-24.04 runner brings and no QED job uses, so the verify
# image fits: its build cache, the image itself and its copy in Docker take about 25 GB, and a
# pull request's library qualification pulls more. Runs only in GitHub Actions. A runner that
# already has 60 GB free keeps its software: the deletion takes about two and a half minutes, and
# the runners of December 2026 start with about 85 GB free.
#
#   scripts/free-runner-disk.sh

set -euo pipefail

[[ "${GITHUB_ACTIONS:-}" == true ]] || {
  echo "FAIL: this deletes system directories; it runs only on a GitHub-hosted runner" >&2
  exit 2
}
df -h /
need_gb=60
free_gb="$(df --block-size=1G --output=avail / | tail -n 1 | tr -dc '0-9')"
[[ "$free_gb" =~ ^[0-9]+$ ]] || {
  echo "FAIL: unable to read the free space of / ('$free_gb')" >&2
  exit 1
}
if ((free_gb >= need_gb)); then
  echo "/ has $free_gb GB free, at least $need_gb GB; nothing to delete."
  exit 0
fi
sudo rm -rf /usr/local/lib/android /usr/share/dotnet /opt/ghc /usr/local/.ghcup \
  /opt/hostedtoolcache/CodeQL /usr/local/share/boost /usr/share/swift /usr/local/share/powershell
docker system prune --all --force >/dev/null
df -h /
