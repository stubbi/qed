#!/usr/bin/env bash
# Pull the pinned verifier image, and copy the library of the pinned environment image to
# DIR/$ENVID, the directory the bench mounts at /opt/env/$ENVID as the cluster mounts the image.
#
#   VERIFY=... ENVIMG=... ENVID=... scripts/bench/warm-pairs/pull.sh DIR
set -euo pipefail
dir="$1"
mkdir -p "$dir"
docker pull -q "$VERIFY"
docker pull -q "$ENVIMG"
e="$(docker create "$ENVIMG" true)"
docker cp "$e:/opt/env/$ENVID" "$dir/$ENVID"
docker rm "$e" >/dev/null
docker rmi "$ENVIMG" >/dev/null
cat "$dir/$ENVID/library.json"
du -sh "$dir/$ENVID" "$dir/$ENVID/lib/lean"
df -h / /mnt
