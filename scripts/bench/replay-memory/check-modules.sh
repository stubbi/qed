#!/bin/sh
# Run QED's two counted module kernels, as pinned in production, on named modules of the
# library environment, one module per process, and record each exit code, peak memory, time and
# the end of its output. Used to confirm which honest library modules a kernel refuses (#176,
# #298); not part of CI.
#
#   sh scripts/bench/replay-memory/check-modules.sh <opt dir> <env dir> <out dir> <module>...
set -eu
opt=$1 env=$2 out=$3; shift 3
limit=${PER_MODULE_SECONDS:-1800}
mkdir -p "$out"
export LEAN_PATH="$env/lib/lean:$opt/lean/v4.33.1/lib/lean"
export LEAN_SYSROOT="$opt/lean/v4.33.1"
lc="$opt/qed-export/v4.33.1/bin/qed-leanchecker"
l4="$opt/lean4lean/v4.33.1/bin/qed-lean4lean"
sha256sum "$lc" "$l4" | tee "$out/kernels.txt"
echo "kernel,module,exit,max_rss_kib,elapsed_s" > "$out/modules.csv"
run() { # kernel module command...
    k=$1 m=$2; shift 2
    set +e
    /usr/bin/time -f '%x %M %e' -o "$out/time.txt" timeout "$limit" "$@" > "$out/last.log" 2>&1
    set -e
    read -r code rss secs < "$out/time.txt" || { code=$(head -c 200 "$out/time.txt" | tr '\n,' '  '); rss=; secs=; }
    echo "$k,$m,$code,$rss,$secs" | tee -a "$out/modules.csv"
    tail -c 3000 "$out/last.log" > "$out/log-$k-$(printf '%s' "$m" | tr -c 'A-Za-z0-9' '_').txt"
}
for m in "$@"; do
    run leanchecker "$m" "$lc" "$m"
    run lean4lean "$m" "$l4" --config:whnf=1000000000 --config:lazyDelta=1000000000 "$m"
done
for f in "$out"/log-*.txt; do echo "== $f"; tail -c 400 "$f"; echo; done
