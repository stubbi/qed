#!/bin/sh
# Download only reviewed sources; discard generated files before the offline build.
set -eu
# shellcheck source=deploy/environments/v4.33.1-fc-9097e2f9/inputs.sh
. /recipe/inputs.sh
mkdir -p "$HOME" "$WORKSPACE"
cd "$WORKSPACE"
git init -q
git remote add origin "$FC_REPO"
git fetch -q --depth 1 origin "$FC_COMMIT"
git checkout --detach -q FETCH_HEAD
test "$(git rev-parse HEAD)" = "$FC_COMMIT"
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json "$TOOLCHAIN_SHA256" lean-toolchain "$LAKEFILE_SHA256" lakefile.toml | sha256sum -c -
# Lake resolves the checked-in manifest; not an update or a cache download.
lake --no-cache env true
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json | sha256sum -c -
expected=$(cut -f1 /recipe/pins.tsv | sort)
actual=$(find .lake/packages -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort)
test "$expected" = "$actual"
# Verify every dependency checkout at its reviewed commit and discard all
# untracked artifacts produced by package configuration during the network step.
while read -r name rev; do
    pkg=".lake/packages/$name"
    test "$(git -C "$pkg" rev-parse HEAD)" = "$rev"
    git -C "$pkg" reset --hard -q "$rev"
    git -C "$pkg" clean -fdx -q
    test -z "$(git -C "$pkg" ls-files '*.olean' '*.ilean' '*.so' '*.a' '*.o')"
done < /recipe/pins.tsv
git reset --hard -q "$FC_COMMIT"
git clean -fdx -q -e .lake/
find .lake -mindepth 1 -maxdepth 1 ! -name packages -exec rm -rf -- {} +
test -z "$(git ls-files '*.olean' '*.ilean' '*.so' '*.a' '*.o')"
# ProofWidgets has an integrity-pinned npm lockfile. Fetch its package
# tarballs only, without lifecycle scripts or generated widget output.
cd "$WORKSPACE/.lake/packages/proofwidgets/widget"
printf '%s  %s\n' "$WIDGET_LOCK_SHA256" package-lock.json | sha256sum -c -
node -e 'const p=require("./package-lock.json").packages; if(!Object.entries(p).every(([k,v])=>!k||(v.resolved?.startsWith("https://registry.npmjs.org/")&&v.integrity)))process.exit(1)'
npm ci --ignore-scripts
rm -rf node_modules
printf '%s  %s\n' "$WIDGET_LOCK_SHA256" package-lock.json | sha256sum -c -
# A source fetch must not supply a Lake artifact cache to the next layer.
# npm's integrity-pinned source/package cache is separate from HOME.
rm -rf "$HOME"
