#!/usr/bin/env bash
# Prepare a disposable GitHub-hosted runner for the warm-pair bench
# (docs/measurements/warm-pair-throughput.md): the pinned runsc release (SHA-512 checked by
# gvisor-imports/setup.py) registered with Docker as `runsc` with production's flags, finite file
# limits, the map count production's Lean nodes have, and the static timer. Not for production.
#
#   scripts/bench/warm-pairs/setup.sh OUT_DIR
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]] || {
  echo 'Run only on a disposable GitHub-hosted runner.' >&2
  exit 2
}
out="$1"
mkdir -p "$out"
nofile=1048576
# A process with all of Mathlib imported maps tens of thousands of regions; runsc's sentry needs
# more (the qed-bench notes of 19 Dec 2026: 72,231 for one library root).
sudo sysctl -w vm.max_map_count=1048576
for unit in docker.service containerd.service; do
  sudo install -d -m 0755 "/etc/systemd/system/$unit.d"
  printf '[Service]\nLimitNOFILE=%s:%s\n' "$nofile" "$nofile" |
    sudo tee "/etc/systemd/system/$unit.d/qed-bench-nofile.conf" >/dev/null
done
export GVI_WORK="$RUNNER_TEMP/qed-gvisor"
runtime="$(PYTHONPATH=scripts/bench/gvisor-imports python3 -c '
from pathlib import Path
from setup import install_runsc_tree, runsc
print(install_runsc_tree(runsc(), Path("/usr/local/lib/qed-bench-gvisor"), ("sudo", "install")))
')"
"$runtime" --version | tee "$out/runsc-version.txt"
conf="$(mktemp)"
if sudo test -f /etc/docker/daemon.json; then sudo cat /etc/docker/daemon.json > "$conf"; else echo '{}' > "$conf"; fi
jq --arg exe "$runtime" --arg fd "--fdlimit=$nofile" \
  '.runtimes.runsc = {"path":$exe,"runtimeArgs":["--platform=systrap",$fd]}' "$conf" > "$conf.new"
sudo install -m 0644 "$conf.new" /etc/docker/daemon.json
sudo systemctl daemon-reload
sudo systemctl restart containerd.service || true
sudo systemctl restart docker.service
docker info --format '{{json .Runtimes}}' > "$out/docker-runtimes.json"
gcc -O2 -static -o "$RUNNER_TEMP/timer" scripts/bench/warm-pairs/timer.c
{ nproc; free -b; uname -a; lscpu | head -20; } > "$out/machine.txt"
cat "$out/machine.txt"
