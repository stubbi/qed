#!/usr/bin/env python3
"""Memory of QED's counted module kernels on library modules, natively (runc) and under runsc,
read from each container's own cgroup. A one-off measurement for ADR 0048's root that holds
FormalConjectures.ErdosProblems.«231»; not part of CI.

    measure.py OUT IMAGE ENV_DIR ENV_ID CASE...

CASE is RUNTIME:KERNEL:MODULE, with RUNTIME a Docker runtime name (runc, runsc, runsc-...),
KERNEL lc (qed-leanchecker) or l4 (qed-lean4lean), and MODULE a module name, or @FIRST..LAST for
every FormalConjectures.ErdosProblems module whose file name lies between FIRST and LAST in byte
order, as a root's range names them, all in one process (shared mode). Each case runs in a
container of the verifier image IMAGE as the step pod runs it: uid 65534, a read-only root, the
library read-only at /opt/env/ENV_ID, /tmp on disk, no network. Its memory limit is far above
any need and swap is unlimited, so nothing is killed: the peak of anon + shmem + swap in its
cgroup is what the step needs at least, whatever the limit.
"""
import json
import os
import subprocess
import sys
import time
from pathlib import Path

KERNELS = {
    "lc": ["/opt/qed-export/v4.33.1/bin/qed-leanchecker"],
    "l4": ["/opt/lean4lean/v4.33.1/bin/qed-lean4lean",
           "--config:whnf=1000000000", "--config:lazyDelta=1000000000"],
}
LIMIT = 48 << 30
SECONDS = int(os.environ.get("CASE_SECONDS", "1500"))
KEYS = ("anon", "file", "shmem", "file_mapped", "kernel", "pagetables", "sec_pagetables",
        "slab", "sock")
GIB = float(1 << 30)

# Runs in the container: the kernel, and its /proc status every 2 s as the runtime reports it.
WRAP = r'''
out=$1; shift
"$@" > "$out.log" 2>&1 &
p=$!
while kill -0 $p 2>/dev/null; do
  { date +%s; grep -E '^(VmHWM|VmRSS|RssAnon|RssFile|RssShmem|Threads):' /proc/$p/status; } 2>/dev/null | tr -s ' \t\n' ' ' >> "$out.status"
  echo >> "$out.status"
  sleep 2
done
wait $p
code=$?
echo $code > "$out.exit"
sleep 4
exit $code
'''


def sh(*args, **kw):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kw).stdout.strip()


def cgroup_of(pid, name):
    full = sh("docker", "inspect", "-f", "{{.Id}}", name)
    cands = []
    for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
        if line.startswith("0::"):
            p = Path("/sys/fs/cgroup") / line[3:].lstrip("/")
            while p != Path("/sys/fs/cgroup"):
                cands.append(p)
                p = p.parent
    cands += [Path(f"/sys/fs/cgroup/system.slice/docker-{full}.scope"),
              Path(f"/sys/fs/cgroup/docker/{full}")]
    for p in cands:
        try:
            if int((p / "memory.max").read_text()) == LIMIT:
                return p
        except (OSError, ValueError):
            pass
    raise RuntimeError(f"no cgroup with memory.max {LIMIT} for {name} (pid {pid}): {cands}")


def sample(cg):
    s = {}
    for line in (cg / "memory.stat").read_text().splitlines():
        k, v = line.split()
        if k in KEYS:
            s[k] = int(v)
    s["current"] = int((cg / "memory.current").read_text())
    s["swap"] = int((cg / "memory.swap.current").read_text())
    for f, k in (("memory.peak", "peak"), ("memory.swap.peak", "swap_peak")):
        try:
            s[k] = int((cg / f).read_text())
        except (OSError, ValueError):
            pass
    s["demand"] = s.get("anon", 0) + s.get("shmem", 0) + s["swap"]
    return s


def modules_of(env_dir, module):
    if not module.startswith("@"):
        return [module]
    first, last = module[1:].split("..")
    d = Path(env_dir) / "lib/lean/FormalConjectures/ErdosProblems"
    names = sorted((p.name[:-len(".olean")] for p in d.glob("*.olean")),
                   key=lambda n: n.encode())
    return [f"FormalConjectures.ErdosProblems.«{n}»" for n in names
            if first.encode() <= n.encode() <= last.encode()]


def maps(cg):
    """The most memory mappings any process of the cgroup has, and that process's name."""
    most = (0, "")
    try:
        pids = (cg / "cgroup.procs").read_text().split()
    except OSError:
        return most
    for pid in pids:
        try:
            with open(f"/proc/{pid}/maps", "rb") as f:
                n = sum(1 for _ in f)
            name = Path(f"/proc/{pid}/comm").read_text().strip()
        except OSError:
            continue
        most = max(most, (n, name))
    return most


def run(out, image, env_dir, env_id, case, i):
    runtime, kernel, module = case.split(":", 2)
    modules = modules_of(env_dir, module)
    print(f"  {len(modules)} modules: {' '.join(m.rsplit('.', 1)[1] for m in modules)}", flush=True)
    name = f"m{i}"
    tag = f"{i:02d}-{runtime}-{kernel}"
    tmp = out / f"tmp-{tag}"
    tmp.mkdir()
    os.chmod(tmp, 0o777)
    io = out / f"io-{tag}"
    io.mkdir()
    os.chmod(io, 0o777)
    lp = f"/opt/env/{env_id}/lib/lean:/opt/lean/v4.33.1/lib/lean"
    argv = ["docker", "run", "-d", "--name", name, "--runtime", runtime,
            "--network", "none", "--user", "65534:65534", "--read-only",
            "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
            "--memory", str(LIMIT), "--memory-swap", "-1", "--cpus", "2",
            "--ulimit", "nofile=1048576:1048576",
            "-v", f"{env_dir}:/opt/env/{env_id}:ro", "-v", f"{tmp}:/tmp", "-v", f"{io}:/io",
            "-w", "/tmp",
            "-e", "PATH=/opt/lean/v4.33.1/bin:/usr/bin:/bin", "-e", f"LEAN_PATH={lp}",
            "-e", "LEAN_SYSROOT=/opt/lean/v4.33.1", "-e", "LEAN_ABORT_ON_PANIC=1",
            "-e", "LANG=C.UTF-8", "-e", "HOME=/tmp",
            "--entrypoint", "/bin/sh", image, "-c", WRAP, "wrap", "/io/k",
            *KERNELS[kernel], *modules]
    t0 = time.monotonic()
    sh(*argv)
    pid = int(sh("docker", "inspect", "-f", "{{.State.Pid}}", name))
    cg = cgroup_of(pid, name)
    peak = {}
    series = []
    last_print = -10.0
    last_maps = -10.0
    vmas = (0, "")
    most_vmas = (0, "")
    timed_out = False
    while True:
        try:
            s = sample(cg)
        except OSError:
            break
        t = time.monotonic() - t0
        if t - last_maps >= 3:
            last_maps = t
            vmas = maps(cg)
            most_vmas = max(most_vmas, vmas)
        for k, v in s.items():
            peak[k] = max(peak.get(k, 0), v)
        series.append({"t": round(t, 1), **s})
        if t - last_print >= 10:
            last_print = t
            print(f"  {tag} t={t:6.0f}s demand={s['demand']/GIB:6.2f} anon={s.get('anon',0)/GIB:5.2f} "
                  f"shmem={s.get('shmem',0)/GIB:5.2f} swap={s['swap']/GIB:5.2f} "
                  f"file={s.get('file',0)/GIB:5.2f} kernel={s.get('kernel',0)/GIB:5.2f} "
                  f"current={s['current']/GIB:5.2f} maps={vmas[0]} ({vmas[1]})", flush=True)
        if sh("docker", "inspect", "-f", "{{.State.Running}}", name) != "true":
            break
        if t > SECONDS:
            timed_out = True
            subprocess.run(["docker", "kill", name], capture_output=True)
            break
        time.sleep(0.5)
    wall = time.monotonic() - t0
    subprocess.run(["docker", "wait", name], capture_output=True)
    code = sh("docker", "inspect", "-f", "{{.State.ExitCode}}", name)
    subprocess.run(["docker", "rm", "-f", name], capture_output=True)
    status = (io / "k.status").read_text().splitlines() if (io / "k.status").exists() else []
    log = (io / "k.log").read_text(errors="replace")[-1500:] if (io / "k.log").exists() else ""
    kexit = (io / "k.exit").read_text().strip() if (io / "k.exit").exists() else None
    r = {"case": case, "runtime": runtime, "kernel": kernel, "module": module,
         "modules": len(modules),
         "container_exit": int(code), "kernel_exit": kexit, "timed_out": timed_out,
         "wall_s": round(wall, 1), "cgroup": str(cg), "max_maps": most_vmas[0],
         "max_maps_process": most_vmas[1],
         "max_map_count": int(Path("/proc/sys/vm/max_map_count").read_text()),
         "peak_gib": {k: round(v / GIB, 3) for k, v in sorted(peak.items())},
         "last_status": status[-1] if status else None, "log_tail": log}
    (out / f"series-{tag}.json").write_text(json.dumps(series))
    print(json.dumps(r, ensure_ascii=False), flush=True)
    return r


def main():
    out, image, env_dir, env_id, *cases = sys.argv[1:]
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    results = []
    for i, case in enumerate(cases):
        print(f"== {case}", flush=True)
        try:
            results.append(run(out, image, env_dir, env_id, case, i))
        except Exception as e:  # one case's failure is a result too
            print(f"case {case} failed: {e}", flush=True)
            results.append({"case": case, "error": str(e)})
    (out / "results.json").write_text(json.dumps(results, ensure_ascii=False, indent=1))
    lines = ["| Case | Modules | Exit | Wall s | anon+shmem+swap GiB | anon | shmem | file | kernel | memory.peak | Most maps (process) | max_map_count |",
             "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"]
    for r in results:
        if "error" in r:
            lines.append(f"| {r['case']} | | error: {r['error'][:80]} | | | | | | | | | |")
            continue
        p = r["peak_gib"]
        lines.append(f"| {r['case']} | {r['modules']} | {r['kernel_exit']}/{r['container_exit']}{' timeout' if r['timed_out'] else ''} "
                     f"| {r['wall_s']} | {p.get('demand')} | {p.get('anon')} | {p.get('shmem')} | {p.get('file')} "
                     f"| {p.get('kernel')} | {p.get('peak')} | {r['max_maps']} ({r['max_maps_process']}) | {r['max_map_count']} |")
    table = "\n".join(lines)
    print(table)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            f.write(table + "\n")


if __name__ == "__main__":
    main()
