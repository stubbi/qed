#!/bin/sh
# Measure peak memory and time of QED's two counted module kernels (qed-leanchecker and
# qed-lean4lean, v4.33.1) replaying Formal Conjectures modules of the library environment
# v4.33.1-fc-9097e2f9, natively (no gVisor), one module per process and one shared process
# for a whole root. Used to size library replay memory (ADR 0048); not part of CI.
#
#   sh scripts/bench/replay-memory/measure.sh <opt dir> <env dir> <out dir> <first> <last>
#
# <opt dir> holds lean/v4.33.1, qed-export/v4.33.1 and lean4lean/v4.33.1 copied from the verify
# image; <env dir> is /opt/env/v4.33.1-fc-9097e2f9 copied from the environment image. The modules
# are FormalConjectures.ErdosProblems.«n» for the file names between <first> and <last> in
# byte order, as a root range names them. Each process gets PER_MODULE_SECONDS (default 1800).
set -eu
opt=$1 env=$2 out=$3 first=$4 last=$5
limit=${PER_MODULE_SECONDS:-1800}
mkdir -p "$out"
export LEAN_PATH="$env/lib/lean:$opt/lean/v4.33.1/lib/lean"
export LEAN_SYSROOT="$opt/lean/v4.33.1"
dir="$env/lib/lean/FormalConjectures/ErdosProblems"
ls "$dir" | sed -n 's/\.olean$//p' | LC_ALL=C sort |
    awk -v a="$first" -v b="$last" '$0 >= a && $0 <= b' > "$out/files.txt"
echo "modules: $(wc -l < "$out/files.txt")"
lc="$opt/qed-export/v4.33.1/bin/qed-leanchecker"
l4="$opt/lean4lean/v4.33.1/bin/qed-lean4lean"
l4args="--config:whnf=1000000000 --config:lazyDelta=1000000000"
echo "kernel,mode,target,exit,max_rss_kib,elapsed_s" > "$out/results.csv"
run() { # kernel mode target command...
    k=$1 m=$2 t=$3; shift 3
    set +e
    /usr/bin/time -f '%x %M %e' -o "$out/time.txt" timeout "$limit" "$@" > "$out/last.log" 2>&1
    set -e
    read -r code rss secs < "$out/time.txt" || { code=$(head -c 200 "$out/time.txt" | tr '\n,' '  '); rss=; secs=; }
    echo "$k,$m,$t,$code,$rss,$secs" | tee -a "$out/results.csv"
    tail -c 2000 "$out/last.log" > "$out/log-$k-$m-$(printf '%s' "$t" | tr -c 'A-Za-z0-9' '_').txt"
}
while read -r f; do
    run leanchecker per-module "$f" "$lc" "FormalConjectures.ErdosProblems.«$f»"
done < "$out/files.txt"
mods=$(sed 's/^/FormalConjectures.ErdosProblems.«/; s/$/»/' "$out/files.txt" | tr '\n' ' ')
# shellcheck disable=SC2086 # one argument per module
run leanchecker shared "$first..$last" "$lc" $mods
while read -r f; do
    # shellcheck disable=SC2086 # the fixed options
    run lean4lean per-module "$f" "$l4" $l4args "FormalConjectures.ErdosProblems.«$f»"
done < "$out/files.txt"
# shellcheck disable=SC2086
run lean4lean shared "$first..$last" "$l4" $l4args $mods
echo "top by peak memory:"
sort -t, -k5,5nr "$out/results.csv" | head -15
