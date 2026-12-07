#!/bin/sh
# merge-libraries.sh ROOT TOOLCHAIN_LIB DIR...
#
# Puts every entry of the library directories DIR... (relative to ROOT, in Lake's order) into
# ROOT/lib/lean as hard links, so that LEAN_PATH needs one directory for the whole library
# (docs/decisions/0029-one-library-directory.md). Lean v4.33.1 probes every LEAN_PATH entry before
# the one that holds a module's root, for each module it imports.
#
# A module's root is the part of a top-level name before its first dot: `Mathlib` for the directory
# `Mathlib` and for `Mathlib.olean.server`. Lean takes a root from the first entry that has it, so
# the script refuses a root that two directories have, or that the toolchain's own library
# (TOOLCHAIN_LIB) has. With every root in one place, no order of LEAN_PATH can change the file a
# module name resolves to. The per-package directories stay as they are: Lake reads them when a
# project links the environment's packages.
set -eu

if [ $# -lt 3 ]; then
    echo "usage: merge-libraries.sh ROOT TOOLCHAIN_LIB DIR..." >&2
    exit 2
fi
root=$1
toolchain_lib=$2
shift 2
out="$root/lib/lean"
if [ -e "$out" ]; then
    echo "merge-libraries: $out already exists" >&2
    exit 1
fi
seen=$(mktemp)
trap 'rm -f "$seen"' EXIT
mkdir -p "$out"
for dir in "$@"; do
    case "$dir" in
        /* | '' | *..*) echo "merge-libraries: $dir must be a plain path relative to $root" >&2; exit 1 ;;
    esac
    test -d "$root/$dir"
    mine=$(mktemp)
    for entry in "$root/$dir"/* "$root/$dir"/.[!.]* "$root/$dir"/..?*; do
        [ -e "$entry" ] || [ -L "$entry" ] || continue
        name=${entry##*/}
        module_root=${name%%.*}
        if [ -z "$module_root" ] || [ -L "$entry" ]; then
            echo "merge-libraries: $dir/$name is not a module, a module directory or a part of one" >&2
            exit 1
        fi
        if grep -Fxq -- "$module_root" "$seen"; then
            echo "merge-libraries: module root $module_root is in $dir and in a directory before it" >&2
            exit 1
        fi
        if [ -e "$toolchain_lib/$module_root" ] || [ -e "$toolchain_lib/$module_root.olean" ]; then
            echo "merge-libraries: module root $module_root of $dir is the toolchain's own" >&2
            exit 1
        fi
        printf '%s\n' "$module_root" >> "$mine"
        cp -al "$entry" "$out/$name"
    done
    sort -u "$mine" >> "$seen"
    rm -f "$mine"
done
# Every file is the package's own file under a second name: the image holds its bytes once.
if [ -n "$(find "$out" -type f -links 1 -print -quit)" ]; then
    echo "merge-libraries: a file in $out is a copy, not a hard link" >&2
    exit 1
fi
if [ -n "$(find "$out" ! -type f ! -type d -print -quit)" ]; then
    echo "merge-libraries: $out holds something other than files and directories" >&2
    exit 1
fi
