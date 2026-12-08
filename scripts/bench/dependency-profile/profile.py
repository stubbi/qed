#!/usr/bin/env python3
"""Counted replay of a fresh ordinary module against an independently checked fixture base."""
import argparse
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
SPEC = importlib.util.spec_from_file_location("step_profile", HERE.parent / "step-profile/profile.py")
common = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(common)
A, B, C = "QedDependencyA", "QedDependencyB", "QedDependencyC"
PATH_A, PATH_B, PATH_C, PATH_ROOT = "/bench/A", "/bench/B", "/bench/C", "/bench/root"
CORE = "/opt/qed/environments/env-v4.33.1-core.json"
REFERENCE = "/opt/qed/environments/reference-v4.33.1.json"
LEAN = f"{common.TOOLCHAIN}/bin/lean"
SYS = f"{common.TOOLCHAIN}/lib/lean"
PART_SUFFIXES = ("", ".private", ".server")


def sources(repetition):
    return {
        A: f"""import Init
namespace {A}
def f (n : Nat) : Nat := n
theorem f_eq (n : Nat) : f n = n := rfl
end {A}
""",
        B: f"""import {A}
namespace {B}
theorem twice (n : Nat) : {A}.f ({A}.f n) = n :=
  ({A}.f_eq ({A}.f n)).trans ({A}.f_eq n)
end {B}
""",
        C: f"""import {B}
theorem fresh{repetition} (n : Nat) : {A}.f ({A}.f ({A}.f n)) = n :=
  ({A}.f_eq ({A}.f ({A}.f n))).trans ({B}.twice n)
""",
    }


def canonical_sha(value):
    # Restricted ASCII fixture data, integer sizes and explicit ordered edge lists. This is
    # a research record, not the QED package identity or a production RFC 8785 implementation.
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":"),
                                     ensure_ascii=True, allow_nan=False).encode()).hexdigest()


def json_file(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


def file_identity(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f"expected a regular fixture file: {path.name}")
    return common.hash_file(path)


def part_identity(directory, name):
    path = directory / name
    return {"path": name, "mode": stat.S_IMODE(path.lstat().st_mode), **file_identity(path)}


def verify_parts(directory, expected):
    actual = [part_identity(directory, p.name) for p in sorted(directory.iterdir())]
    if actual != expected:
        raise ValueError("compiled fixture part inventory or bytes changed")


def seal_parts(build, sealed, module, source_stem="out.olean"):
    found = sorted(p.name for p in build.iterdir() if p.name.startswith(source_stem))
    allowed = {source_stem + suffix for suffix in PART_SUFFIXES}
    extra = [p.name for p in build.iterdir() if p.name.startswith("out.") and p.name not in allowed]
    if source_stem not in found or not set(found) <= allowed or extra:
        raise ValueError("missing or unexpected compiled fixture part")
    sealed.mkdir()
    for filename in found:
        source = build / filename
        digest = file_identity(source)
        if not digest["bytes"]:
            raise ValueError("empty compiled fixture part")
        target = sealed / (f"{module}.olean" + filename[len(source_stem):])
        shutil.copyfile(source, target)
        target.chmod(0o444)
        if file_identity(target) != digest:
            raise ValueError("sealed fixture part differs from its build")
    sealed.chmod(0o555)
    return [part_identity(sealed, p.name) for p in sorted(sealed.iterdir())]


def environment(mounts):
    return {"PATH": f"{common.TOOLCHAIN}/bin:/usr/bin:/bin", "LEAN_SYSROOT": common.TOOLCHAIN,
            "LEAN_ABORT_ON_PANIC": "1", "HOME": "/tmp", "LANG": "C.UTF-8",
            "LEAN_PATH": ":".join([guest for _, guest in mounts] + [SYS])}


def build_record(module, source, imports, edges, command, env, profile_sha, parts):
    build = {"module": module, "source": {"path": source.name, **file_identity(source)},
             "imports": imports, "dependency_edges": edges, "toolchain_profile_sha256": profile_sha,
             "command": command, "lean_path": env["LEAN_PATH"], "scope": "public-ordinary-fixture"}
    record = {"schema": "qed.research-module-manifest/v1", "build": build,
              "build_key": canonical_sha(build), "parts": parts}
    return dict(record, manifest_sha256=canonical_sha(record))


def run_benchmark(image, identity, timer, root, runtime, runs, timeout):
    root.mkdir()
    profile_sha = canonical_sha(identity)
    json_file(root / "toolchain-profile.json", dict(identity, identity_sha256=profile_sha))
    with (root / "steps.jsonl").open("w") as report:
        rows = []
        def step(name, command, mounts, env, artifact=None, evidence=None):
            result = root / name.replace(":", "-")
            try:
                row = common.trial(image, runtime, name, command, mounts, env, timer, result, timeout)
                if row["successful"] and artifact is not None:
                    try:
                        row.update(artifact(result))
                    except (OSError, ValueError, KeyError) as exc:
                        row.update(successful=False, error=f"invalid fixture output: {exc}")
            except (OSError, ValueError, subprocess.SubprocessError) as exc:
                row = {"step": name, "runtime": runtime, "command": command, "exit": None,
                       "successful": False, "error": str(exc), "evidence_directory": str(result)}
            if evidence:
                row.update(evidence)
            rows.append(row)
            report.write(json.dumps(row) + "\n")
            report.flush()
            print(f"{runtime} {name}: {row.get('process', {}).get('wall_s')} s; "
                  f"exit={row.get('exit')}; successful={row['successful']}", flush=True)
            return row

        def build(label, module, text, input_dir, sealed, dependencies, imports, edges, evidence=None):
            input_dir.mkdir(parents=True)
            source = input_dir / f"{module}.lean"
            source.write_text(text)
            source_before = file_identity(source)
            command = [LEAN, "-R", "/bench/input", "-o", "/result/out.olean", f"/bench/input/{module}.lean"]
            env = environment(dependencies)
            def artifact(result):
                if file_identity(source) != source_before:
                    raise ValueError("fixture source changed during compilation")
                parts = seal_parts(result, sealed, module)
                return {"manifest": build_record(module, source, imports, edges, command, env, profile_sha, parts)}
            row = step(label, command, [(input_dir, "/bench/input"), *dependencies], env, artifact, evidence)
            return row.get("manifest") if row["successful"] else None

        def export(label, modules, mounts, evidence=None):
            def artifact(result):
                found = common.step_artifacts("export:fixture", result, {"lean_githash": identity["lean_githash"]})
                description = file_identity(result / "describe.jsonl")
                if not description["bytes"]:
                    raise ValueError("proof fixture has no declaration description")
                return dict(found, description=description)
            return step(label, [common.EXPORTER, "--describe-out", "/result/describe.jsonl", *modules],
                        mounts, environment(mounts), artifact, evidence)

        def modcheck(label, modules, mounts, sealed_root, evidence=None):
            def artifact(result):
                return {"root_parts": seal_parts(result, sealed_root, "QedRoot", "QedRoot.olean")}
            return step(label, [common.MODCHECK, "--root", "/result/QedRoot.olean", *modules],
                        mounts, environment(mounts), artifact, evidence)

        def kernel(label, binary, fresh, mounts, evidence=None):
            command = [binary, "--fresh", "QedRoot"] if fresh else [binary, C]
            return step(label, command, mounts, environment(mounts), evidence=evidence)

        fixture = sources(1)
        base = root / "base"
        base.mkdir()
        a_dir, b_dir = base / A, base / B
        a = build("base:build:A", A, fixture[A], base / "input-A", a_dir, [], ["Init"], [])
        base_check = {"passed": False, "scope": "counted replay plus module check and export only"}
        if a is None:
            json_file(root / "base-check.json", base_check)
            return False
        a_mounts = [(a_dir, PATH_A)]
        b = build("base:build:B", B, fixture[B], base / "input-B", b_dir, a_mounts, [A],
                  [{"module": A, "manifest_sha256": a["manifest_sha256"]}])
        if b is None:
            json_file(root / "base-check.json", base_check)
            return False
        base_mounts = [(b_dir, PATH_B), *a_mounts]
        manifest = {"schema": "qed.research-dependency-closure/v1", "roots": [B], "packages": [a, b],
                    "toolchain_profile_sha256": profile_sha}
        base_sha = canonical_sha(manifest)
        json_file(root / "base-manifest.json", dict(manifest, closure_sha256=base_sha))
        base_evidence = {"base_closure_sha256": base_sha}
        def check_base():
            verify_parts(a_dir, a["parts"])
            verify_parts(b_dir, b["parts"])

        check_base()
        base_root = base / "check-root"
        checked = modcheck("base:modcheck", [A, B], base_mounts, base_root, base_evidence)
        exported = export("base:export", [A, B], base_mounts, base_evidence)
        base_kernels = []
        if checked["successful"] and exported["successful"]:
            for name, binary in common.KERNELS.items():
                check_base()
                verify_parts(base_root, checked["root_parts"])
                base_kernels.append(kernel(f"base:replay:{name.removeprefix('kernel:')}", binary, True,
                                           [(base_root, PATH_ROOT), *base_mounts], base_evidence))
                verify_parts(base_root, checked["root_parts"])
        check_base()
        base_check.update(base_closure_sha256=base_sha, root_parts=checked.get("root_parts"),
                          export=exported.get("export"),
                          steps=[{"step": r["step"], "successful": r["successful"], "exit": r.get("exit")}
                                 for r in [checked, exported, *base_kernels]],
                          passed=checked["successful"] and exported["successful"]
                          and len(base_kernels) == len(common.KERNELS)
                          and all(r["successful"] for r in base_kernels))
        json_file(root / "base-check.json", base_check)
        if not base_check["passed"]:
            return False

        for i in range(1, runs + 1):
            check_base()
            fresh = root / f"fresh-{i}"
            fresh.mkdir()
            c_dir = fresh / C
            edge = [{"module": B, "manifest_sha256": b["manifest_sha256"]}]
            def import_control():
                return build(f"fresh:{i}:build-import-only", C, f"import {B}\n",
                             fresh / "input-import-only", fresh / "sealed-import-only", base_mounts,
                             [B], edge, base_evidence)
            if i % 2:
                import_control()
            c = build(f"fresh:{i}:build", C, sources(i)[C], fresh / "input", c_dir,
                      base_mounts, [B], edge, base_evidence)
            if not i % 2:
                import_control()
            if c is None:
                continue
            json_file(fresh / "manifest.json", c)
            proof_mounts = [(c_dir, PATH_C), *base_mounts]
            proof_evidence = dict(base_evidence, fresh_module_manifest_sha256=c["manifest_sha256"])
            fresh_root = fresh / "check-root"
            checked = modcheck(f"fresh:{i}:modcheck", [C], proof_mounts, fresh_root, proof_evidence)
            exported = export(f"fresh:{i}:export", [C], proof_mounts, proof_evidence)
            if checked["successful"] and exported["successful"]:
                for name, binary in common.KERNELS.items():
                    short = name.removeprefix("kernel:")
                    # Each strategy sees exactly the same new compiled C and read-only A/B.
                    # Full closure additionally sees the modcheck-produced empty import root.
                    strategies = [True, False] if i % 2 else [False, True]
                    for full in strategies:
                        check_base()
                        verify_parts(c_dir, c["parts"])
                        kind = "full" if full else "module"
                        if full:
                            verify_parts(fresh_root, checked["root_parts"])
                        mounts = [(fresh_root, PATH_ROOT), *proof_mounts] if full else proof_mounts
                        kernel(f"fresh:{i}:{kind}:{short}", binary, full, mounts, proof_evidence)
                        check_base()
                        verify_parts(c_dir, c["parts"])
                        if full:
                            verify_parts(fresh_root, checked["root_parts"])
        check_base()
        return all(row["successful"] for row in rows)


def inspect_toolchain(image, signed):
    def read(command):
        return common.output("run", "--rm", *common.sandbox("runc"), "--entrypoint", command[0],
                             image, *command[1:])
    profile = json.loads(read(["/bin/cat", CORE]))
    specs = {k["name"]: k for k in profile["kernels"] if k["counts"]}
    for name, binary in common.KERNELS.items():
        spec = specs[name.removeprefix("kernel:")]
        if (spec["input"], spec["argv"], spec.get("shared_module_imports")) != (
            "fresh", [binary, "--fresh", "{root}"], True
        ):
            raise ValueError("signed counted checker profile differs from the fixture")
    if set(specs) != {n.removeprefix("kernel:") for n in common.KERNELS}:
        raise ValueError("signed profile has a different counted kernel set")
    if (profile["toolchain"], profile["toolchain_dir"], profile["exporter"],
        profile["module_check"], profile["reference"]) != (
        "leanprover/lean4:v4.33.1", common.TOOLCHAIN, common.EXPORTER, common.MODCHECK, REFERENCE
    ):
        raise ValueError("signed toolchain profile differs from the fixture")
    paths = [LEAN, CORE, REFERENCE, common.EXPORTER, common.MODCHECK, *common.KERNELS.values()]
    hashes = {path: digest for digest, path in
              (line.split(maxsplit=1) for line in read(["/usr/bin/sha256sum", *paths]).splitlines())}
    if set(hashes) != set(paths) or any(not re.fullmatch(r"[0-9a-f]{64}", digest) for digest in hashes.values()):
        raise ValueError("tool hash inventory incomplete")
    githash = read([LEAN, "--githash"])
    if not re.fullmatch(r"[0-9a-f]{40}", githash):
        raise ValueError("invalid Lean Git hash")
    return {"schema": "qed.research-toolchain-profile/v1", "image": signed,
            "lean_githash": githash, "platform": "linux/amd64",
            "tool_hashes": hashes, "core_profile": profile}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", required=True)
    parser.add_argument("--verify-commit", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--runs", type=int, default=2)
    parser.add_argument("--timeout", type=int, default=900)
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64" or len(os.sched_getaffinity(0)) < common.CPUS:
        parser.error("requires real Linux amd64 and two CPUs")
    if not (1 <= args.runs <= 4 and 1 <= args.timeout <= 1800):
        parser.error("runs must be 1–4 and timeout 1–1800 seconds")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=common.ROOT, text=True).strip():
        parser.error("run from a clean checkout")
    docker = json.loads(common.output("info", "--format", "{{json .}}"))
    if docker["CgroupVersion"] != "2" or "runsc" not in docker["Runtimes"]:
        parser.error("requires Docker cgroup v2 and runsc")
    runtime = docker["Runtimes"]["runsc"]
    if not runtime.get("path") or Path(runtime["path"]).name != "runsc":
        parser.error("runsc must name the pinned executable")
    version = subprocess.check_output([runtime["path"], "--version"], text=True, timeout=10)
    if "20261012.0" not in version:
        parser.error("requires the qualified runsc release 20261012.0")
    args.out = args.out.resolve()
    args.out.mkdir(parents=True)
    image = common.signed_image(args.verify, "qed-verify", args.verify_commit, args.out)
    identity = inspect_toolchain(image["id"], image)
    json_file(args.out / "inputs.json", {"image": image, "runtime": runtime, "runtime_version": version,
              "host": platform.platform(), "logical_cpus": len(os.sched_getaffinity(0)),
              "runs": args.runs, "timeout_s": args.timeout, "cpu_limit": common.CPUS,
              "memory_limit_bytes": common.MEMORY, "swap_limit_bytes": 0,
              "profile_tree": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=common.ROOT,
                                                      text=True).strip()})
    with tempfile.TemporaryDirectory(prefix="qed-dependency-timer-") as tmp:
        timer = Path(tmp) / "timer"
        subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-static",
                        str(common.HERE / "timer.c"), "-o", str(timer)], check=True, timeout=120)
        return 0 if run_benchmark(image["id"], identity, timer, args.out / "results",
                                  "runsc", args.runs, args.timeout) else 1


if __name__ == "__main__":
    raise SystemExit(main())
