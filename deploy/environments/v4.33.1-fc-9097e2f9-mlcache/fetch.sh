#!/bin/sh
# ADR 0020: Mathlib and its packages come from Mathlib's published build
# cache. Formal Conjectures is built here from source. This is the only
# networked step; build.sh checks the result offline.
set -eu
# shellcheck source=deploy/environments/v4.33.1-fc-9097e2f9-mlcache/inputs.sh
. /recipe/inputs.sh
mkdir -p "$HOME" "$WORKSPACE"
cd "$WORKSPACE"
git init -q
git remote add origin "$FC_REPO"
git fetch -q --depth 1 origin "$FC_COMMIT"
git checkout --detach -q FETCH_HEAD
test "$(git rev-parse HEAD)" = "$FC_COMMIT"
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json "$TOOLCHAIN_SHA256" lean-toolchain "$LAKEFILE_SHA256" lakefile.toml | sha256sum -c -
# Lake resolves the checked-in manifest; not an update.
lake env true
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json | sha256sum -c -
expected=$(cut -f1 /recipe/pins.tsv | sort)
actual=$(find .lake/packages -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort)
test "$expected" = "$actual"
while read -r name rev; do
    test "$(git -C ".lake/packages/$name" rev-parse HEAD)" = "$rev"
done < /recipe/pins.tsv
# Mathlib's build cache for the pinned Mathlib, then, from source on top of it,
# the Formal Conjectures modules in targets.txt: the shared libraries and the
# problems the first benchmark cohort imports (ADR 0020). Retry the downloads,
# which fail now and then.
for i in 1 2 3 4; do lake exe cache get && break; test "$i" -lt 4; sleep $((i * 20)); done
# shellcheck disable=SC2046
lake build $(cat /recipe/targets.txt)
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json | sha256sum -c -
rm -rf "$HOME"
