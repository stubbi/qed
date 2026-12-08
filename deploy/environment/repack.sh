#!/usr/bin/env bash
# ADR 0033: this one layout-only repack adds aliases of already source-built files.
set -euo pipefail
export LC_ALL=C
fail() { echo "repack: $*" >&2; exit 1; }
[[ $# == 7 ]] || fail 'expected action, source, candidate, previous toolchain, toolchain, pins and merge script'
action=$1; source=$2; candidate=$3; old_toolchain=$4; toolchain=$5; pins=$6; merge=$7
[[ "$action" == pack || "$action" == verify ]] || fail 'unknown action'
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
paths=()
for package in batteries Qq aesop proofwidgets importGraph LeanSearchClient plausible mathlib; do
    paths+=("workspace/.lake/packages/$package/.lake/build/lib/lean")
done
paths+=(workspace/.lake/build/lib/lean)
lean_hash=819816b2e0a3bf405af45ae5c7af2491d8f5bee6
[[ "$("$toolchain/bin/lean" --githash)" == "$lean_hash" ]] || fail 'different Lean Git hash'
manifest() {
    printf '{"schema":"qed.library/v1","id":"v4.33.1-fc-9097e2f9","toolchain":"leanprover/lean4:v4.33.1","lean_githash":"%s","packages":{"formal_conjectures":"9097e2f90e66d2f6244209cb1c07f7120d17ec53"' "$lean_hash"
    while read -r name rev; do
        printf ',"%s":"%s"' "$name" "$rev"
    done < "$pins"
    printf '},"lean_path":['
    local sep='' path
    for path in "$@"; do
        printf '%s"%s"' "$sep" "$path"
        sep=','
    done
    printf '],"packages_dir":"workspace/.lake/packages"}\n'
}
manifest "${paths[@]}" > "$work/old.json"
manifest lib/lean > "$work/new.json"
cmp -s "$source/library.json" "$work/old.json" || fail 'unexpected source manifest'

if [[ "$action" == pack ]]; then
    cmp -s "$candidate/library.json" "$work/old.json" || fail 'unexpected copied manifest'
    /bin/sh "$merge" "$candidate" "$toolchain/lib/lean" "${paths[@]}"
    cat "$work/new.json" > "$candidate/library.json"
    exit 0
fi

# This runs against the actual published digest, before signing. A canonical tar
# binds the entire name set, bytes, links, modes, owners and modification times.
# Ignore atime and ctime (the latter changes when a hard link is added).
# Both paths are read-only mounts of immutable images.
tree_digest() {
    local tree=$1
    shift
    tar "$@" --sort=name --format=posix --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime \
        -C "$tree" -cf - . | sha256sum | cut -d' ' -f1
}
compare_tree() {
    local old new
    local source_tree=$1 target_tree=$2
    shift 2
    old=$(tree_digest "$source_tree" "$@")
    new=$(tree_digest "$target_tree" "$@")
    [[ "$old" == "$new" ]] || fail "tree changed: $source_tree ($old) versus $target_tree ($new)"
    printf 'Identical tree SHA-256: %s (%s)\n' "$new" "$target_tree"
}
# The only top-level additions are lib/lean; library.json changes only its path.
# Shell globs include hidden entries so any extra name is rejected.
shopt -s dotglob nullglob
source_entries=("$source"/*)
candidate_entries=("$candidate"/*)
lib_entries=("$candidate/lib"/*)
[[ ${#source_entries[@]} == 2 && ${#candidate_entries[@]} == 3 && ${#lib_entries[@]} == 1 ]] || fail 'unexpected image tree'
for directory in "$source/workspace" "$candidate/workspace" "$candidate/lib" "$candidate/lib/lean"; do
    [[ -d "$directory" && ! -L "$directory" ]] || fail "not a plain directory: $directory"
done
[[ -f "$source/library.json" && ! -L "$source/library.json" && -f "$candidate/library.json" && ! -L "$candidate/library.json" ]] || fail 'manifest is not a plain file'
cmp -s "$candidate/library.json" "$work/new.json" || fail 'unexpected new manifest'
compare_tree "$source/workspace" "$candidate/workspace"
# The compiler is an independently unpacked release tarball; its bytes, names,
# links and modes must match, but the extraction time of its root may differ.
compare_tree "$old_toolchain" "$toolchain" --mtime=@0

# Every name in each original library must occur once in the new directory,
# and every regular file must be a hard link to its original name there.
# The unchanged workspace digest above binds each of those original files.
: > "$work/expected"
for relative in "${paths[@]}"; do
    dir="$candidate/$relative"
    [[ -d "$dir" && ! -L "$dir" ]] || fail "unexpected library: $dir"
    (cd "$dir" && find . -mindepth 1 -print0) > "$work/names"
    cat "$work/names" >> "$work/expected"
    while IFS= read -r -d '' name; do
        original="$dir/$name"
        alias="$candidate/lib/lean/$name"
        [[ ! -L "$original" && ! -L "$alias" ]] || fail "symbolic link: $name"
        if [[ -f "$original" ]]; then
            [[ -f "$alias" && "$original" -ef "$alias" ]] || fail "not the original file: $name"
        else
            [[ -d "$original" && -d "$alias" ]] || fail "not a directory: $name"
        fi
    done < "$work/names"
done
sort -z "$work/expected" > "$work/expected.sorted"
(cd "$candidate/lib/lean" && find . -mindepth 1 -print0) | sort -z > "$work/actual.sorted"
cmp -s "$work/expected.sorted" "$work/actual.sorted" || fail 'merged file set differs'
printf 'Merged name set SHA-256: '
sha256sum < "$work/actual.sorted"
