#!/usr/bin/env python3
"""Qualify the exact deployed repack in the pinned hosted gVisor runtime."""
import argparse
import importlib.util
import json
import math
import os
from pathlib import Path
import platform
import re
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
spec = importlib.util.spec_from_file_location("step_profile", HERE.parent / "step-profile/profile.py")
profile = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profile)

VERIFY = "ghcr.io/stubbi/qed-verify@sha256:b2659e0f09a3d8162df9ce588c9ee9642634f47065353aa0c1d0ed038ac38bea"
VERIFY_COMMIT = "55f022f036bfcff6ed32034c968fa2e20ec6e16d"
LIBRARY = profile.RESUMED_LIBRARY
LIBRARY_COMMIT = "55f022f036bfcff6ed32034c968fa2e20ec6e16d"
LIBRARY_BUILD_COMMIT = profile.RESUMED_BUILD
RECIPE = ROOT / "deploy/environments" / profile.ENV_ID
PHASES = ("workspace-no-build", "linked-dependencies", "linked-build", "linked-repeat-no-build")


def workspace_sha256(workspace):
    # Compare the full extracted workspace, including file content, names, links, modes and
    # mtimes, before and after the run. This is host I/O, outside the measured step.
    script = ('tar --sort=name --format=posix '
              '--pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime '
              '-C "$1" -cf - . | sha256sum')
    digest = subprocess.run(["bash", "-euo", "pipefail", "-c", script, "digest", str(workspace)],
                            capture_output=True, text=True, check=True, timeout=1200,
                            env=dict(os.environ, LC_ALL="C")).stdout.split()[0]
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise ValueError("workspace digest is missing")
    return digest


def checked_evidence(result, before, after):
    if not re.fullmatch(r"[0-9a-f]{64}", before) or before != after:
        raise ValueError("extracted workspace changed")
    phases = {}
    for phase in PHASES:
        timing = json.loads((result / f"{phase}.json").read_text())
        if (timing["exit"] != 0 or not math.isfinite(timing["wall_s"])
                or timing["wall_s"] <= 0 or timing["rss_kib"] <= 0):
            raise ValueError(f"{phase} did not finish successfully")
        phases[phase] = timing
    module = profile.hash_file(result / "linked.olean")
    hashes = [(result / f"module-sha256-{when}.txt").read_text().strip() for when in ("before", "after")]
    if not module["bytes"] or hashes != [module["sha256"], module["sha256"]]:
        raise ValueError("repeat no-build changed the compiled module")
    return {"phases": phases, "module": module, "workspace_before_sha256": before,
            "workspace_after_sha256": after, "workspace_unchanged": True}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--out", required=True, type=Path)
    p.add_argument("--timeout", default=1200, type=int)
    args = p.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64" or len(os.sched_getaffinity(0)) < 2:
        p.error("requires Linux amd64 and two available CPUs")
    if not 1 <= args.timeout <= 1800:
        p.error("timeout must be 1–1800 seconds")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True).strip():
        p.error("run from a clean checkout")
    info = json.loads(profile.output("info", "--format", "{{json .}}"))
    runtime = info["Runtimes"].get("runsc") or {}
    if info["CgroupVersion"] != "2" or Path(runtime.get("path", "")).name != "runsc":
        p.error("Docker must have cgroup v2 and the pinned runsc runtime")
    if "--fdlimit=1048576" not in runtime.get("runtimeArgs", []):
        p.error("runsc must use the finite host FD limit")
    version = subprocess.run([runtime["path"], "--version"], check=True, capture_output=True,
                             text=True, timeout=10).stdout.strip()
    if "20261012.0" not in version:
        p.error("use the pinned gVisor release 20261012.0")
    out = args.out.resolve()
    out.mkdir()
    images = {"verify": profile.signed_image(VERIFY, "qed-verify", VERIFY_COMMIT, out),
              "library": profile.signed_image(LIBRARY, "qed-env", LIBRARY_COMMIT, out, LIBRARY_BUILD_COMMIT)}
    with tempfile.TemporaryDirectory(prefix="qed-linked-project-") as tmp:
        work = Path(tmp)
        library = work / "library"
        library.mkdir()
        desc = profile.extract_library(images["library"]["id"], library)
        if (desc["lean_path"], desc["packages_dir"], desc["lean_githash"]) != (
            ["lib/lean"], "workspace/.lake/packages", "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
        ):
            raise ValueError("expected the exact qualified repack layout and compiler")
        (out / "inputs.json").write_text(json.dumps({
            "images": images, "library": desc, "runtime": runtime, "runsc_version": version,
            "host": platform.platform(), "cpu_limit": profile.CPUS,
            "memory_limit_bytes": profile.MEMORY, "swap_limit_bytes": 0,
            "timeout_s": args.timeout,
            "harness_commit": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
            "mount_method": "read-only bind of extracted signed library",
        }, indent=2) + "\n")
        timer = work / "timer"
        subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-static",
                        str(profile.HERE / "timer.c"), "-o", str(timer)], check=True, timeout=120)
        before = workspace_sha256(library / "workspace")
        (out / "workspace-before.txt").write_text(before + "\n")
        result = out / "trial"
        row = profile.trial(images["verify"]["id"], "runsc", "linked-project-qualification",
                            ["/bin/bash", "/smoke/smoke.sh"],
                            [(library, profile.ENV_ROOT), (HERE, "/smoke"), (RECIPE, "/recipe")],
                            {"HOME": "/tmp", "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
                            timer, result, args.timeout)
        # Retain the complete attempted trial even if a later host check fails.
        report = out / "qualification.json"
        report.write_text(json.dumps(dict(row, successful=False), indent=2) + "\n")
        try:
            after = workspace_sha256(library / "workspace")
            row["workspace_after_sha256"] = after
            row["workspace_before_sha256"] = before
            if row["successful"]:
                row.update(checked_evidence(result, before, after))
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
            row.update(successful=False, error=f"qualification evidence: {exc}")
        report.write_text(json.dumps(row, indent=2) + "\n")
        print(json.dumps(row, indent=2), flush=True)
    return 0 if row["successful"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
