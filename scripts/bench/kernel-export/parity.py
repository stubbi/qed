#!/usr/bin/env python3
"""Verdict parity of the export inputs on real Formal Conjectures pairs, and their cost per check.

bench/kernel-export-input only, not for main. For a sample of solutions at a pinned commit of the
open-math-agents repository (the workflow of ADR 0055's bench, stubbi/qed run 50487968609), each
with the run's own modules it imports (its challenge chain), in the production verifier image
(Docker runc) with the library image of v4.33.1-fc-9097e2f9:

1. compile the chain and the solution with Lean 4.33.1;
2. today's verdicts: qed-leanchecker and qed-lean4lean replay each module;
3. the export verdicts: qed-canonical-dump writes the kernel input (the chain as entries, the
   solution as the submission, every `_unsafe_rec` left out), and qed-leanchecker-export and
   qed-lean4lean-export check it from a cold start under `slot`, which reports the CPU time and
   memory of the import and of the check.

Then `slots` measures decision 10's slot memory: N pool slots of one pair's library closure, all
ready, then memory.current of the container and the sum of the slots' PSS.
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

FC_ID = "v4.33.1-fc-9097e2f9"
FC_ROOT = f"/opt/env/{FC_ID}"
TC33 = "/opt/lean/v4.33.1"
LEAN33 = f"{TC33}/bin/lean"
LC33 = "/opt/qed-export/v4.33.1/bin/qed-leanchecker"
L4L33 = "/opt/lean4lean/v4.33.1/bin/qed-lean4lean"
FUEL = ["--config:whnf=1000000000", "--config:lazyDelta=1000000000"]
LP = f"/work:{FC_ROOT}/lib/lean:{TC33}/lib/lean"


def git(repo, *a):
    """git's output; a partial clone fetches a blob on demand, so retry a failed fetch."""
    for attempt in range(4):
        p = subprocess.run(["git", "-C", repo, *a], capture_output=True, text=True, timeout=600,
                           env={**os.environ, "GIT_TERMINAL_PROMPT": "0"})
        if p.returncode == 0:
            return p.stdout
        print(f"  git {' '.join(a)}: {p.stderr.strip()[-300:]}", flush=True)
        time.sleep(10 * (attempt + 1))
    raise RuntimeError(f"git {' '.join(a)} failed")


def header(text):
    """The import header of a Lean file: module names (scripts/bench/small-check/bench.py)."""
    lines = text.split("\n")
    i, mods, in_block = 0, [], False
    while i < len(lines):
        s = lines[i].strip()
        if in_block:
            in_block = "-/" not in s
        elif s.startswith("/-"):
            in_block = "-/" not in s[2:]
        elif s == "" or s.startswith("--"):
            pass
        elif re.match(r"^(public\s+)?(meta\s+)?import\s", s) or s in ("module", "prelude"):
            if "import" in s:
                mods += s.split("import", 1)[1].split()
        else:
            break
        i += 1
    return [m for m in mods if m != "all"]


def key(path, pre):
    return pre + re.sub(r"[^A-Za-z0-9]", "_", os.path.basename(path)[:-5])


def chain(repo, tree, lib, proof, ind):
    """The run's own modules the solution imports, in build order, written under `ind`, or None
    if one cannot be found (bench.py's fc_inputs, without its guesses)."""
    libs = {"OMAStatements": ("statements/", "S_"), "OMAReductions": ("reductions/", "R_")}
    local, seen = [], set()

    def find(mod):
        parts = mod.split(".")
        if len(parts) == 2 and parts[0] in libs:
            d, pre = libs[parts[0]]
            hits = [p for p in tree if p.startswith(d) and p.endswith(".lean") and key(p, pre) == parts[1]]
            return hits[0] if hits else None
        rel = mod.replace(".", "/") + ".lean"
        hits = [p for p in tree if p.endswith("/" + rel) or p == rel]
        return hits[0] if hits else None

    def resolve(mod):
        if mod in seen:
            return True
        seen.add(mod)
        if (lib / (mod.replace(".", "/") + ".olean")).exists() or mod.split(".")[0] in (
                "Init", "Std", "Lean", "Lake"):
            return True
        path = find(mod)
        if not path:
            print(f"  cannot resolve import {mod}", flush=True)
            return False
        src = git(repo, "show", f"HEAD:{path}")
        if not all(resolve(m) for m in header(src)):
            return False
        rel = mod.replace(".", "/") + ".lean"
        (ind / rel).parent.mkdir(parents=True, exist_ok=True)
        (ind / rel).write_text(src)
        local.append(mod)
        return True

    text = git(repo, "show", f"HEAD:{proof}")
    if not all(resolve(m) for m in header(text)):
        return None
    (ind / "QedSubmission.lean").write_text(text)
    return local


PAIR = r"""
set -u
cd /work
r=/res
compile() {{ mkdir -p "/work/$(dirname "$1")" && timeout 1200 {lean} -R /in -o "/work/$1.olean" "/in/$1.lean"; }}
for m in {local}; do
  rel=$(echo "$m" | tr . /)
  compile "$rel" > "$r/compile-$m.log" 2>&1 || {{ echo "{{\"compiled\":false,\"module\":\"$m\"}}" > "$r/compile.json"; exit 0; }}
done
compile QedSubmission > "$r/compile-QedSubmission.log" 2>&1 || {{ echo '{{"compiled":false,"module":"QedSubmission"}}' > "$r/compile.json"; exit 0; }}
echo '{{"compiled":true}}' > "$r/compile.json"
lc=0; l4l=0
for m in {local} QedSubmission; do
  timeout 1200 {lc} "$m" > "$r/lc-$m.log" 2>&1 || lc=1
  timeout 1200 {l4l} {fuel} "$m" > "$r/l4l-$m.log" 2>&1 || l4l=1
done
echo "{{\"leanchecker\":$lc,\"lean4lean\":$l4l}}" > "$r/modules.json"
/x/qed-canonical-dump QedSubmission {local} --leave-out-unsafe-rec --split > "$r/input" 2> "$r/dump.log" || {{ echo dump failed; exit 0; }}
/x/slot "$r/input" -- /x/qed-leanchecker-export > "$r/leanchecker.json" 2> "$r/leanchecker.log"
/x/slot "$r/input" -- /x/qed-lean4lean-export {fuel} > "$r/lean4lean.json" 2> "$r/lean4lean.log"
"""

SLOTS = r"""
set -u
cd /work
n={n}
rm -f /work/go
i=0
while [ $i -lt $n ]; do
  /x/slot --hold /work/go /res/input -- {kernel} --pool {pool} > /work/slot-$i.json 2> /work/slot-$i.log &
  i=$((i + 1))
done
t0=$(date +%s)
while :; do
  r=0; i=0
  while [ $i -lt $n ]; do [ -s /work/slot-$i.json ] && r=$((r + 1)); i=$((i + 1)); done
  [ $r -eq $n ] && break
  [ $(( $(date +%s) - t0 )) -gt 1500 ] && break
  sleep 1
done
cat /sys/fs/cgroup/memory.current > /work/memory.current
cat /sys/fs/cgroup/memory.stat > /work/memory.stat
: > /work/go
wait
cat /sys/fs/cgroup/memory.peak > /work/memory.peak 2>/dev/null || true
"""


def docker(verify, mounts, script, mem, timeout):
    args = ["docker", "run", "--rm", "--network", "none", "--memory", mem, "--memory-swap", mem,
            "--user", "65534:65534", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
            "--tmpfs", "/tmp:rw,exec,size=4g", "-e", "HOME=/tmp", "-e", f"LEAN_PATH={LP}",
            "-e", f"LEAN_SYSROOT={TC33}"]
    for src, dst, mode in mounts:
        args += ["-v", f"{src}:{dst}:{mode}"]
    args += ["--entrypoint", "/bin/sh", verify, "-c", script]
    try:
        p = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
        return p.returncode, p.stderr[-2000:]
    except subprocess.TimeoutExpired:
        return "timeout", ""


def read_json(p):
    try:
        lines = Path(p).read_text().splitlines()
        return [json.loads(x) for x in lines if x.strip()]
    except (OSError, ValueError):
        return []


def verdict(lines):
    """accepted, refused or none from slot's two lines."""
    if len(lines) < 2:
        return "none"
    return "accepted" if lines[1]["exit"] == 0 else "refused"


def parity(a):
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    lib = Path(a.env_dir) / "lib" / "lean"
    tree = git(a.repo, "ls-tree", "-r", "--name-only", "HEAD").splitlines()
    statements = {key(p, "S_") for p in tree if p.startswith("statements/") and p.endswith(".lean")}
    proofs = sorted((hashlib.sha256(p.encode()).hexdigest(), p) for p in tree
                    if p.startswith("proofs/") and p.endswith(".lean") and key(p, "S_") in statements)
    print(f"{len(proofs)} solutions whose statement module is at the commit", flush=True)
    results = []
    started = time.monotonic()
    for _, proof in proofs:
        if len(results) >= a.count or time.monotonic() - started > a.budget * 60:
            break
        k = len(results)
        print(f"pair {k}: {proof}", flush=True)
        ind = Path(a.scratch) / f"in-{k}"
        work = Path(a.scratch) / f"work-{k}"
        res = out / f"pair-{k}"
        for d in (ind, work, res):
            d.mkdir(parents=True, exist_ok=True)
        try:
            local = chain(a.repo, tree, lib, proof, ind)
        except RuntimeError as e:
            results.append({"proof": proof, "skipped": str(e)})
            continue
        if local is None:
            results.append({"proof": proof, "skipped": "an import is not at the commit"})
            continue
        for d in (ind, work, res, *ind.rglob("*")):
            os.chmod(d, 0o777 if d.is_dir() else 0o644)
        os.chmod(work, 0o777)
        os.chmod(res, 0o777)
        script = PAIR.format(lean=LEAN33, lc=LC33, l4l=L4L33, fuel=" ".join(FUEL),
                             local=" ".join(local))
        t0 = time.monotonic()
        code, err = docker(a.verify, [(a.env_dir, FC_ROOT, "ro"), (ind, "/in", "ro"),
                                      (work, "/work", "rw"), (res, "/res", "rw"), (a.bin, "/x", "ro")],
                           script, "12g", 3600)
        row = {"proof": proof, "chain": local, "docker": code, "seconds": round(time.monotonic() - t0)}
        comp = read_json(res / "compile.json")
        row["compiled"] = bool(comp and comp[0].get("compiled"))
        if row["compiled"]:
            mods = read_json(res / "modules.json")
            if mods:
                row["module_leanchecker"] = "accepted" if mods[0]["leanchecker"] == 0 else "refused"
                row["module_lean4lean"] = "accepted" if mods[0]["lean4lean"] == 0 else "refused"
            for kern in ("leanchecker", "lean4lean"):
                lines = read_json(res / f"{kern}.json")
                row[f"export_{kern}"] = verdict(lines)
                if len(lines) == 2:
                    row[f"{kern}_cost"] = {**lines[0], **lines[1]}
                if row[f"export_{kern}"] != "accepted":
                    try:
                        row[f"{kern}_stderr"] = (res / f"{kern}.log").read_text()[-1500:]
                    except OSError:
                        pass
            if (res / "input").exists():
                b = (res / "input").read_bytes()
                row["input_bytes"] = len(b)
                row["input_lines"] = b.count(b"\n")
                head = json.loads(b.split(b"\n", 1)[0])
                row["imports"] = head.get("imports")
        else:
            row["failed_module"] = comp[0].get("module") if comp else None
        if code != 0:
            row["docker_err"] = err
        print(json.dumps({k: v for k, v in row.items() if not k.endswith("_stderr")}), flush=True)
        for kern in ("leanchecker", "lean4lean"):
            if f"{kern}_stderr" in row:
                print(f"  {kern}: {row[kern + '_stderr'][-600:]}", flush=True)
        results.append(row)
        (out / "parity.json").write_text(json.dumps(results, indent=1))
        shutil.rmtree(work, ignore_errors=True)
    (out / "parity.json").write_text(json.dumps(results, indent=1))


def slots(a):
    out = Path(a.out)
    pairs = json.loads((out / "parity.json").read_text())
    pick = next((r for r in pairs if r.get("export_leanchecker") == "accepted"
                 and r.get("export_lean4lean") == "accepted"), None)
    if pick is None:
        print("no pair both export inputs accepted", flush=True)
        return
    k = pairs.index(pick)
    res = out / f"pair-{k}"
    head = json.loads((res / "input").read_bytes().split(b"\n", 1)[0])
    pool = " ".join(".".join(m) for m in head["imports"])
    rows = []
    for kernel, argv in (("leanchecker", "/x/qed-leanchecker-export"),
                         ("lean4lean", "/x/qed-lean4lean-export " + " ".join(FUEL))):
        for n in a.slots:
            work = Path(a.scratch) / f"slots-{kernel}-{n}"
            work.mkdir(parents=True, exist_ok=True)
            os.chmod(work, 0o777)
            script = SLOTS.format(n=n, kernel=argv, pool=pool)
            t0 = time.monotonic()
            code, err = docker(a.verify, [(a.env_dir, FC_ROOT, "ro"), (work, "/work", "rw"),
                                          (res, "/res", "ro"), (a.bin, "/x", "ro")],
                               script, a.slot_memory, 3600)
            slots_ = [read_json(work / f"slot-{i}.json") for i in range(n)]
            ready = [s[0] for s in slots_ if s and s[0].get("ready")]
            done = [s[1] for s in slots_ if len(s) == 2]

            def num(f):
                try:
                    return int((work / f).read_text().split()[0])
                except (OSError, ValueError, IndexError):
                    return None
            row = {"kernel": kernel, "slots": n, "docker": code, "seconds": round(time.monotonic() - t0),
                   "ready": len(ready), "accepted": sum(1 for d in done if d["exit"] == 0),
                   "memory_current_bytes": num("memory.current"), "memory_peak_bytes": num("memory.peak"),
                   "pss_sum_kb": sum(r["pss_ready_kb"] for r in ready),
                   "rss_each_kb": sorted(r["rss_ready_kb"] for r in ready)[len(ready) // 2] if ready else None,
                   "ready_ms_median": sorted(r["ready_ms"] for r in ready)[len(ready) // 2] if ready else None,
                   "cpu_check_ms_median": sorted(d["cpu_check_ms"] for d in done)[len(done) // 2] if done else None}
            if code != 0:
                row["docker_err"] = err
            print(json.dumps(row), flush=True)
            rows.append(row)
            if len(ready) < n:
                break
    (out / "slots.json").write_text(json.dumps(rows, indent=1))


def summary(a):
    out = Path(a.out)
    pairs = json.loads((out / "parity.json").read_text())
    print("## Export-input parity on Formal Conjectures pairs\n")
    print("A cold start: each export input prints ready, reads its input, then imports the library and checks.\n")
    print("| pair | compiled | module lc / l4l | export lc / l4l | lines | lc CPU ms to ready / after | lc peak RSS MiB | l4l CPU ms to ready / after | l4l peak RSS MiB |")
    print("|---|---|---|---|---|---|---|---|---|")
    for i, r in enumerate(pairs):
        lc, l4 = r.get("leanchecker_cost", {}), r.get("lean4lean_cost", {})
        print(f"| {i} `{r['proof']}` | {r.get('compiled', r.get('skipped'))} | "
              f"{r.get('module_leanchecker', '-')} / {r.get('module_lean4lean', '-')} | "
              f"{r.get('export_leanchecker', '-')} / {r.get('export_lean4lean', '-')} | "
              f"{r.get('input_lines', '-')} | {lc.get('cpu_ready_ms', '-')} / {lc.get('cpu_check_ms', '-')} | "
              f"{lc.get('maxrss_kb', 0) // 1024 if lc else '-'} | "
              f"{l4.get('cpu_ready_ms', '-')} / {l4.get('cpu_check_ms', '-')} | "
              f"{l4.get('maxrss_kb', 0) // 1024 if l4 else '-'} |")
    checked = [r for r in pairs if r.get("compiled")]
    agree = [r for r in checked if r.get("export_leanchecker") == r.get("module_leanchecker")
             and r.get("export_lean4lean") == r.get("module_lean4lean")]
    print(f"\n{len(checked)} pairs compiled and checked; {len(agree)} with the same verdicts on both paths.")
    sp = out / "slots.json"
    if sp.exists():
        print("\n## Slot memory (decision 10)\n")
        print("| kernel | slots | ready | accepted | memory.current MiB | memory.peak MiB | PSS sum MiB | RSS each MiB | ready ms | check CPU ms |")
        print("|---|---|---|---|---|---|---|---|---|---|")
        for r in json.loads(sp.read_text()):
            mib = lambda v: v // 2**20 if isinstance(v, int) else "-"
            print(f"| {r['kernel']} | {r['slots']} | {r['ready']} | {r['accepted']} | {mib(r['memory_current_bytes'])} | "
                  f"{mib(r['memory_peak_bytes'])} | {r['pss_sum_kb'] // 1024} | "
                  f"{r['rss_each_kb'] // 1024 if r['rss_each_kb'] else '-'} | {r['ready_ms_median']} | {r['cpu_check_ms_median']} |")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("what", choices=["parity", "slots", "summary"])
    p.add_argument("--verify")
    p.add_argument("--env-dir")
    p.add_argument("--repo")
    p.add_argument("--bin")
    p.add_argument("--out", required=True)
    p.add_argument("--scratch", default="/mnt/b/scratch")
    p.add_argument("--count", type=int, default=16)
    p.add_argument("--budget", type=int, default=120, help="minutes for the pairs")
    p.add_argument("--slots", type=lambda s: [int(x) for x in s.split(",")], default=[1, 8, 32])
    p.add_argument("--slot-memory", default="15g")
    a = p.parse_args()
    {"parity": parity, "slots": slots, "summary": summary}[a.what](a)


if __name__ == "__main__":
    sys.exit(main())
