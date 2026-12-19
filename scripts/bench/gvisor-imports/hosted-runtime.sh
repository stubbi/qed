#!/usr/bin/env bash
# Configure the pinned gVisor runtime on a disposable hosted PR runner.
# A guest's OCI nofile rlimit does not set the sentry/gofer's host rlimit.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "${GITHUB_EVENT_NAME:-}" == pull_request ]] || {
  echo 'Run only on a disposable GitHub-hosted pull request runner.' >&2
  exit 2
}
[[ $# == 1 || $# == 2 ]] || exit 2
report="$1"; candidate="${2:-}"
[[ -z "$candidate" || "$candidate" =~ ^sha256:[0-9a-f]{64}$ ]] || exit 2
mkdir -p "$report"
nofile=1048576
[[ "$(cat /proc/sys/fs/nr_open)" -ge "$nofile" ]] || {
  echo 'The host kernel cannot provide the requested finite nofile limit.' >&2
  exit 2
}

limits_of() {
  sudo awk '/^Max open files[[:space:]]/ {print $4, $5}' "/proc/$1/limits"
}

enough() {
  [[ "$1" == unlimited ]] || [[ "$1" =~ ^[0-9]+$ && "$1" -ge "$nofile" ]]
}

record_daemons() {
  local phase="$1" daemon pid soft hard
  {
    for file in nr_open file-max file-nr; do
      printf '%s: %s\n' "$file" "$(cat "/proc/sys/fs/$file")"
    done
    for daemon in docker.service containerd.service; do
      printf '%s:\n' "$daemon"
      systemctl show "$daemon" -p MainPID -p LimitNOFILE -p LimitNOFILESoft || true
    done
    # Include an internally managed containerd even if there is no systemd unit.
    for daemon in dockerd containerd; do
      while read -r pid; do
        [[ -n "$pid" ]] || continue
        read -r soft hard <<< "$(limits_of "$pid")"
        printf '%s pid=%s soft=%s hard=%s open=%s\n' "$daemon" "$pid" "$soft" "$hard" \
          "$(sudo ls -1 "/proc/$pid/fd" | wc -l)"
        if [[ "$phase" == after ]] && { ! enough "$soft" || ! enough "$hard"; }; then
          echo 'Insufficient daemon nofile limit after setup.' >&2
          return 1
        fi
      done < <(pgrep -x "$daemon" || true)
    done
  } > "$report/daemon-nofile-$phase.txt"
}

record_daemons before
containerd_changed=false
for unit in docker.service containerd.service; do
  pid="$(systemctl show "$unit" -p MainPID --value)" || continue
  [[ "$pid" =~ ^[1-9][0-9]*$ ]] || continue
  read -r soft hard <<< "$(limits_of "$pid")"
  if enough "$soft" && enough "$hard"; then
    continue
  fi
  # Change only a service with an observed insufficient inherited limit.
  printf '%s: %s/%s -> %s/%s\n' "$unit" "$soft" "$hard" "$nofile" "$nofile" \
    >> "$report/daemon-nofile-changes.txt"
  sudo install -d -m 0755 "/etc/systemd/system/$unit.d"
  printf '[Service]\nLimitNOFILE=%s:%s\n' "$nofile" "$nofile" |
    sudo tee "/etc/systemd/system/$unit.d/qed-qualification-nofile.conf" >/dev/null
  if [[ "$unit" == containerd.service ]]; then
    containerd_changed=true
  fi
done

export GVI_WORK="$RUNNER_TEMP/qed-gvisor"
[[ ! -e "$GVI_WORK" ]] # Use a freshly SHA-512 checked archive.
runtime="$(PYTHONPATH=scripts/bench/gvisor-imports python3 -c '
from pathlib import Path
from setup import install_runsc_tree, runsc
print(install_runsc_tree(runsc(), Path("/usr/local/lib/qed-qualification-gvisor"),
                         ("sudo", "install")))
')"
"$runtime" --version > "$report/runsc-version.txt"
conf="$(mktemp)"
trap 'rm -f "$conf" "$conf.new"' EXIT
if sudo test -f /etc/docker/daemon.json; then
  # Read into a user-owned temporary file.
  # shellcheck disable=SC2024
  sudo cat /etc/docker/daemon.json > "$conf"
else
  printf '{}\n' > "$conf"
fi
# The pinned runsc defaults fdlimit to -1 (inherit host limits). Set an explicit
# finite limit for the two runtime processes, distinct from the guest OCI limit.
jq --arg executable "$runtime" --arg fdlimit "--fdlimit=$nofile" \
  '.runtimes.runsc = {"path":$executable,"runtimeArgs":["--platform=systrap",$fdlimit]}' \
  "$conf" > "$conf.new"
sudo install -m 0644 "$conf.new" /etc/docker/daemon.json
sudo systemctl daemon-reload
if [[ "$containerd_changed" == true ]]; then
  sudo systemctl restart containerd.service
fi
sudo systemctl restart docker.service
record_daemons after
docker info --format '{{json .Runtimes}}' > "$report/docker-runtimes.json"
if [[ -n "$candidate" ]]; then
  docker run --rm --runtime runsc --network none --cap-drop ALL --security-opt no-new-privileges \
    --read-only --user 65534:65534 --cpus 2 --memory 10g --memory-swap 10g \
    --ulimit "nofile=$nofile:$nofile" --entrypoint /bin/sh "$candidate" -ec \
    'ulimit -Sn; ulimit -Hn' > "$report/guest-preflight-nofile.txt"
  [[ "$(cat "$report/guest-preflight-nofile.txt")" == "$nofile"$'\n'"$nofile" ]] || {
    echo 'gVisor guest nofile limit differs from the requested finite limit.' >&2
    exit 2
  }
fi
