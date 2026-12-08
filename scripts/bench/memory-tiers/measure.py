#!/usr/bin/env python3
"""Compare ordinary pair replay memory limits in sequential, fresh runsc containers."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
spec = importlib.util.spec_from_file_location(
    "linked_project_qualification", HERE.parent / "linked-project/qualify.py")
qualify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qualify)
# Use the same signed current verifier and repack; the experiment is the memory limit only.
profile = qualify.profile
MODULES = (profile.CHALLENGE, profile.SOLUTION)
TIER_GIB = (5, 10, 8, 5, 10)


def schedule():
    attempts = []
    for round_index, memory in enumerate(TIER_GIB, 1):
        for kernel in profile.KERNELS:
            prior = len(attempts)
            attempts.append({"round": round_index, "sequence": prior + 1,
                             "memory_gib": memory, "kernel": kernel,
                             "prior_kernel_attempts": prior,
                             "cache_order": ("first-replay-after-build" if prior == 0 else
                                             "after-prior-replay-attempts")})
    return attempts


def limited_trial(memory_gib, image, runtime, name, command, mounts, env, timer, result, timeout):
    # The imported profiler has a private module instance in this sequential process. Set its
    # limit for Docker creation, cgroup discovery, final sampling AND success checks together;
    # never overlap calls, and restore it even on error.
    previous = profile.MEMORY
    expected = memory_gib * 2**30
    profile.MEMORY = expected
    try:
        row = profile.trial(image, runtime, name, command, mounts, env, timer, result, timeout)
    except (OSError, subprocess.SubprocessError, ValueError, KeyError) as exc:
        row = {"step": name, "runtime": runtime, "command": command, "exit": None,
               "process": {}, "cgroup": None, "cgroup_peak_complete": False,
               "docker_oom_killed": False, "guest_nofile": None, "successful": False,
               "error": str(exc), "evidence_directory": str(result)}
    finally:
        profile.MEMORY = previous
    row["enforcing_memory_limit_confirmed"] = (row.get("cgroup") or {}).get("memory_max_bytes") == expected
    if row["successful"] and not row["enforcing_memory_limit_confirmed"]:
        row.update(successful=False, error="enforcing cgroup limit disagrees with the requested tier")
    row["requested_memory_bytes"] = expected
    row["requested_swap_bytes"] = 0
    row["requested_cpus"] = profile.CPUS
    # The profiler's legacy error text names 10 GiB even when a different limit is selected.
    if row.get("error") == "not an enforcing 10 GiB cgroup":
        row["error"] = f"not an enforcing {memory_gib} GiB cgroup"
    return row


def disposition(row):
    sample = row.get("cgroup") or {}
    if row.get("docker_oom_killed") or sample.get("oom_kill", 0) > 0:
        return "oom-killed"
    if sample.get("oom", 0) > 0:
        return "oom-event"
    if row.get("successful"):
        return "passed"
    # A nonzero exit without an OOM observation does not prove exhaustion or rejection.
    if (row.get("exit") not in (0, None) and row.get("cgroup_peak_complete")
            and (row.get("process") or {}).get("exit") == row["exit"]
            and row.get("guest_nofile") == [profile.NOFILE, profile.NOFILE]):
        return "failed"
    return "no-verdict"


def record_logs(row, result):
    row["logs"] = {}
    try:
        for name in ("stdout", "stderr"):
            path = result / name
            if path.is_file():
                row["logs"][name] = profile.hash_file(path)
            elif row["successful"]:
                raise ValueError(f"missing kernel log: {name}")
    except (OSError, ValueError) as exc:
        row.update(successful=False, error=str(exc))


def write_row(report, row):
    row["disposition"] = disposition(row)
    report.write(json.dumps(row) + "\n")
    report.flush()
    print(f"{row.get('step')}: {row['disposition']}, requested={row['requested_memory_bytes']}, "
          f"exit={row.get('exit')}, peak={(row.get('cgroup') or {}).get('memory_peak_bytes')}, "
          f"wall={row.get('process', {}).get('wall_s')}", flush=True)


def run_experiment(image, library, desc, timer, work, out, report, timeout):
    inputs, sealed = work / "input", work / "sealed"
    inputs.mkdir()
    sealed.mkdir()
    sources = {}
    for module, text in profile.sources().items():
        path = inputs / f"{module}.lean"
        path.write_text(text)
        sources[module] = profile.hash_file(path)
    env = {"PATH": f"{profile.TOOLCHAIN}/bin:/usr/bin:/bin", "LEAN_SYSROOT": profile.TOOLCHAIN,
           "LEAN_ABORT_ON_PANIC": "1", "HOME": "/tmp", "LANG": "C.UTF-8"}
    libpath = profile.lean_path(desc["lean_path"])
    base = [(library, profile.ENV_ROOT)]
    prepared = {}
    # Prepare the exact same ordinary broad pair once. Do not treat a build failure as
    # any of the planned lower-tier replay attempts.
    for module in MODULES:
        result = out / f"build-{module}"
        name = f"build:{module}"
        row = limited_trial(10, image, "runsc", name,
                            [f"{profile.TOOLCHAIN}/bin/lean", "-R", "/bench/input",
                             "-o", "/result/out.olean", f"/bench/input/{module}.lean"],
                            base + [(inputs, "/bench/input"), (sealed, "/bench/sealed")],
                            dict(env, LEAN_PATH=libpath + ":/bench/sealed"), timer, result, timeout)
        row["input_source"] = sources[module]
        if row["successful"]:
            try:
                shutil.copyfile(result / "out.olean", sealed / f"{module}.olean")
                prepared[module] = profile.hash_file(sealed / f"{module}.olean")
                if not prepared[module]["bytes"]:
                    raise ValueError("empty compiled module")
                row["module"] = prepared[module]
            except (OSError, ValueError) as exc:
                row.update(successful=False, error=str(exc))
        record_logs(row, result)
        write_row(report, row)
        if not row["successful"]:
            return [], prepared
    mounts = base + [(sealed, "/bench/sealed")]
    replay_env = dict(env, LEAN_PATH=libpath + ":/bench/sealed")
    result = out / "check-modules"
    row = limited_trial(10, image, "runsc", "check:modules",
                        [profile.MODCHECK, *MODULES], mounts, replay_env, timer, result, timeout)
    row["module_inputs"] = prepared
    record_logs(row, result)
    write_row(report, row)
    if not row["successful"]:
        return [], prepared
    rows = []
    for attempt in schedule():
        name, memory = attempt["kernel"], attempt["memory_gib"]
        result = out / f'{attempt["sequence"]:02d}-{name.replace(":", "-")}-{memory}g'
        binary = profile.KERNELS[name]
        # The established pair profiler uses a separate kernel process for each module.
        # Keep its verbose replay command identical at every memory tier.
        command = ["/bin/sh", "-ec", 'tool=$1; shift; for m do "$tool" -v "$m"; done',
                   "replay", binary, *MODULES]
        row = limited_trial(memory, image, "runsc", name, command, mounts, replay_env,
                            timer, result, timeout)
        row.update(attempt, module_inputs=prepared, module_order=list(MODULES))
        try:
            if {m: profile.hash_file(sealed / f"{m}.olean") for m in MODULES} != prepared:
                raise ValueError("compiled module inputs changed")
        except (OSError, ValueError) as exc:
            row.update(successful=False, error=str(exc))
        record_logs(row, result)
        write_row(report, row)
        rows.append(row)
    return rows, prepared


def summarize(rows, prepared):
    planned = schedule()
    complete = (len(rows) == len(planned)
                and all(r["disposition"] != "no-verdict" for r in rows))
    passed = {}
    observed = {}
    for gib in sorted(set(TIER_GIB)):
        selected = [r for r in rows if r["memory_gib"] == gib]
        expected = sum(p["memory_gib"] == gib for p in planned)
        passed[str(gib)] = (len(selected) == expected
                            and all(r["disposition"] == "passed" for r in selected))
        observed[str(gib)] = {kind: sum(r["disposition"] == kind for r in selected)
                              for kind in ("passed", "oom-killed", "oom-event", "failed", "no-verdict")}
    return {"all_attempts_observed": complete, "tier_all_passed": passed,
            "tier_dispositions": observed, "planned_kernel_attempts": len(planned),
            "recorded_kernel_attempts": len(rows), "compiled_modules": prepared}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=600)
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64" or len(os.sched_getaffinity(0)) < 2:
        parser.error("requires Linux amd64 and two available CPUs")
    if not 1 <= args.timeout <= 1800:
        parser.error("timeout must be 1–1800 seconds")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True).strip():
        parser.error("run from a clean checkout")
    info = json.loads(profile.output("info", "--format", "{{json .}}"))
    runtime = info["Runtimes"].get("runsc") or {}
    if (info["CgroupVersion"] != "2" or Path(runtime.get("path", "")).name != "runsc"
            or "--fdlimit=1048576" not in runtime.get("runtimeArgs", [])):
        parser.error("Docker needs cgroup v2 and pinned runsc with finite host FD limits")
    version = subprocess.run([runtime["path"], "--version"], check=True, capture_output=True,
                             text=True, timeout=10).stdout.strip()
    if "20261012.0" not in version:
        parser.error("use pinned gVisor release 20261012.0")
    out = args.out.resolve()
    out.mkdir()
    images = {"verify": profile.signed_image(qualify.VERIFY, "qed-verify", qualify.VERIFY_COMMIT, out),
              "library": profile.signed_image(qualify.LIBRARY, "qed-env", qualify.LIBRARY_COMMIT, out,
                                             qualify.LIBRARY_BUILD_COMMIT)}
    with tempfile.TemporaryDirectory(prefix="qed-memory-tiers-") as tmp:
        work = Path(tmp)
        library = work / "library"
        library.mkdir()
        desc = profile.extract_library(images["library"]["id"], library)
        if (desc["lean_path"], desc["packages_dir"]) != (["lib/lean"], "workspace/.lake/packages"):
            raise ValueError("expected the exact qualified repack layout")
        got = profile.output("run", "--rm", *profile.sandbox("runc"), "--entrypoint",
                             f"{profile.TOOLCHAIN}/bin/lean", images["verify"]["id"], "--githash")
        if got != desc["lean_githash"]:
            raise ValueError("verifier's Lean hash differs from the source-built library")
        core = json.loads(profile.output("run", "--rm", *profile.sandbox("runc"), "--entrypoint",
                                        "/bin/cat", images["verify"]["id"],
                                        "/opt/qed/environments/env-v4.33.1-core.json"))
        counted_kernels = [k for k in core["kernels"] if k["counts"]]
        counted = {f"kernel:{k['name']}": k["argv"][0] for k in counted_kernels}
        if (counted != profile.KERNELS or len(counted_kernels) != len(profile.KERNELS)
                or any(k["input"] != "fresh" for k in counted_kernels)
                or core["module_check"] != profile.MODCHECK):
            raise ValueError("the signed profile's counted module kernels changed")
        (out / "inputs.json").write_text(json.dumps({
            "images": images, "library": desc, "runtime": runtime, "runsc_version": version,
            "host": platform.platform(), "cpu_limit": profile.CPUS, "swap_limit_bytes": 0,
            "module_order": list(MODULES), "schedule": schedule(), "timeout_s": args.timeout,
            "harness_commit": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT,
                                                       text=True).strip(),
            "cache_note": "Library pull/extraction, builds and module check precede first replay. "
                          "No host cache was cleared; subsequent attempts may reuse prior pages.",
        }, indent=2) + "\n")
        timer = work / "timer"
        subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-static",
                        str(profile.HERE / "timer.c"), "-o", str(timer)], check=True, timeout=120)
        with (out / "attempts.jsonl").open("w") as report:
            rows, prepared = run_experiment(images["verify"]["id"], library, desc, timer,
                                            work, out, report, args.timeout)
        # An observed low-tier OOM or failure is an experimental result, not qualifying
        # evidence. The workflow fails for missing attempts, no verdict, or any bad baseline.
        summary = summarize(rows, prepared)
        (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    return 0 if summary["all_attempts_observed"] and summary["tier_all_passed"]["10"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
