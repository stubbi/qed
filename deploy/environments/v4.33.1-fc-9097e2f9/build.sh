#!/bin/sh
# This entire step runs with no network and no caller or production credentials.
set -eu
# shellcheck source=deploy/environments/v4.33.1-fc-9097e2f9/inputs.sh
. /recipe/inputs.sh
mkdir -p "$HOME"
cd "$WORKSPACE"
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json "$TOOLCHAIN_SHA256" lean-toolchain "$LAKEFILE_SHA256" lakefile.toml | sha256sum -c -
test "$(git rev-parse HEAD)" = "$FC_COMMIT"
# Mathlib refuses to build missing ProofWidgets JS as a dependency. Build it
# from the same pinned source first, with offline npm, then let the normal
# dependency trace prove it is already current.
export npm_config_offline=true
(
    cd "$WORKSPACE/.lake/packages/proofwidgets"
    printf '%s  %s\n' "$WIDGET_LOCK_SHA256" widget/package-lock.json | sha256sum -c -
    lake --no-cache build widgetJsAll
    printf '%s  %s\n' "$WIDGET_LOCK_SHA256" widget/package-lock.json | sha256sum -c -
    test -f widget/js/lake.trace
    rm -rf widget/node_modules
)
# The default targets build the pinned FC libraries from source. Verify that a
# second build would need no work; the deployed image is read-only.
lake --no-cache build
lake --no-cache --no-build build
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json | sha256sum -c -
lean_hash="$(lean --githash)"
printf '%s' "$lean_hash" | grep -Eq '^[0-9a-f]{40}$'
# Use Lake's actual ordered import path, omitting the core toolchain paths
# (the verifier adds those itself). Refuse unexpected or escaping paths.
paths="$(lake --no-cache env printenv LEAN_PATH)"
printf '%s\n' "$paths" | tr ':' '\n' > /tmp/qed-library-paths
dirs=''
while IFS= read -r path; do
    case "$path" in
        "$TOOLCHAIN_DIR/lib/lean"|'') continue ;;
        "$ROOT/"*) ;;
        *) echo "unexpected Lake library directory: $path" >&2; exit 1 ;;
    esac
    # Some dependency packages have no Lean library; only built directories
    # are useful. If it exists, it must resolve within this environment.
    [ -d "$path" ] || continue
    resolved="$(realpath "$path")"
    case "$resolved" in "$ROOT/"*) ;; *) exit 1 ;; esac
    relative="${path#"$ROOT/"}"
    printf '%s' "$relative" | grep -Eq '^[A-Za-z0-9_.-]+(/[A-Za-z0-9_.-]+)*$'
    dirs="$dirs $relative"
done < /tmp/qed-library-paths
[ -n "$dirs" ]
# One directory for the whole library on LEAN_PATH: every package's modules as
# hard links in lib/lean, each module root in one package and none of the
# toolchain's (docs/decisions/0032-one-library-directory.md). The packages keep
# their own directories for projects that link them.
# shellcheck disable=SC2086 # the paths are checked above to have no spaces
/bin/sh "/recipe/merge-libraries.sh" "$ROOT" "$TOOLCHAIN_DIR/lib/lean" $dirs
{
    printf '{"schema":"qed.library/v1","id":"%s","toolchain":"%s","lean_githash":"%s","packages":{"formal_conjectures":"%s"' "$ID" "$TOOLCHAIN" "$lean_hash" "$FC_COMMIT"
    while read -r name rev; do
        test "$(git -C ".lake/packages/$name" rev-parse HEAD)" = "$rev"
        printf ',"%s":"%s"' "$name" "$rev"
    done < /recipe/pins.tsv
    printf '},"lean_path":["lib/lean"],"packages_dir":"workspace/.lake/packages"}\n'
} > "$ROOT/library.json"
test -d "$WORKSPACE/.lake/build/lib/lean/FormalConjectures"
test -d "$WORKSPACE/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib"
test -d "$ROOT/lib/lean/Mathlib"
test -d "$ROOT/lib/lean/FormalConjectures"
cat "$ROOT/library.json"
du -sh "$ROOT"
