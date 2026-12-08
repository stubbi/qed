#!/usr/bin/env python3
"""Measure b199's exact collector library using a file-backed mock, under hosted gVisor."""
import argparse
import gzip
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
spec = importlib.util.spec_from_file_location("step_profile", HERE.parent / "step-profile/profile.py")
profile = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profile)
VERIFY = "ghcr.io/stubbi/qed-verify@sha256:b7690a54dafef8d928b4cb69ada2d16891093f447ed12197195f241594c55536"
COMMIT = "b199db1de42cc2a1632978bb97f33ccbff70f45d"
LIBRARY_COMMIT = "55f022f036bfcff6ed32034c968fa2e20ec6e16d"
MEMORY = 512 << 20
CHUNK = 64 << 20


def digest_stream(stream):
    sha, size = hashlib.sha256(), 0
    while block := stream.read(1 << 20):
        sha.update(block)
        size += len(block)
    return {"size": size, "sha256": sha.hexdigest()}


def digest_file(path):
    with path.open("rb") as f:
        return digest_stream(f)


def tree(root):
    result = {}
    for path in sorted(root.rglob("*")):
        mode = path.lstat().st_mode
        if stat.S_ISDIR(mode):
            item = {"kind": "dir"}
        elif stat.S_ISREG(mode):
            item = {"kind": "file", "executable": bool(mode & 0o111), **digest_file(path)}
        else:
            raise ValueError(f"unexpected fixture entry {path.relative_to(root)}")
        result[path.relative_to(root).as_posix()] = item
    return result


def join_verified(store, archive, codec, chunk_bytes, maximum):
    index = json.loads((store / "index").read_text())
    if index["format"] != "qed-archive/v1" or index.get("codec", "raw") != codec:
        raise ValueError("unexpected index format or codec")
    raw = {"size": index["size"], "sha256": index["sha256"]}
    wire = index.get("wire") if codec == "gzip1" else raw
    if codec == "raw" and "wire" in index:
        raise ValueError("raw index has a separate wire digest")
    for entry in (raw, wire):
        if (not isinstance(entry, dict) or not 0 < entry["size"] <= maximum
                or not re.fullmatch("[0-9a-f]{64}", entry["sha256"])):
            raise ValueError("invalid or oversized archive digest")
    chunks = index["chunks"]
    if chunks != (wire["size"] + chunk_bytes - 1) // chunk_bytes:
        raise ValueError("chunk count differs from exact wire size")
    names = [f"chunk-{n:04d}" for n in range(chunks)]
    if set(p.name for p in store.iterdir()) != set(names) | {"index"}:
        raise ValueError("unexpected object set")
    with archive.open("wb") as dst:
        for n, name in enumerate(names):
            part = store / name
            if part.stat().st_size != min(chunk_bytes, wire["size"] - n * chunk_bytes):
                raise ValueError("wrong chunk length")
            with part.open("rb") as src:
                shutil.copyfileobj(src, dst, length=1 << 20)
    if digest_file(archive) != wire:
        raise ValueError("wire bytes differ from index")
    if codec == "gzip1":
        with gzip.open(archive, "rb") as src:
            if digest_stream(src) != raw:
                raise ValueError("decoded bytes differ from raw archive digest")
    return {"chunks": chunks, "raw": raw, "wire": wire, "index": index}


def collector_trial(cpus, image, name, command, mounts, timer, result):
    # All collector trials are sequential in this private profile module instance.
    old_memory, old_cpus = profile.MEMORY, profile.CPUS
    profile.MEMORY, profile.CPUS = MEMORY, cpus
    try:
        row = profile.trial(image, "runsc", name, command, mounts,
                            {"HOME": "/tmp", "PATH": "/usr/bin:/bin"}, timer, result, 900)
    finally:
        profile.MEMORY, profile.CPUS = old_memory, old_cpus
    row.update(requested_memory_bytes=MEMORY, requested_cpus=cpus, requested_swap_bytes=0)
    if row["successful"] and (row.get("cgroup") or {}).get("memory_max_bytes") != MEMORY:
        row.update(successful=False, error="enforcing memory limit differs from the requested cap")
    if row.get("error") == "not an enforcing 10 GiB cgroup":
        row["error"] = "not an enforcing 512 MiB cgroup"
    if row.get("error") == "not an enforcing 2-CPU cgroup":
        row["error"] = f"not an enforcing {cpus:g}-CPU cgroup"
    return row


def keep_attempt(row, result, report, large_stdout=False):
    report.mkdir()
    for name in ("stdout", "stderr", "timing.json", "guest-nofile.txt", "done"):
        path = result / name
        if path.is_file():
            row.setdefault("logs", {})[name] = digest_file(path)
            if not (large_stdout and name == "stdout"):
                shutil.copyfile(path, report / name)
    row["evidence_directory"] = str(report)
    (report / "attempt.json").write_text(json.dumps(row, indent=2) + "\n")


def prepare_fixture(image, library, desc, timer, work, report):
    fixture = work / "fixture"
    for sub in ("sealed", "exports"):
        (fixture / sub).mkdir(parents=True)
    inputs = work / "inputs"
    inputs.mkdir()
    for module, text in profile.sources().items():
        (inputs / f"{module}.lean").write_text(text)
    report.mkdir()
    for src in inputs.iterdir():
        shutil.copyfile(src, report / src.name)
    env = {"PATH": f"{profile.TOOLCHAIN}/bin:/usr/bin:/bin", "LEAN_SYSROOT": profile.TOOLCHAIN,
           "LEAN_ABORT_ON_PANIC": "1", "HOME": "/tmp", "LANG": "C.UTF-8"}
    lp = profile.lean_path(desc["lean_path"]) + ":/bench/sealed"
    mounts = [(library, profile.ENV_ROOT), (inputs, "/bench/input"), (fixture / "sealed", "/bench/sealed")]
    for module in (profile.CHALLENGE, profile.SOLUTION):
        name = f"build-{module}"
        result = work / name
        row = profile.trial(image, "runsc", name,
                            [f"{profile.TOOLCHAIN}/bin/lean", "-R", "/bench/input", "-o",
                             "/result/out.olean", f"/bench/input/{module}.lean"],
                            mounts, dict(env, LEAN_PATH=lp), timer, result, 600)
        keep_attempt(row, result, report / name)
        if not row["successful"]:
            raise ValueError(f"fixture build failed: {name}")
        shutil.copyfile(result / "out.olean", fixture / "sealed" / f"{module}.olean")
    for module in (profile.CHALLENGE, profile.SOLUTION):
        name = f"export-{module}"
        result = work / name
        row = profile.trial(image, "runsc", name, profile.export_command(module), mounts,
                            dict(env, LEAN_PATH=lp), timer, result, 600)
        keep_attempt(row, result, report / name, large_stdout=True)
        if not row["successful"]:
            raise ValueError(f"fixture export failed: {name}")
        profile.step_artifacts("export:fixture", result, desc)
        shutil.copyfile(result / "stdout", fixture / "exports" / f"{module}.ndjson")
        shutil.copyfile(result / "describe.jsonl", fixture / "exports" / f"{module}.jsonl")
    manifest = tree(fixture)
    (report / "fixture.json").write_text(json.dumps(manifest, indent=2) + "\n")
    return fixture, manifest


def write_plan(directory, plan):
    path = directory / "plan"
    path.write_text(json.dumps(plan, separators=(",", ":")))
    return digest_file(path)["sha256"]


def safely_attempt(cpus, image, name, command, mounts, timer, result, report):
    try:
        row = collector_trial(cpus, image, name, command, mounts, timer, result)
    except (OSError, subprocess.SubprocessError, ValueError, KeyError) as exc:
        row = {"step": name, "successful": False, "error": str(exc), "process": {},
               "requested_memory_bytes": MEMORY, "requested_cpus": cpus}
    keep_attempt(row, result, report)
    return row


def one_case(image, binary, timer, fixture, manifest, limits, cpus, codec, chunk_bytes, work, out, case):
    case_work, case_report = work / case, out / case
    case_work.mkdir()
    case_report.mkdir()
    objects = case_work / "objects"
    objects.mkdir()
    max_size = limits["max_total_bytes"]
    plan = {"op": "out", "place": [], "paths": ["sealed", "exports"], "limits": limits,
            "chunk_bytes": chunk_bytes,
            "chunk_urls": [f"mock://PUT/chunk-{n:04d}" for n in range((max_size + chunk_bytes - 1)//chunk_bytes + 1)],
            "index_url": "mock://PUT/index"}
    if codec != "raw":
        plan["codec"] = codec
    sha = write_plan(objects, plan)
    shutil.copyfile(objects / "plan", case_report / "out-plan.json")
    result_out = case_work / "out"
    base = [(binary, "/collector-mock"), (objects, "/objects")]
    name = "out"
    cmd = ["/collector-mock", "mock://GET/plan", sha, "/fixture", "/result", "/objects", "/result/store"]
    row = safely_attempt(cpus, image, name, cmd, base + [(fixture, "/fixture")],
                         timer, result_out, case_report / "out")
    result = {"case": case, "cpus": cpus, "codec": codec, "chunk_bytes": chunk_bytes,
              "out_successful": row["successful"], "in_attempted": False, "in_successful": False}
    # Keep the index even when a subsequent integrity check refuses it.
    index_path = result_out / "store" / "index"
    if index_path.is_file():
        shutil.copyfile(index_path, case_report / "index.json")
    if not row["successful"]:
        return result
    try:
        wire = join_verified(result_out / "store", objects / "archive", codec, chunk_bytes, max_size)
        result.update(raw=wire["raw"], wire=wire["wire"], chunks=wire["chunks"])
        if tree(fixture) != manifest:
            raise ValueError("fixture changed during output transfer")
        plan = {"op": "in", "archive_url": "mock://GET/archive", "archive_size": wire["raw"]["size"],
                "archive_sha256": wire["raw"]["sha256"], "limits": limits}
        if codec != "raw":
            plan.update(codec=codec, wire=wire["wire"])
        sha = write_plan(objects, plan)
        shutil.copyfile(objects / "plan", case_report / "in-plan.json")
        result_in = case_work / "in"
        cmd = ["/collector-mock", "mock://GET/plan", sha, "/result/extracted", "/result",
               "/objects", "/result/store"]
        result["in_attempted"] = True
        row = safely_attempt(cpus, image, "in", cmd, base, timer, result_in, case_report / "in")
        result["in_successful"] = row["successful"]
        if row["successful"]:
            extracted = tree(result_in / "extracted")
            (case_report / "extracted.json").write_text(json.dumps(extracted, indent=2) + "\n")
            result["extracted_equal"] = extracted == manifest
            if not result["extracted_equal"]:
                raise ValueError("extracted file set or bytes differ")
    except (OSError, ValueError, KeyError, EOFError) as exc:
        result.update(error=str(exc), extracted_equal=False)
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--binary", type=Path, required=True)
    args = p.parse_args()
    if (platform.system() != "Linux" or platform.machine() != "x86_64"
            or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("GITHUB_EVENT_NAME") != "pull_request"
            or os.environ.get("GITHUB_REPOSITORY") != "stubbi/qed"):
        p.error("requires disposable hosted Linux amd64")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True).strip():
        p.error("run from a clean checkout")
    info = json.loads(profile.output("info", "--format", "{{json .}}"))
    runtime = info["Runtimes"].get("runsc") or {}
    version = subprocess.run([runtime.get("path", "runsc"), "--version"], check=True,
                             capture_output=True, text=True, timeout=10).stdout.strip()
    if (info["CgroupVersion"] != "2" or "20261012.0" not in version
            or "--fdlimit=1048576" not in runtime.get("runtimeArgs", []) or len(os.sched_getaffinity(0)) < 2):
        p.error("requires pinned runsc, finite host FD limits, cgroup v2 and 2 CPUs")
    out = args.out.resolve()
    out.mkdir()
    binary = args.binary.resolve()
    images = {"verify": profile.signed_image(VERIFY, "qed-verify", COMMIT, out),
              "library": profile.signed_image(profile.RESUMED_LIBRARY, "qed-env", LIBRARY_COMMIT,
                                             out, profile.RESUMED_BUILD)}
    # Docker writes owned-by-65534 extraction dirs. Keep bulky fixtures outside artifacts;
    # remove only this freshly allocated hosted temporary root after recording evidence.
    work = Path(tempfile.mkdtemp(prefix="qed-collector-wire-"))
    try:
        library = work / "library"
        library.mkdir()
        desc = profile.extract_library(images["library"]["id"], library)
        if desc["lean_path"] != ["lib/lean"]:
            raise ValueError("expected repacked library")
        (out / "inputs.json").write_text(json.dumps({
            "images": images, "collector_source_commit": COMMIT, "mock_binary": digest_file(binary),
            "runtime": runtime, "runsc_version": version, "library": desc,
            "memory_limit_bytes": MEMORY, "cpu_caps": [0.25, 2],
            "transport": "disk-backed Http mock with one PUT Vec clone; no HTTPS/TLS/S3",
        }, indent=2) + "\n")
        timer = work / "timer"
        subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-static",
                        str(profile.HERE / "timer.c"), "-o", str(timer)], check=True, timeout=120)
        fixture, manifest = prepare_fixture(images["verify"]["id"], library, desc, timer, work,
                                            out / "fixture")
        sizes = [v["size"] for v in manifest.values() if v["kind"] == "file"]
        # Near a custom packed cap, not production's 4 GiB ceiling. A small allowance covers
        # the ordinary archive's framing without adding arbitrary padding.
        limits = {"max_file_bytes": max(sizes), "max_total_bytes": sum(sizes) + (64 << 10),
                  "max_entries": 128}
        rows, raw = [], None
        for cpus in (0.25, 2):
            for codec in ("raw", "gzip1"):
                case = f"{cpus:g}cpu-{codec}"
                result = one_case(images["verify"]["id"], binary, timer, fixture, manifest, limits,
                                  cpus, codec, CHUNK, work, out, case)
                if result.get("raw"):
                    if raw is None:
                        raw = result["raw"]
                    elif result["raw"] != raw:
                        result["error"] = "raw digest differs across codec or CPU cap"
                rows.append(result)
                (out / "cases.json").write_text(json.dumps(rows, indent=2) + "\n")
                # Remove large, completed case files only; keep small artifact evidence.
                subprocess.run(["sudo", "rm", "-rf", "--", str(work / case)], check=True, timeout=60)
        gzip_size = next((r["wire"]["size"] for r in rows if r["codec"] == "gzip1" and "wire" in r), None)
        if gzip_size and gzip_size > 1:
            # Keep this explicit fixture multi-chunk and below the production
            # planner's 1,024 URL bound even for a surprisingly small gzip.
            tiny_chunk = max((limits["max_total_bytes"] + 1022) // 1023, min(1 << 20, gzip_size // 2))
            result = one_case(images["verify"]["id"], binary, timer, fixture, manifest, limits,
                              2, "gzip1", tiny_chunk, work, out, "2cpu-gzip1-small-chunks")
            if result.get("raw") != raw or result.get("chunks", 0) <= 1:
                result["error"] = "small-chunk gzip did not preserve the multi-chunk archive"
            rows.append(result)
        (out / "cases.json").write_text(json.dumps(rows, indent=2) + "\n")
        return 0 if len(rows) == 5 and all(
            r["out_successful"] and r["in_successful"] and r.get("extracted_equal") and "error" not in r
            for r in rows) else 1
    finally:
        subprocess.run(["sudo", "rm", "-rf", "--", str(work)], check=True, timeout=120)


if __name__ == "__main__":
    raise SystemExit(main())
