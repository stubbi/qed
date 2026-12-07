#!/bin/sh
# Builds the fetched workspace in the phases of the Library images workflow (ADR 0020). Every
# phase runs with no network and no caller or production credentials, as uid 65534.
#
#   build.sh base <sources>    ProofWidgets JS, BASE_TARGETS and the listed source files
#   build.sh shard <sources>   the listed modules under SHARD_DIR, on a restored base
#   build.sh final             checks that the phases together are the whole default build
#
# <sources> holds one source file per line, relative to the workspace, as
# scripts/library-shards.py writes them.
set -eu
# shellcheck source=deploy/environments/v4.33.1-fc-9097e2f9/inputs.sh
. /recipe/inputs.sh
phase="${1:-}"
mkdir -p "$HOME"
cd "$WORKSPACE"
printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json "$TOOLCHAIN_SHA256" lean-toolchain "$LAKEFILE_SHA256" lakefile.toml | sha256sum -c -
test "$(git rev-parse HEAD)" = "$FC_COMMIT"

# Refuse a path Lake could read as an option, a package or a module name.
sources() {
    test -s "$1"
    if grep -Evx '(\.lake/packages/[A-Za-z0-9_-]+/)?[A-Za-z0-9_][A-Za-z0-9_.-]*(/[A-Za-z0-9_][A-Za-z0-9_.-]*)*\.lean' "$1" >&2; then
        echo "unexpected source path in $1" >&2
        exit 1
    fi
    cat "$1"
}

# A restored workspace has new inodes and change times. Lake runs `git diff` in each package,
# which would rewrite the package's Git index for them; compare only size and mtime instead.
restored() {
    export GIT_CONFIG_COUNT=2
    export GIT_CONFIG_KEY_0=core.checkStat GIT_CONFIG_VALUE_0=minimal
    export GIT_CONFIG_KEY_1=core.trustCtime GIT_CONFIG_VALUE_1=false
}

case "$phase" in
base)
    list="$(sources "$2")"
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
    # Mathlib, the other packages and the libraries the problem modules import. The paths
    # are checked above and hold no spaces or patterns.
    # shellcheck disable=SC2086
    lake --no-cache build $BASE_TARGETS $list
    # The shards build every module under SHARD_DIR, so the base must have built none.
    test ! -e "$WORKSPACE/.lake/build/lib/lean/$SHARD_DIR"
    test -d "$WORKSPACE/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib"
    ;;
shard)
    list="$(sources "$2")"
    restored
    # shellcheck disable=SC2086
    lake --no-cache build $list
    ;;
final)
    restored
    # The phases together must have built every default target. Nothing is left to build, and
    # a full build writes nothing; the deployed image is read-only.
    lake --no-cache --no-build build
    snapshot() { find "$ROOT" -type f -printf '%P %s %T@ %m\n' | LC_ALL=C sort | sha256sum; }
    before="$(snapshot)"
    lake --no-cache build
    test "$(snapshot)" = "$before"
    lake --no-cache --no-build build
    printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json | sha256sum -c -
    lean_hash="$(lean --githash)"
    printf '%s' "$lean_hash" | grep -Eq '^[0-9a-f]{40}$'
    # Use Lake's actual ordered import path, omitting the core toolchain paths
    # (the verifier prepends those itself). Refuse unexpected or escaping paths.
    paths="$(lake --no-cache env printenv LEAN_PATH)"
    printf '%s\n' "$paths" | tr ':' '\n' > /tmp/qed-library-paths
    {
        printf '{"schema":"qed.library/v1","id":"%s","toolchain":"%s","lean_githash":"%s","packages":{"formal_conjectures":"%s"' "$ID" "$TOOLCHAIN" "$lean_hash" "$FC_COMMIT"
        while read -r name rev; do
            test "$(git -C ".lake/packages/$name" rev-parse HEAD)" = "$rev"
            printf ',"%s":"%s"' "$name" "$rev"
        done < /recipe/pins.tsv
        printf '},"lean_path":['
        sep=''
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
            printf '%s"%s"' "$sep" "$relative"
            sep=','
        done < /tmp/qed-library-paths
        [ -n "$sep" ]
        printf '],"packages_dir":"workspace/.lake/packages"}\n'
    } > "$ROOT/library.json"
    test -d "$WORKSPACE/.lake/build/lib/lean/$SHARD_DIR"
    test -d "$WORKSPACE/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib"
    cat "$ROOT/library.json"
    du -sh "$ROOT"
    ;;
*)
    echo "usage: build.sh base|shard <sources> | build.sh final" >&2
    exit 2
    ;;
esac
