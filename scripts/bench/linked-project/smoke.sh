#!/usr/bin/env bash
# The ordinary linked-project smoke from ADR 0033, run inside the measured sandbox.
set -euo pipefail
export LC_ALL=C
fail() { echo "linked smoke: $*" >&2; exit 1; }
[[ "$(id -u):$(id -g)" == 65534:65534 ]] || fail 'wrong sandbox user'
# shellcheck disable=SC1091
source /recipe/inputs.sh
# WORKSPACE is defined by the read-only pinned recipe.
# shellcheck disable=SC2153
workspace="$WORKSPACE"
toolchain="$TOOLCHAIN_DIR"
lake="$toolchain/bin/lake"
[[ "$( "$toolchain/bin/lean" --githash)" == 819816b2e0a3bf405af45ae5c7af2491d8f5bee6 ]] || fail 'wrong Lean Git hash'
[[ ! -w "$ROOT" && ! -w "$workspace" && ! -w "$ROOT/lib/lean" ]] || fail 'library is writable'
work=$(mktemp -d)
project="$work/project"
mkdir -p "$project/.lake/packages" "$work/home"
printf '[safe]\n\tdirectory = *\n' > "$work/gitconfig"
export GIT_CONFIG_GLOBAL="$work/gitconfig" GIT_TERMINAL_PROMPT=0
export HOME="$work/home" MATHLIB_NO_CACHE_ON_UPDATE=1

measure() {
    local phase=$1
    shift
    /timer "/result/$phase.stdout" "$@" > "/result/$phase.json" 2> "/result/$phase.stderr"
}

check_pins() {
    (
        cd "$workspace"
        printf '%s  %s\n' "$MANIFEST_SHA256" lake-manifest.json "$TOOLCHAIN_SHA256" lean-toolchain "$LAKEFILE_SHA256" lakefile.toml | sha256sum -c -
        [[ "$(git rev-parse HEAD)" == "$FC_COMMIT" ]] || fail 'wrong workspace revision'
    )
    while read -r name rev; do
        pkg="$workspace/.lake/packages/$name"
        [[ -d "$pkg" && ! -w "$pkg" ]] || fail "missing or writable dependency: $name"
        [[ "$(git -C "$pkg" rev-parse HEAD)" == "$rev" ]] || fail "wrong dependency revision: $name"
    done < /recipe/pins.tsv
}

check_pins
# As in the source-build qualification, no default workspace target may need rebuilding.
(
    cd "$workspace"
    measure workspace-no-build "$lake" --no-cache --no-build build
)
cp "$workspace/lean-toolchain" "$workspace/lake-manifest.json" "$workspace/lakefile.toml" "$project/"
printf '\n[[lean_lib]]\nname = "QedLinkedSmoke"\n' >> "$project/lakefile.toml"
cat > "$project/QedLinkedSmoke.lean" <<'LEAN'
import Mathlib.Algebra.Ring.Basic

universe u
example (R : Type u) [Ring R] (x : R) : x + 0 = x := add_zero x
LEAN
while read -r name rev; do
    ln -s "$workspace/.lake/packages/$name" "$project/.lake/packages/$name"
done < /recipe/pins.tsv
export LEAN_PATH="$ROOT/lib/lean:$toolchain/lib/lean"
(
    cd "$project"
    module=.lake/build/lib/lean/QedLinkedSmoke.olean
    measure linked-dependencies "$lake" --no-cache env true
    [[ ! -e "$module" ]] || fail 'project was not fresh'
    measure linked-build "$lake" --no-cache build QedLinkedSmoke
    [[ -f "$module" && -s "$module" ]] || fail 'linked project produced no module'
    sha256sum "$module" | cut -d' ' -f1 > /result/module-sha256-before.txt
    measure linked-repeat-no-build "$lake" --no-cache --no-build build QedLinkedSmoke
    sha256sum "$module" | cut -d' ' -f1 > /result/module-sha256-after.txt
    cmp /result/module-sha256-before.txt /result/module-sha256-after.txt
    cmp lean-toolchain "$workspace/lean-toolchain"
    cmp lake-manifest.json "$workspace/lake-manifest.json"
    while read -r name rev; do
        [[ -L ".lake/packages/$name" && "$(readlink ".lake/packages/$name")" == "$workspace/.lake/packages/$name" ]] || fail "dependency link changed: $name"
    done < /recipe/pins.tsv
    cp "$module" /result/linked.olean
)
check_pins
