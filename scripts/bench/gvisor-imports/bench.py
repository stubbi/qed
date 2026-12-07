#!/usr/bin/env python3
"""Time Lean imports natively and under runsc with the mounts a QED step pod has (README.md).

usage:
  bench.py run CELL...            one run of each cell, one JSON line each
  bench.py rounds N OUT CELL...   N rounds, the cells interleaved in each, appended to OUT
  bench.py summary OUT...         per cell: runs, min/median/max of wall and CPU time, peaks, load
  bench.py config CELL            the OCI config.json of a cell

A cell is WORKLOAD:RUNNER:LAYOUT[:cold][:mem=BYTES].
  WORKLOAD  lean-SOURCE       `lean` on SOURCE (empty, ring, mathlib; see common.py)
            lookups-SOURCE    replay.c on the calls trace.py recorded for SOURCE under LAYOUT
            read-SOURCE       `cat` of every file those calls open, as a page cache warm-up would
  RUNNER    native, or runsc with the production flags (shared) or one change (RUNNERS)
  LAYOUT    a LEAN_PATH layout (common.py)
  cold      drop the host's page cache first (echo 3 > /proc/sys/vm/drop_caches)
  mem=B     memory limit of the run's cgroup, in bytes

Each run gets its own memory and cpuacct cgroup (cgroup v1). It reports wall time, CPU time
(user and system, from cpuacct), and peaks polled every 100 ms from memory.stat: the Sentry's
memory file (`shmem`: runsc keeps it in a memfd), anonymous memory (`rss`), and page cache the run
brought in (`cache` minus `shmem`; pages already cached by someone else are not charged again)."""
import json
import os
import shutil
import statistics
import subprocess
import sys
import threading
import time
from collections import defaultdict

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import BOXENV, HOSTENV, INPUTS, OPS, RUNSC, TC, WORK, lean_env

# stubbi/cloud's runsc.toml sets only systemd-cgroup; --ignore-cgroups stands in for it here.
RUNNERS = {
    "shared": [],
    "exclusive": ["--file-access-mounts=exclusive"],
    "overlay-none": ["--overlay2=none"],
    "directfs-off": ["--directfs=false"],
    "dcache": ["--dcache=8000"],
    "exclusive-dcache": ["--file-access-mounts=exclusive", "--dcache=8000"],
}
BUNDLE = WORK / "bundle"
TMP = WORK / "tmp"


def parse(cell):
    workload, runner, layout, *opts = cell.split(":")
    cold = "cold" in opts
    mem = next((int(o[4:]) for o in opts if o.startswith("mem=")), None)
    assert runner == "native" or runner in RUNNERS, runner
    return workload, runner, layout, cold, mem


def command(workload, layout, native):
    kind, source = workload.split("-", 1)
    env_root = str(HOSTENV) if native else BOXENV
    ops = OPS / f"{source}-{layout}.ops"
    if kind == "lean":
        return [f"{TC}/bin/lean", f"{INPUTS}/in/{source}.lean"]
    if kind == "lookups":
        return [str(WORK / "replay"), str(ops), env_root, TC, str(INPUTS)]
    if kind == "read":
        script = ('sed -n "s/^O //p" "$0" | sed -e "s|\\$E|$1|" -e "s|\\$T|$2|" -e "s|\\$W|$3|" '
                  '| sort -u | xargs sh -c \'for f; do [ ! -f "$f" ] || cat "$f"; done\' sh > /dev/null')
        return ["/bin/sh", "-c", script, str(ops), env_root, TC, str(INPUTS)]
    raise SystemExit(f"unknown workload {workload}")


def oci_config(cmd, layout):
    """What a step pod gives its container: uid and gid 65534, a read-only root (here the host's,
    which holds the toolchain at /opt/lean as the verifier image does), the library read-only at
    /opt/env/<id> (the image volume's subPath), and the work directory and /tmp read-write (the
    run volume's subPaths and the emptyDir)."""
    binds = [(TMP, "/tmp", "rw"), (HOSTENV, BOXENV, "ro"), (INPUTS, INPUTS, "rw")]
    return {"ociVersion": "1.0.0",
            "process": {"user": {"uid": 65534, "gid": 65534}, "args": cmd, "cwd": "/tmp",
                        "env": [f"{k}={v}" for k, v in lean_env(layout, BOXENV).items()]},
            "root": {"path": "/", "readonly": True}, "hostname": "step",
            "mounts": [{"destination": "/proc", "type": "proc", "source": "proc"}] + [
                {"destination": str(d), "type": "bind", "source": str(s), "options": ["rbind", o]}
                for s, d, o in binds],
            "linux": {"namespaces": [{"type": t} for t in ("pid", "ipc", "uts", "mount")]}}


def own_cgroup(ctrl):
    for line in open("/proc/self/cgroup"):
        _, c, path = line.strip().split(":", 2)
        if ctrl in c.split(","):
            return f"/sys/fs/cgroup/{ctrl}{path}"
    raise SystemExit(f"no cgroup v1 {ctrl} controller")


def memory_stat(cg):
    out = {}
    for line in open(f"{cg}/memory.stat"):
        k, v = line.split()
        out[k] = int(v)
    return out


def run(cell):
    workload, runner, layout, cold, mem = parse(cell)
    native = runner == "native"
    if cold:
        subprocess.run(["sync"], check=True)
        with open("/proc/sys/vm/drop_caches", "w") as f:
            f.write("3\n")
    tag = f"gvi-{os.getpid()}-{time.time_ns()}"
    mcg, ccg = f"{own_cgroup('memory')}/{tag}", f"{own_cgroup('cpuacct')}/{tag}"
    os.mkdir(mcg)
    os.mkdir(ccg)
    if mem:
        with open(f"{mcg}/memory.limit_in_bytes", "w") as f:
            f.write(str(mem))
    peaks = {"shmem": 0, "rss": 0, "file": 0}
    stop = threading.Event()

    def poll():
        while not stop.is_set():
            try:
                s = memory_stat(mcg)
                for k, v in (("shmem", s["shmem"]), ("rss", s["rss"]),
                             ("file", s["cache"] - s["shmem"])):
                    peaks[k] = max(peaks[k], v)
            except OSError:
                pass
            time.sleep(0.1)

    def enter():
        for cg in (mcg, ccg):
            with open(f"{cg}/cgroup.procs", "w") as f:
                f.write(str(os.getpid()))

    cmd = command(workload, layout, native)
    poller = threading.Thread(target=poll)
    poller.start()
    load_before = os.getloadavg()[0]
    start = time.time()
    if native:
        p = subprocess.run(cmd, env=lean_env(layout, str(HOSTENV)), cwd="/tmp",
                           capture_output=True, preexec_fn=enter)
    else:
        shutil.rmtree(BUNDLE, ignore_errors=True)
        BUNDLE.mkdir(parents=True)
        (BUNDLE / "config.json").write_text(json.dumps(oci_config(cmd, layout)))
        name = f"gvi{time.time_ns()}"
        p = subprocess.run([str(RUNSC), "--network=none", "--ignore-cgroups", *RUNNERS[runner],
                            "run", "--bundle", str(BUNDLE), name],
                           capture_output=True, preexec_fn=enter)
        subprocess.run([str(RUNSC), "delete", "-force", name], capture_output=True)
    wall = time.time() - start
    stop.set()
    poller.join()
    ticks = os.sysconf("SC_CLK_TCK")
    cpu = dict(line.split() for line in open(f"{ccg}/cpuacct.stat"))
    r = {"cell": cell, "exit": p.returncode, "wall_s": round(wall, 2),
         "cpu_s": round(int(open(f"{ccg}/cpuacct.usage").read()) / 1e9, 2),
         "user_s": round(int(cpu["user"]) / ticks, 2), "sys_s": round(int(cpu["system"]) / ticks, 2),
         "peak_mib": int(open(f"{mcg}/memory.max_usage_in_bytes").read()) >> 20,
         "memory_file_mib": peaks["shmem"] >> 20, "anon_mib": peaks["rss"] >> 20,
         "page_cache_filled_mib": peaks["file"] >> 20,
         "limit_hits": int(open(f"{mcg}/memory.failcnt").read()),
         "load_before": round(load_before, 1), "load_after": round(os.getloadavg()[0], 1)}
    out = (p.stdout + p.stderr).decode(errors="replace")
    if p.returncode or workload.startswith("lookups"):
        r["out"] = out[-300:].strip()
    for cg in (mcg, ccg):
        for _ in range(50):
            try:
                os.rmdir(cg)
                break
            except OSError:
                time.sleep(0.2)
    return r


def summary(files):
    cells = defaultdict(list)
    for name in files:
        for line in open(name):
            r = json.loads(line)
            cells[r["cell"]].append(r)
    for cell, rs in cells.items():
        ok = [r for r in rs if r["exit"] == 0]
        if not ok:
            print(f"{cell}: {len(rs)} runs, all failed")
            continue
        def spread(key):
            v = sorted(r[key] for r in ok)
            return f"{v[0]:.2f}/{statistics.median(v):.2f}/{v[-1]:.2f}"
        loads = [r["load_before"] for r in ok] + [r["load_after"] for r in ok]
        print(f"{cell:40s} n={len(ok)} wall {spread('wall_s')} cpu {spread('cpu_s')} "
              f"memfile {max(r['memory_file_mib'] for r in ok)} MiB "
              f"filled {max(r['page_cache_filled_mib'] for r in ok)} MiB "
              f"load {min(loads)}-{max(loads)}" + (f" failed={len(rs) - len(ok)}" if len(ok) < len(rs) else ""))


def main():
    cmd, args = sys.argv[1], sys.argv[2:]
    if cmd == "run":
        for cell in args:
            print(json.dumps(run(cell)), flush=True)
    elif cmd == "rounds":
        n, out, cells = int(args[0]), args[1], args[2:]
        for _ in range(n):
            for cell in cells:
                with open(out, "a") as f:
                    f.write(json.dumps(run(cell)) + "\n")
    elif cmd == "summary":
        summary(args)
    elif cmd == "config":
        workload, runner, layout, _, _ = parse(args[0])
        print(json.dumps(oci_config(command(workload, layout, runner == "native"), layout), indent=2))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
