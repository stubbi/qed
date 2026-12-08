#!/usr/bin/env python3
"""Qualify ADR 0026 with QED's pinned, source-built library image on Linux amd64.

Run on a dedicated local Docker host with cgroup v2 (memory.peak), runc and
gVisor registered as runsc. See qualification.md for image inputs and limits.
"""

import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "gvisor-imports"))
from fd_evidence import runtime_limits_ok
ENV_ID = "v4.33.1-fc-9097e2f9"
ENV_ROOT = f"/opt/env/{ENV_ID}"
TOOLCHAIN = "/opt/lean/v4.33.1"
DESCRIPTOR = "/opt/qed/environments/env-v4.33.1-core.json"
KERNELS = {
    "leanchecker": "/opt/qed-export/v4.33.1/bin/qed-leanchecker",
    "lean4lean": "/opt/lean4lean/v4.33.1/bin/qed-lean4lean",
}
MEMORY = 10 * 2**30
CPUS = 2
# Preserve the existing before/after evidence names. The candidate's default-off invocation
# uses the same image as shared mode, but starts one process per module just like production.
MODE_IMAGES = {"before": "before", "candidate-per-module": "after", "after": "after"}
MODES = tuple(MODE_IMAGES)
NOFILE = 1048576
# The exact parts named by the failed broad-import replay of run 47984892749.
FD_FAILURE_FILES = tuple(
    "workspace/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/Geometry/RingedSpace/" + suffix
    for suffix in ("Stalks.olean", "Stalks.olean.server", "PresheafedSpace.ir")
)
CASES = {
    "overlap-one": ["QBenchB1"],
    "overlap-seven": [f"QBenchB{i}" for i in range(1, 7)] + ["QBenchS7"],
    "independent": ["QBenchNumber", "QBenchAnalysis", "QBenchGraphs"],
}


def pinned(ref):
    # A local, content-addressed image ID is useful for a candidate built with
    # scripts/build-image.sh ... load. A registry tag is never accepted.
    if not re.fullmatch(r"(?:[^@\s]+@)?sha256:[0-9a-f]{64}", ref):
        raise ValueError(f"image must be pinned by digest or local image ID: {ref}")
    return ref


def sources():
    result = {}
    for i in range(1, 7):
        name = f"QBenchB{i}"
        result[name] = f"import Mathlib\n\ntheorem {name}.t : {i} + 1 = {i + 1} := by decide\n"
    result["QBenchS7"] = "".join(f"import QBenchB{i}\n" for i in range(1, 7))
    conjunction = " ∧ ".join(f"{i} + 1 = {i + 1}" for i in range(1, 7))
    proofs = ", ".join(f"QBenchB{i}.t" for i in range(1, 7))
    result["QBenchS7"] += f"\ntheorem QBenchS7.t : {conjunction} := ⟨{proofs}⟩\n"
    imports = {
        "QBenchNumber": "Mathlib.NumberTheory.SumFourSquares",
        "QBenchAnalysis": "Mathlib.Analysis.Calculus.MeanValue",
        "QBenchGraphs": "Mathlib.Combinatorics.SimpleGraph.DegreeSum",
    }
    for name, root in imports.items():
        result[name] = f"import {root}\n\ntheorem {name}.t : 1 + 1 = 2 := by decide\n"
    return result


def docker(*args, **kwargs):
    return subprocess.run(["docker", *map(str, args)], check=True, text=True,
                          timeout=kwargs.pop("timeout", 120), **kwargs)


def output(*args):
    return docker(*args, capture_output=True).stdout.strip()


def image_info(ref):
    pinned(ref)
    if "@" in ref:
        docker("pull", "--platform", "linux/amd64", ref, timeout=3600)
    meta = json.loads(output("image", "inspect", ref))[0]
    if (meta["Os"], meta["Architecture"]) != ("linux", "amd64"):
        raise ValueError(f"{ref} is not a Linux amd64 image")
    labels = meta["Config"].get("Labels") or {}
    rev = labels.get("org.opencontainers.image.revision", "")
    if not re.fullmatch(r"[0-9a-f]{40}", rev):
        raise ValueError(f"{ref} has no full QED revision label")
    return {"ref": ref, "id": meta["Id"], "revision": rev, "labels": labels}


def extract_library(image, directory):
    container = output("create", "--entrypoint", "/bin/true", image)
    try:
        docker("cp", f"{container}:{ENV_ROOT}/.", directory, timeout=3600)
    finally:
        docker("rm", container)
    descriptor = json.loads((directory / "library.json").read_text())
    recipe = HERE.parents[2] / "deploy/environments" / ENV_ID
    pins = dict(line.split() for line in (recipe / "pins.tsv").read_text().splitlines())
    fc = re.search(r"^FC_COMMIT=([0-9a-f]{40})$", (recipe / "inputs.sh").read_text(), re.M)
    pins["formal_conjectures"] = fc[1]
    if (descriptor["schema"], descriptor["id"], descriptor["toolchain"], descriptor["packages"]) != (
        "qed.library/v1", ENV_ID, "leanprover/lean4:v4.33.1", pins
    ):
        raise ValueError("library descriptor does not match QED's reviewed source recipe")
    for rel in descriptor["lean_path"]:
        if not re.fullmatch(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*", rel):
            raise ValueError("library has an invalid LEAN_PATH")
        path = (directory / rel).resolve()
        if not path.is_relative_to(directory.resolve()) or not path.is_dir():
            raise ValueError(f"missing library directory {rel}")
    if not descriptor["lean_path"]:
        raise ValueError("empty library LEAN_PATH")
    return descriptor


def sandbox(runtime):
    return ["--runtime", runtime, "--platform", "linux/amd64", "--network", "none",
            "--cpus", str(CPUS), "--memory", str(MEMORY), "--memory-swap", str(MEMORY),
            "--ulimit", f"nofile={NOFILE}:{NOFILE}",
            "--user", "65534:65534", "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges", "--read-only",
            "--tmpfs", "/tmp:rw,size=4g", "--workdir", "/tmp"]


def binds(library, work, lean_path, writable=False):
    return ["-v", f"{library}:{ENV_ROOT}:ro", "-v", f"{work}:/bench:{'rw' if writable else 'ro'}",
            "-e", f"LEAN_PATH={lean_path}", "-e", f"LEAN_SYSROOT={TOOLCHAIN}",
            "-e", f"PATH={TOOLCHAIN}/bin:/usr/bin:/bin", "-e", "HOME=/tmp",
            "-e", "LEAN_ABORT_ON_PANIC=1", "-e", "LANG=C.UTF-8"]


def kernel_info(image, mode, library, work, lean_path, descriptor):
    base = ["run", "--rm", *sandbox("runc"), *binds(library, work, lean_path)]
    info = json.loads(output(*base, "--entrypoint", "/bin/cat", image, DESCRIPTOR))
    for binary in KERNELS.values():
        kernel = next(k for k in info["kernels"] if k["argv"][0] == binary)
        if kernel.get("shared_module_imports", False) != (mode == "after"):
            raise ValueError(f"{image}: {binary} has the wrong shared import capability for {mode}")
    githash = output(*base, "--entrypoint", f"{TOOLCHAIN}/bin/lean", image, "--githash")
    if githash != descriptor["lean_githash"]:
        raise ValueError(f"{image} toolchain does not match the library image")
    return dict(line.split()[::-1] for line in
                output(*base, "--entrypoint", "/usr/bin/sha256sum", image, *KERNELS.values()).splitlines())


def cgroup_sample(path):
    """Read the enforcing container cgroup, not guest RSS or Docker's working set."""
    quota, period = (path / "cpu.max").read_text().split()
    if quota == "max" or int(quota) != CPUS * int(period):
        raise ValueError(f"{path}: not a {CPUS}-CPU cgroup")
    if (path / "memory.max").read_text().strip() != str(MEMORY):
        raise ValueError(f"{path}: not a 10 GiB cgroup")
    if (path / "memory.swap.max").read_text().strip() != "0":
        raise ValueError(f"{path}: swap is not disabled")
    events = dict(line.split() for line in (path / "memory.events").read_text().splitlines())
    return {"cgroup_path": str(path), "cpu_max": f"{quota} {period}",
            "memory_max_bytes": MEMORY, "memory_swap_max_bytes": 0,
            "memory_peak_bytes": int((path / "memory.peak").read_text()),
            "oom": int(events["oom"]), "oom_kill": int(events["oom_kill"])}


def container_cgroup(pid, container):
    for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
        if line.startswith("0::"):
            path = Path("/sys/fs/cgroup") / line[3:].lstrip("/")
            # The enforcing cgroup can be a parent of the runtime PID, but it
            # must belong to this container, never the runner or Docker daemon.
            for p in (path, *path.parents):
                if container in p.name or container[:12] == p.name:
                    cgroup_sample(p)
                    return p
    raise ValueError(f"cannot locate container {container}'s enforcing cgroup")


def command_for(binary, modules, mode):
    if mode not in MODES:
        raise ValueError(f"unknown replay mode: {mode}")
    if mode == "after":
        return [binary, "-v", *modules]
    command = []
    for index, module in enumerate(modules):
        if index:
            command.append("--")
        command.extend([binary, "-v", module])
    return command


def assess(modules, log, processes, exit_code, sample, mode, oom_killed):
    if mode not in MODES:
        raise ValueError(f"unknown replay mode: {mode}")
    replayed = re.findall(r"^replaying (\S+)\s*$", log, re.M)
    counts = [int(n) for n in re.findall(r"^checked (\d+) declarations$", log, re.M)]
    # Both binaries' targetModules is built with List.insert (ADR 0026). In shared mode
    # the distinct exact module names of these fixtures replay in reverse argument order.
    # A singleton loop must replay each module in the original input order.
    expected = list(reversed(modules)) if mode == "after" else modules
    complete = replayed == expected
    expected_processes = 1 if mode == "after" else len(modules)
    qualified = bool(
        exit_code == 0 and len(processes) == expected_processes
        and all(p["exit"] == 0 and p["rss_kib"] > 0 for p in processes)
        and complete and sample is not None
        and 0 < sample["memory_peak_bytes"] <= MEMORY
        and sample["oom"] == 0 and sample["oom_kill"] == 0 and not oom_killed
    )
    return {"qualified": qualified, "replayed": replayed,
            "checked_declarations": sum(counts) if counts else None,
            "declaration_counts": counts,
            "peak_rss_kib": max((p["rss_kib"] for p in processes), default=None),
            "process_wall_s": sum(p["wall_s"] for p in processes)}


def guest_nofile(path):
    try:
        soft, hard = map(int, path.read_text().split())
    except (OSError, ValueError):
        return None
    return {"soft": soft, "hard": hard}


def file_probe_matches(expected, status, stdout):
    try:
        got = {path.strip(): digest for digest, path in
               (line.split(maxsplit=1) for line in stdout.splitlines())}
    except ValueError:
        return False
    return status == 0 and bool(expected) and got == expected


def probe_library_files(image, runtimes, library, work, lean_path, report):
    """Compare named immutable host files to fresh native and gVisor mounts."""
    expected = {}
    missing = []
    paths = [f"{ENV_ROOT}/{rel}" for rel in FD_FAILURE_FILES]
    for rel, mounted in zip(FD_FAILURE_FILES, paths):
        try:
            expected[mounted] = hashlib.sha256((library / rel).read_bytes()).hexdigest()
        except OSError as exc:
            missing.append(str(exc))
    result = {"host_sha256": expected, "host_errors": missing, "runtimes": {}}
    for runtime in runtimes:
        command = ["docker", "run", "--rm", *sandbox(runtime),
                   *binds(library, work, lean_path), "--entrypoint", "/usr/bin/sha256sum", image, *paths]
        try:
            p = subprocess.run(command, capture_output=True, text=True, timeout=120)
            result["runtimes"][runtime] = {
                "exit": p.returncode, "stdout": p.stdout, "stderr": p.stderr,
                "matched": not missing and file_probe_matches(expected, p.returncode, p.stdout),
            }
        except (OSError, subprocess.SubprocessError) as exc:
            result["runtimes"][runtime] = {"error": str(exc), "matched": False}
    report.write_text(json.dumps(result, indent=2) + "\n")
    return not missing and all(r["matched"] for r in result["runtimes"].values())


def sample_host_fds(container, cgroup, sentry_pid):
    command = ["sudo", "-n", "python3", str(HERE.parent / "gvisor-imports/fd_evidence.py"),
               "--container", container, "--cgroup", str(cgroup), "--sentry-pid", str(sentry_pid)]
    try:
        result = subprocess.run(command, check=True, text=True, capture_output=True, timeout=15)
        return json.loads(result.stdout)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        return {"error": str(exc)}


def summarize_fds(samples):
    rows = [row for sample in samples for row in sample.get("processes", [])]
    roles = {row["role"] for row in rows}
    return {
        "samples": len(samples),
        "roles_not_observed": sorted({"shim", "sentry", "gofer"} - roles),
        "sampled_peak_open_fds": {
            role: max(row["open_fds"] for row in rows if row["role"] == role) for role in sorted(roles)
        },
        "limits_ok": all("error" not in sample for sample in samples)
                     and runtime_limits_ok(rows, NOFILE),
    }


def trial(image, runtime, mode, kernel, case, library, work, lean_path, result, timeout,
          fd_diagnostics=False):
    result.mkdir(mode=0o777)
    result.chmod(0o777)  # the image runs as nobody, even on a root-owned runner
    modules = CASES[case]
    binary = KERNELS[kernel]
    command = command_for(binary, modules, mode)
    # Hold the container briefly after the commands finish, so Docker has not
    # yet removed the cgroup when memory.peak is read. Result files are outside
    # the container. No kernel output is interpreted as resource evidence.
    shell = '(ulimit -Sn; ulimit -Hn) >/result/guest-nofile.txt || exit 125; ' \
            '/bench/wait4 "$@" >/result/timing.jsonl 2>/result/kernel.log; ' \
            'rc=$?; printf "%s\\n" "$rc" >/result/done.tmp; ' \
            'mv /result/done.tmp /result/done; sleep 120; exit "$rc"'
    container = output("create", *sandbox(runtime), *binds(library, work, lean_path),
                       "-v", f"{result}:/result:rw", "--entrypoint", "/bin/sh", image,
                       "-c", shell, "step", *command)
    start = time.monotonic()
    sample = None
    exact_peak = False
    state = {}
    error = None
    exit_code = None
    cgroup = None
    done = result / "done"
    fd_samples = []
    try:
        if output("inspect", "--format", "{{.HostConfig.Runtime}}", container) != runtime:
            raise ValueError("Docker selected a different runtime")
        docker("start", container)
        while time.monotonic() - start < timeout:
            state = json.loads(output("inspect", "--format", "{{json .State}}", container))
            if not state["Running"]:
                error = "container exited before the peak could be read"
                break
            try:
                if cgroup is None:
                    cgroup = container_cgroup(state["Pid"], container)
                sample = cgroup_sample(cgroup)
                if fd_diagnostics and (result / "guest-nofile.txt").exists():
                    fds = sample_host_fds(container, cgroup, state["Pid"])
                    fds["elapsed_s"] = time.monotonic() - start
                    fd_samples.append(fds)
                    with (result / "host-fd-samples.jsonl").open("a") as evidence:
                        evidence.write(json.dumps(fds) + "\n")
            except (OSError, ValueError) as exc:
                error = str(exc)
                # A cgroup may not yet be visible at the very first sample.
                if done.exists():
                    break
            if done.exists():
                exit_code = int(done.read_text())
                if cgroup is not None:
                    try:
                        sample = cgroup_sample(cgroup)
                        exact_peak = True
                    except (OSError, ValueError) as exc:
                        error = str(exc)
                break
            time.sleep(0.25)
        else:
            error = "step deadline expired"
    except (subprocess.SubprocessError, OSError, ValueError) as exc:
        error = str(exc)
    finally:
        elapsed = time.monotonic() - start
        docker("rm", "-f", container)
    lines = (result / "timing.jsonl").read_text().splitlines() if (result / "timing.jsonl").exists() else []
    processes = []
    for line in lines:
        try:
            processes.append(json.loads(line))
        except json.JSONDecodeError:
            # An interrupted write is not a completed process.
            pass
    log = (result / "kernel.log").read_text(errors="replace") if (result / "kernel.log").exists() else ""
    row = assess(modules, log, processes, exit_code, sample if exact_peak else None,
                 mode, state.get("OOMKilled", False))
    if kernel == "lean4lean":
        expected_counts = 1 if mode == "after" else len(modules)
        if len(row["declaration_counts"]) != expected_counts or not row["checked_declarations"]:
            row["qualified"] = False
    limits = guest_nofile(result / "guest-nofile.txt")
    row["guest_nofile"] = limits
    row["guest_nofile_ok"] = limits == {"soft": NOFILE, "hard": NOFILE}
    row["qualified"] = row["qualified"] and row["guest_nofile_ok"]
    if fd_diagnostics:
        row["host_fd_diagnostics"] = summarize_fds(fd_samples)
    oom = state.get("OOMKilled", False) or (sample and sample["oom_kill"] > 0)
    outcome = ("resource_fault" if oom else "deadline" if error == "step deadline expired"
               else "completed" if exit_code == 0 else "nonzero" if exit_code is not None
               else "interrupted")
    row.update(runtime=runtime, mode=mode, kernel=kernel, case=case, image=image,
               outcome=outcome,
               modules=modules, command=command, exit=exit_code, docker_state=state,
               cgroup=sample, cgroup_peak_complete=exact_peak,
               host_wall_s=elapsed, processes=processes,
               error=None if exact_peak else error)
    return row


def compare(rows):
    groups = collections.defaultdict(list)
    for row in rows:
        groups[(row["runtime"], row["kernel"], row["case"])].append(row)
    summary = []
    for (runtime, kernel, case), rs in groups.items():
        by_mode = {mode: [r for r in rs if r["mode"] == mode] for mode in MODES}
        repetitions = {r["repetition"] for r in by_mode["before"]}
        qualified = bool(repetitions and all(r["qualified"] and r["exit"] == 0 for r in rs)
                         and len(rs) == len(MODES) * len(repetitions)
                         and all(len(results) == len(repetitions)
                                 and repetitions == {r["repetition"] for r in results}
                                 for results in by_mode.values())
                         and len({r["checked_declarations"] for r in rs}) == 1)
        if qualified and kernel == "lean4lean":
            # Compare the per-module declaration counts for the two singleton loops,
            # and the total for each shared process. The loop order is already qualified.
            for repetition in repetitions:
                legacy, singleton, shared = [
                    next(r for r in by_mode[mode] if r["repetition"] == repetition)
                    for mode in MODES
                ]
                counts = legacy["declaration_counts"]
                if counts != singleton["declaration_counts"] or shared["declaration_counts"] != [sum(counts)]:
                    qualified = False
                    break
        part = {"runtime": runtime, "kernel": kernel, "case": case, "qualified": qualified}
        if qualified:
            for mode, results in by_mode.items():
                part[mode] = {
                    "wall_s_median": statistics.median(r["process_wall_s"] for r in results),
                    "rss_kib_max": max(r["peak_rss_kib"] for r in results),
                    "cgroup_peak_bytes_max": max(r["cgroup"]["memory_peak_bytes"] for r in results),
                }
        summary.append(part)
    return summary


def main():
    a = argparse.ArgumentParser(description=__doc__)
    a.add_argument("--library", required=True, help="ghcr.io/stubbi/qed-env@sha256:...")
    a.add_argument("--before", required=True, help="legacy verifier image digest or local image ID")
    a.add_argument("--after", required=True, help="shared verifier image digest or local image ID")
    a.add_argument("--runtime", choices=["runc", "runsc"], action="append",
                   help="repeat to select both; default: both")
    a.add_argument("--runs", type=int, default=3)
    a.add_argument("--timeout", type=int, default=1800, help="step deadline, seconds")
    a.add_argument("--out", type=Path, required=True, help="new evidence directory")
    a.add_argument("--fd-diagnostics", action="store_true",
                   help="check exact failing file hashes and sample host FDs in an untimed runsc replay")
    args = a.parse_args()
    for ref in (args.library, args.before, args.after):
        pinned(ref)
    if not args.library.startswith("ghcr.io/stubbi/qed-env@sha256:"):
        a.error("use the digest of QED's source-built library image")
    if not (1 <= args.runs <= 20 and 1 <= args.timeout <= 1800):
        a.error("runs must be 1 to 20 and timeout must be 1 to 1800 seconds")
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        a.error("use native Linux amd64, without CPU emulation")
    runtimes = list(dict.fromkeys(args.runtime or ["runc", "runsc"]))
    info = json.loads(output("info", "--format", "{{json .}}"))
    if info["CgroupVersion"] != "2" or not all(r in info["Runtimes"] for r in runtimes):
        a.error("the local Docker daemon needs cgroup v2 and every requested runtime")
    runtime_info = {r: info["Runtimes"][r] for r in runtimes}
    if "runsc" in runtimes:
        executable = runtime_info["runsc"].get("path", "")
        if not executable or Path(executable).name != "runsc":
            a.error("runsc must name the actual gVisor executable in Docker's runtime configuration")
        version = subprocess.run([executable, "--version"], check=True, capture_output=True,
                                 text=True, timeout=10).stdout.strip()
        if "runsc version" not in version:
            a.error("could not identify the gVisor version")
        runtime_info["runsc"]["version_output"] = version
    args.out = args.out.resolve()
    args.out.mkdir()
    images = {mode: image_info(ref) for mode, ref in
              (("library", args.library), ("before", args.before), ("after", args.after))}
    if images["before"]["id"] == images["after"]["id"]:
        a.error("before and after must be different verifier images")
    with tempfile.TemporaryDirectory(prefix="qed-kernel-qualification-") as temporary:
        root = Path(temporary)
        library, work = root / "library", root / "work"
        library.mkdir()
        work.mkdir(mode=0o777)
        work.chmod(0o777)
        descriptor = extract_library(args.library, library)
        lean_path = ":".join([f"{TOOLCHAIN}/lib/lean",
                              *(f"{ENV_ROOT}/{p}" for p in descriptor["lean_path"]), "/bench"])
        for mode in ("before", "after"):
            images[mode]["kernel_sha256"] = kernel_info(images[mode]["id"], mode, library, work,
                                                         lean_path, descriptor)
        subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-static",
                        str(HERE / "wait4.c"), "-o", str(work / "wait4")],
                       check=True, timeout=120)
        source_dir = args.out / "sources"
        source_dir.mkdir()
        for name, source in sources().items():
            (source_dir / f"{name}.lean").write_text(source)
            (work / f"{name}.lean").write_text(source)
        with (args.out / "compile.log").open("w") as log:
            docker("run", "--rm", *sandbox("runc"), *binds(library, work, lean_path, writable=True),
                   "--entrypoint", "/bin/sh", images["after"]["id"], "-ec",
                   'for m do lean -R /bench -o "/bench/$m.olean" "/bench/$m.lean"; done',
                   "compile", *sources(), stdout=log, stderr=subprocess.STDOUT, timeout=3600)
        olean = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in work.glob("*.olean")}
        if len(olean) != len(sources()):
            a.error("not every benchmark input compiled")
        manifest = {"images": images, "library": descriptor, "olean_sha256": olean,
                    "host": platform.uname()._asdict(), "docker": info["ServerVersion"],
                    "host_cpu_count": os.cpu_count(),
                    "host_cpu_model": next((line.split(":", 1)[1].strip() for line in
                                            Path("/proc/cpuinfo").read_text().splitlines()
                                            if line.startswith("model name")), None),
                    "runtimes": runtime_info,
                    "memory_limit_bytes": MEMORY, "cpu_limit": CPUS, "timeout_s": args.timeout,
                    "guest_nofile": NOFILE, "fd_diagnostics": args.fd_diagnostics,
                    "runs": args.runs, "cases": CASES, "mode_images": MODE_IMAGES}
        (args.out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
        files_ok = True
        if args.fd_diagnostics:
            files_ok = probe_library_files(images["before"]["id"], runtimes, library, work,
                                           lean_path, args.out / "fd-file-probe.json")
        rows = []
        with (args.out / "results.jsonl").open("w") as out:
            for runtime in runtimes:
                for case in CASES:
                    for kernel in KERNELS:
                        for repetition in range(args.runs):
                            # Rotate the three modes across repetitions. All see the same
                            # read-only compiled inputs; the candidate modes use one image.
                            offset = repetition % len(MODES)
                            for mode in MODES[offset:] + MODES[:offset]:
                                name = f"{runtime}-{case}-{kernel}-{repetition + 1}-{mode}"
                                row = trial(images[MODE_IMAGES[mode]]["id"], runtime, mode, kernel, case,
                                            library, work, lean_path, args.out / name, args.timeout)
                                row["repetition"] = repetition + 1
                                row["evidence_directory"] = name
                                rows.append(row)
                                out.write(json.dumps(row) + "\n")
                                out.flush()
                                print(f"{name}: qualified={row['qualified']}", flush=True)
        summary = compare(rows)
        (args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        print(json.dumps(summary, indent=2))
        diagnostics_ok = True
        if args.fd_diagnostics and "runsc" in runtimes:
            # Sample a broad legacy replay and a seven-module shared replay
            # separately. Host /proc iteration cannot affect measured timings.
            diagnostics = []
            for mode, kernel, case in (("before", "leanchecker", "overlap-one"),
                                       ("after", "lean4lean", "overlap-seven")):
                diagnostic = trial(images[mode]["id"], "runsc", mode, kernel, case,
                                   library, work, lean_path, args.out / f"fd-replay-{mode}",
                                   args.timeout, fd_diagnostics=True)
                diagnostics.append(diagnostic)
            (args.out / "fd-diagnostic.json").write_text(json.dumps(diagnostics, indent=2) + "\n")
            diagnostics_ok = all(r["qualified"] and r["host_fd_diagnostics"]["limits_ok"]
                                 for r in diagnostics)
        return 0 if files_ok and diagnostics_ok and all(r["qualified"] for r in summary) else 1


if __name__ == "__main__":
    raise SystemExit(main())
