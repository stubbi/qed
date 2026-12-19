#!/usr/bin/env python3
"""Measure a counted kernel step that replays 1, 3 and 6 modules: one process per module (before
ADR 0026) against one process for all of them (after), natively and in one runsc sandbox.

    python3 measure.py --toolchain /opt/lean/v4.33.1 \\
        --before-leanchecker <qed-leanchecker> --after-leanchecker <qed-leanchecker> \\
        --before-lean4lean <qed-lean4lean> --after-lean4lean <qed-lean4lean> \\
        [--runsc <runsc>] [--runs 3] [--out results.jsonl]

Build the binaries with `deploy/lean/build.sh leanprover/lean4:v4.33.1 <out> <lean4export at
15f6055>` (qed-leanchecker) and the lean4lean steps of `deploy/verify/Dockerfile` at lean4lean
61ff34d (qed-lean4lean): the before builds at the commit before ADR 0026 (2125eba), the after
builds at a commit with it. The modules in modules/ import `Lean.Meta` (1,520 modules), which
fits a machine whose open-file limit is 20,000 under runsc; `import Lean` does not. They are
compiled into a temporary directory first.

All processes of a step run in one sandbox, as in a step pod, with the toolchain, the modules and
each binary's directory mounted read-only. Each line of the output is one step; the table at the
end is the median of the runs, of wall time and of the peak RSS of the step's largest process.
"""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SETS = [["QedB1"], ["QedB1", "QedB2", "QedS3"], ["QedB1", "QedB2", "QedB3", "QedB4", "QedB5", "QedS6"]]
ORDER = ["QedB1", "QedB2", "QedB3", "QedB4", "QedB5", "QedS3", "QedS6"]


def compile_modules(toolchain: Path, out: Path) -> None:
    env = {"PATH": f"{toolchain}/bin:/usr/bin:/bin", "LEAN_PATH": str(out)}
    for m in ORDER:
        subprocess.run(
            [f"{toolchain}/bin/lean", "-R", str(HERE / "modules"), "-o", str(out / f"{m}.olean"),
             str(HERE / "modules" / f"{m}.lean")],
            env=env, check=True)


def step(args, where: str, binary: str, modules: list[str], per_module: bool, olean: Path) -> dict:
    if per_module:
        command = []
        for m in modules:
            command += [binary, m, "--"]
        command = command[:-1]
    else:
        command = [binary, *modules]
    argv = [sys.executable if where == "native" else "/usr/bin/env", *([] if where == "native" else ["python3"]),
            str(HERE / "wrap.py"), *command]
    env = {"PATH": f"{args.toolchain}/bin:/usr/bin:/bin", "LEAN_PATH": f"{args.toolchain}/lib/lean:{olean}",
           "LEAN_SYSROOT": str(args.toolchain), "LANG": "C.UTF-8"}
    t = time.time()
    if where == "native":
        p = subprocess.run(argv, env=env, cwd="/tmp", capture_output=True)
    else:
        with tempfile.TemporaryDirectory() as bundle:
            mounts = [{"destination": "/proc", "type": "proc", "source": "proc"},
                      {"destination": "/tmp", "type": "tmpfs", "source": "tmpfs"}]
            for d in sorted({str(args.toolchain), str(olean), str(HERE), str(Path(binary).parent)}):
                mounts.append({"destination": d, "type": "bind", "source": d, "options": ["rbind", "ro"]})
            spec = {"ociVersion": "1.0.0",
                    "process": {"user": {"uid": 0, "gid": 0}, "args": argv, "cwd": "/",
                                "rlimits": [{"type": "RLIMIT_NOFILE", "hard": 1048576, "soft": 1048576}],
                                "env": [f"{k}={v}" for k, v in env.items()]},
                    "root": {"path": "/", "readonly": True}, "hostname": "step", "mounts": mounts,
                    "linux": {"namespaces": [{"type": t} for t in ("pid", "ipc", "uts", "mount")]}}
            Path(bundle, "config.json").write_text(json.dumps(spec))
            name = f"kernel-replay-{os.getpid()}-{int(time.time() * 1000)}"
            p = subprocess.run([args.runsc, "--network=none", "--ignore-cgroups", "run", "--bundle", bundle, name],
                               capture_output=True)
            subprocess.run([args.runsc, "delete", "-force", name], capture_output=True)
    lines = p.stdout.decode().strip().splitlines()
    result = json.loads(lines[-1]) if lines else {"runs": []}
    if p.returncode or any(r["exit"] for r in result["runs"]):
        raise SystemExit(f"{where} {binary} {modules}: {(p.stdout + p.stderr).decode(errors='replace')[-600:]}")
    result.update({"where": where, "mode": "per-module" if per_module else "one", "binary": binary,
                   "modules": len(modules), "host_wall_s": round(time.time() - t, 2)})
    return result


def main() -> None:
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--toolchain", type=Path, required=True)
    for name in ("before-leanchecker", "after-leanchecker", "before-lean4lean", "after-lean4lean"):
        a.add_argument(f"--{name}", required=True)
    a.add_argument("--runsc")
    a.add_argument("--runs", type=int, default=3)
    a.add_argument("--out", type=Path, default=Path("results.jsonl"))
    args = a.parse_args()
    olean = Path(tempfile.mkdtemp(prefix="kernel-replay-"))
    try:
        compile_modules(args.toolchain, olean)
        kernels = [("qed-leanchecker", args.before_leanchecker, args.after_leanchecker),
                   ("qed-lean4lean", args.before_lean4lean, args.after_lean4lean)]
        rows = []
        with args.out.open("w") as out:
            for where in ["native"] + (["runsc"] if args.runsc else []):
                for modules in SETS:
                    for _ in range(args.runs):
                        for kernel, before, after in kernels:
                            for binary, per_module in ((before, True), (after, False)):
                                r = step(args, where, binary, modules, per_module, olean)
                                r["kernel"] = kernel
                                rows.append(r)
                                out.write(json.dumps(r) + "\n")
                                out.flush()
        print("| Where | Kernel | Modules | Before | After | Peak RSS before | Peak RSS after |")
        print("| --- | --- | --- | --- | --- | --- | --- |")
        for where in ["native"] + (["runsc"] if args.runsc else []):
            for kernel, _, _ in kernels:
                for modules in SETS:
                    cell = {}
                    for mode in ("per-module", "one"):
                        rs = [r for r in rows if (r["where"], r["kernel"], r["modules"], r["mode"])
                              == (where, kernel, len(modules), mode)]
                        cell[mode] = (statistics.median(r["total_s"] for r in rs),
                                      statistics.median(max(x["maxrss_mib"] for x in r["runs"]) for r in rs))
                    b, o = cell["per-module"], cell["one"]
                    print(f"| {where} | `{kernel}` | {len(modules)} | {b[0]:.1f} s | {o[0]:.1f} s "
                          f"| {b[1]:,.0f} MiB | {o[1]:,.0f} MiB |")
    finally:
        shutil.rmtree(olean)


if __name__ == "__main__":
    main()
