#!/usr/bin/env python3
"""Measure the commands of an ordinary Lean pair on a disposable Linux amd64 Docker host."""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tempfile
import time
import zlib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
ENV_ID = "v4.33.1-fc-9097e2f9"
ENV_ROOT = f"/opt/env/{ENV_ID}"
TOOLCHAIN = "/opt/lean/v4.33.1"
COMP_TOOLCHAIN = "/opt/lean/v4.36.0"
EXPORTER = "/opt/qed-export/v4.33.1/bin/qed-export"
MODCHECK = "/opt/qed-export/v4.33.1/bin/qed-modcheck"
CHALLENGE, SOLUTION = "QedProfileChallenge", "QedSubmission"
THEOREM = "QedResourceProfile.target"
MEMORY = 10 * 2**30
CPUS = 2
NOFILE = 1048576
PRIMITIVES = (
    "propext", "Classical.choice", "Quot.sound", "Quot", "Quot.mk", "Quot.lift",
    "Quot.ind", "Nat.add", "Nat.sub", "Nat.mul", "Nat.pow", "Nat.gcd", "Nat.div",
    "Nat.mod", "Nat.beq", "Nat.ble", "Nat.land", "Nat.lor", "Nat.xor", "Nat.shiftLeft",
    "Nat.shiftRight", "String.ofList", "Char.ofNat", "List", "eagerReduce", "Nat",
    "String", "String.mk", "Char", "optParam", "autoParam", "semiOutParam", "outParam",
)
KERNELS = {
    "kernel:lean-4.33.1": "/opt/qed-export/v4.33.1/bin/qed-leanchecker",
    "kernel:lean4lean-4.33.1": "/opt/lean4lean/v4.33.1/bin/qed-lean4lean",
}


def pinned(ref, repository, commit):
    if not re.fullmatch(rf"ghcr\.io/stubbi/{repository}@sha256:[0-9a-f]{{64}}", ref):
        raise ValueError(f"use the immutable signed {repository} digest")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("use the full commit named by the signed image")
    return ref


def docker(*args, **kw):
    return subprocess.run(["docker", *map(str, args)], check=True, text=True,
                          timeout=kw.pop("timeout", 120), **kw)


def output(*args, timeout=30):
    return docker(*args, capture_output=True, timeout=timeout).stdout.strip()


RESUMED_LIBRARY = "ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef"
SOURCE_LIBRARY = "ghcr.io/stubbi/qed-env@sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6"
RESUMED_BUILD = "fcec8c6f47d25c462e084820823b75a17adbb546"


def image_identity(ref, repo, commit, build_commit, meta):
    pinned(ref, repo, commit)
    pinned(ref, repo, build_commit)
    if (meta["Os"], meta["Architecture"]) != ("linux", "amd64"):
        raise ValueError("not a Linux amd64 image")
    labels = meta["Config"].get("Labels") or {}
    if labels.get("org.opencontainers.image.revision") != build_commit:
        raise ValueError("image revision label differs from its recorded build commit")
    # ADR 0033's exact resumed candidate was built before its signing qualification.
    # No arbitrary caller-selected candidate may use this distinction.
    if build_commit != commit and (
        repo != "qed-env" or ref != RESUMED_LIBRARY or build_commit != RESUMED_BUILD
        or labels.get("so.qed.repack.source") != SOURCE_LIBRARY
    ):
        raise ValueError("different signing and build commits require the reviewed resumed library")
    return {"ref": ref, "id": meta["Id"], "commit": commit, "build_commit": build_commit,
            "repack_source": labels.get("so.qed.repack.source")}


def signed_image(ref, repo, commit, report, build_commit=None):
    pinned(ref, repo, commit)
    build_commit = build_commit or commit
    workflow = "library-images.yaml" if repo == "qed-env" else "images.yaml"
    identity = f"https://github.com/stubbi/qed/.github/workflows/{workflow}@refs/heads/main"
    scope = ["--certificate-identity", identity, "--certificate-oidc-issuer",
             "https://token.actions.githubusercontent.com", "--certificate-github-workflow-repository",
             "stubbi/qed", "--certificate-github-workflow-ref", "refs/heads/main",
             "--certificate-github-workflow-sha", commit]
    with (report / f"{repo}-signature.json").open("w") as log:
        subprocess.run(["cosign", "verify", *scope, ref], stdout=log, check=True, timeout=120)
    docker("pull", "--platform", "linux/amd64", ref, timeout=3600)
    meta = json.loads(output("image", "inspect", ref))[0]
    return image_identity(ref, repo, commit, build_commit, meta)


def extract_library(image, directory):
    container = output("create", "--entrypoint", "/bin/true", image)
    try:
        docker("cp", f"{container}:{ENV_ROOT}/.", directory, timeout=3600)
    finally:
        docker("rm", container)
    desc = json.loads((directory / "library.json").read_text())
    recipe = ROOT / "deploy/environments" / ENV_ID
    pins = dict(line.split() for line in (recipe / "pins.tsv").read_text().splitlines())
    pins["formal_conjectures"] = re.search(r"^FC_COMMIT=([0-9a-f]{40})$",
                                           (recipe / "inputs.sh").read_text(), re.M)[1]
    if (desc["schema"], desc["id"], desc["toolchain"], desc["packages"]) != (
        "qed.library/v1", ENV_ID, "leanprover/lean4:v4.33.1", pins
    ):
        raise ValueError("library does not match the reviewed source recipe")
    if not desc["lean_path"]:
        raise ValueError("library has an empty import path")
    for rel in desc["lean_path"]:
        p = directory / rel
        if (not re.fullmatch(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*", rel)
                or not p.resolve().is_relative_to(directory.resolve()) or not p.is_dir()):
            raise ValueError(f"invalid library directory: {rel}")
    return desc


def lean_path(dirs):
    toolchain = [f"{TOOLCHAIN}/lib/lean"]
    library = [f"{ENV_ROOT}/{p}" for p in dirs]
    return ":".join(library + toolchain if len(library) == 1 else toolchain + library)


def sandbox(runtime):
    return ["--runtime", runtime, "--platform", "linux/amd64", "--network", "none",
            "--cpus", str(CPUS), "--memory", str(MEMORY), "--memory-swap", str(MEMORY),
            "--ulimit", f"nofile={NOFILE}:{NOFILE}", "--user", "65534:65534", "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges", "--read-only", "--tmpfs", "/tmp:rw,size=4g",
            "--workdir", "/tmp"]


def cgroup_sample(path):
    # Read limits and peak from the *host* enforcing cgroup, not guest /proc or RSS.
    quota, period = (path / "cpu.max").read_text().split()
    if quota == "max" or int(period) <= 0 or int(quota) != CPUS * int(period):
        raise ValueError("not an enforcing 2-CPU cgroup")
    if (path / "memory.max").read_text().strip() != str(MEMORY):
        raise ValueError("not an enforcing 10 GiB cgroup")
    if (path / "memory.swap.max").read_text().strip() != "0":
        raise ValueError("swap is not disabled")
    events = dict(line.split() for line in (path / "memory.events").read_text().splitlines())
    cpu = {k: int(v) for k, v in map(str.split, (path / "cpu.stat").read_text().splitlines())}
    return {"path": str(path), "cpu_max": f"{quota} {period}", "memory_max_bytes": MEMORY,
            "memory_swap_max_bytes": 0, "memory_peak_bytes": int((path / "memory.peak").read_text()),
            "oom": int(events["oom"]), "oom_kill": int(events["oom_kill"]), "cpu_stat": cpu}


def container_cgroup(pid, container):
    for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
        if line.startswith("0::"):
            path = Path("/sys/fs/cgroup") / line[3:].lstrip("/")
            for p in (path, *path.parents):
                if container in p.name or p.name == container[:12]:
                    try:
                        cgroup_sample(p)
                        return p
                    except (OSError, ValueError):
                        # A nested process cgroup need not itself enforce the limits.
                        # Its enforcing ancestor must still belong to this container.
                        continue
    raise ValueError("cannot locate this container's enforcing cgroup on this host")


def complete(exit_code, timing, sample, exact, oom_killed):
    return bool(exit_code == 0 and timing.get("exit") == 0 and timing.get("wall_s", 0) > 0
                and timing.get("rss_kib", 0) > 0 and exact and sample
                and 0 < sample["memory_peak_bytes"] <= MEMORY and sample["oom"] == 0
                and sample["oom_kill"] == 0 and not oom_killed)


def sources():
    stmt = f"theorem {THEOREM} (n : ℕ) : ∃ a b c d : ℕ, a ^ 2 + b ^ 2 + c ^ 2 + d ^ 2 = n :="
    return {CHALLENGE: f"import Mathlib\n\n{stmt}\n  Nat.sum_four_squares n\n",
            SOLUTION: f"import Mathlib\n\n{stmt} by\n  exact Nat.sum_four_squares n\n"}


def import_only_sources():
    # The fixture has one identical import stanza followed by the theorem. Keep the same
    # logical module names and change only this source file for each control build.
    return {module: text.split("\n\n", 1)[0] + "\n" for module, text in sources().items()}


def export_command(module, describe=True):
    return [EXPORTER, *(["--describe-out", "/result/describe.jsonl"] if describe else []),
            *[arg for name in PRIMITIVES for arg in ("--also", name)], module]


def comparator_config():
    return {"challenge_module": CHALLENGE, "solution_module": SOLUTION,
            "theorem_names": [THEOREM], "definition_names": [],
            "permitted_axioms": ["propext", "Quot.sound", "Classical.choice"]}


def comparator_command():
    return [f"{COMP_TOOLCHAIN}/bin/lake", "comparator", "--challenge-from-export",
            "/bench/challenge-export/stdout", "--solution-from-export", "/bench/solution-export/stdout",
            "--config", "/bench/input/comparator.json", "--inadvisably-no-sandbox"]


def trial(image, runtime, name, command, mounts, env, timer, result, timeout):
    result.mkdir(mode=0o777)
    result.chmod(0o777)  # the workload runs as uid 65534
    args = [*sandbox(runtime), "-v", f"{timer}:/timer:ro", "-v", f"{result}:/result:rw"]
    for folder, dest in mounts:
        args.extend(["-v", f"{folder}:{dest}:ro"])
    for key, value in env.items():
        args.extend(["-e", f"{key}={value}"])
    # Keep the completed container alive just long enough to read its final peak.
    shell = ('soft=$(ulimit -Sn); hard=$(ulimit -Hn); '
             'printf "%s\\n%s\\n" "$soft" "$hard" >/result/guest-nofile.txt; '
             f'if [ "$soft" = "{NOFILE}" ] && [ "$hard" = "{NOFILE}" ]; then '
             '/timer /result/stdout "$@" >/result/timing.json 2>/result/stderr; rc=$?; '
             'else rc=125; fi; '
             'printf "%s\\n" "$rc" >/result/done.tmp; mv /result/done.tmp /result/done; sleep 120; exit "$rc"')
    container = output("create", *args, "--entrypoint", "/bin/sh", image, "-c", shell, "step", *command)
    start = time.monotonic()
    state, sample, exact, code, error, cgroup = {}, None, False, None, None, None
    try:
        if output("inspect", "--format", "{{.HostConfig.Runtime}}", container) != runtime:
            raise ValueError("Docker selected the wrong runtime")
        docker("start", container, timeout=timeout)
        deadline = start + timeout
        while time.monotonic() < deadline:
            state = json.loads(output("inspect", "--format", "{{json .State}}", container))
            if not state["Running"]:
                error = "container stopped before final peak could be read"
                break
            try:
                if cgroup is None:
                    cgroup = container_cgroup(state["Pid"], container)
                sample = cgroup_sample(cgroup)
                if (result / "done").exists():
                    code = int((result / "done").read_text())
                    sample = cgroup_sample(cgroup)
                    exact = True
                    error = None
                    break
            except (OSError, ValueError) as exc:
                error = str(exc)
                if (result / "done").exists():
                    break
            time.sleep(0.25)
        else:
            error = "step deadline expired"
    except (subprocess.SubprocessError, OSError, ValueError) as exc:
        error = str(exc)
    finally:
        elapsed = time.monotonic() - start
        try:
            docker("rm", "-f", container)
        except (OSError, subprocess.SubprocessError) as exc:
            exact = False
            error = f"could not remove the step container: {exc}"
    try:
        timing = json.loads((result / "timing.json").read_text())
    except (OSError, ValueError):
        timing = {}
    try:
        guest_nofile = [int(n) for n in (result / "guest-nofile.txt").read_text().split()]
    except (OSError, ValueError):
        guest_nofile = None
    if guest_nofile != [NOFILE, NOFILE] and error is None:
        error = "guest nofile limits not confirmed"
    return {"step": name, "runtime": runtime, "command": command, "exit": code,
            "process": timing, "host_wall_s": elapsed, "cgroup": sample,
            "cgroup_peak_complete": exact, "docker_oom_killed": state.get("OOMKilled", False),
            "guest_nofile": guest_nofile,
            "successful": guest_nofile == [NOFILE, NOFILE] and complete(
                code, timing, sample, exact, state.get("OOMKilled", False)),
            "error": error, "evidence_directory": str(result)}


def hash_file(path):
    with path.open("rb") as f:
        return {"bytes": path.stat().st_size, "sha256": hashlib.file_digest(f, "sha256").hexdigest()}


def compression_profile(path, raw):
    """Report host gzip-1 cost separately from a measured step; check every decoded byte."""
    with tempfile.TemporaryFile() as compressed:
        started = time.monotonic()
        with path.open("rb") as source, gzip.GzipFile(filename="", mode="wb", fileobj=compressed,
                                                       compresslevel=1, mtime=0) as target:
            shutil.copyfileobj(source, target, length=1 << 20)
        compressed.flush()
        compression_wall = time.monotonic() - started
        compressed_bytes = compressed.tell()
        compressed.seek(0)
        started = time.monotonic()
        digest = hashlib.sha256()
        decoded_bytes = 0
        with gzip.GzipFile(mode="rb", fileobj=compressed) as decoded:
            while chunk := decoded.read(1 << 20):
                digest.update(chunk)
                decoded_bytes += len(chunk)
        decompression_wall = time.monotonic() - started
        decoded_hash = digest.hexdigest()
        if decoded_bytes != raw["bytes"] or decoded_hash != raw["sha256"]:
            raise ValueError("gzip export roundtrip differs from the full original")
    return {"codec": "gzip", "level": 1, "zlib_version": zlib.ZLIB_RUNTIME_VERSION,
            "compressed_bytes": compressed_bytes, "decoded_bytes": decoded_bytes,
            "decoded_sha256": decoded_hash, "roundtrip_verified": True,
            "compression_wall_s": compression_wall, "decompression_wall_s": decompression_wall}


def step_artifacts(name, dest, desc):
    if name.startswith("build:"):
        result = hash_file(dest / "out.olean")
        if not result["bytes"]:
            raise ValueError("build produced an empty .olean")
        return {"olean": result}
    if name.startswith("export:"):
        result = hash_file(dest / "stdout")
        if not result["bytes"]:
            raise ValueError("export is empty")
        with (dest / "stdout").open() as f:
            meta = json.loads(f.readline())["meta"]["lean"]
        if meta["githash"] != desc["lean_githash"]:
            raise ValueError("export toolchain hash mismatch")
        return {"export": result}
    return {}


def run_pair(image, runtime, library, desc, timer, root, report, timeout, measure_compression=False,
             measure_import_deltas=False, controls_first=False):
    inputs = root / "input"
    inputs.mkdir(parents=True)
    for module, text in sources().items():
        (inputs / f"{module}.lean").write_text(text)
    (inputs / "comparator.json").write_text(json.dumps(comparator_config(), indent=2) + "\n")
    ch, sol = root / "challenge", root / "solution"
    ch.mkdir()
    sol.mkdir()
    control_inputs, control_modules = {}, {}
    if measure_import_deltas:
        for role, module in (("challenge", CHALLENGE), ("solution", SOLUTION)):
            control_inputs[role] = root / f"input-{role}-import-only"
            shutil.copytree(inputs, control_inputs[role])
            (control_inputs[role] / f"{module}.lean").write_text(import_only_sources()[module])
            control_modules[role] = root / f"{role}-import-only"
            control_modules[role].mkdir()
    env = {"PATH": f"{TOOLCHAIN}/bin:/usr/bin:/bin", "LEAN_SYSROOT": TOOLCHAIN,
           "LEAN_ABORT_ON_PANIC": "1", "HOME": "/tmp", "LANG": "C.UTF-8"}
    lp = lean_path(desc["lean_path"])
    entries = []
    def step(name, command, extra=(), path=lp, extra_env=None, source_dir=inputs, compare=None):
        dest = root / name.replace(":", "-")
        row = trial(image, runtime, name, command, [(library, ENV_ROOT), (source_dir, "/bench/input")] + list(extra),
                    dict(env, LEAN_PATH=path) if extra_env is None else extra_env, timer, dest, timeout)
        if measure_import_deltas:
            row["control_order"] = "controls_first" if controls_first else "proof_first"
        entries.append(row)
        if row["successful"]:
            try:
                row.update(step_artifacts(name, dest, desc))
                if measure_import_deltas and name.startswith("export:") and "--describe-out" in command:
                    row["description"] = hash_file(dest / "describe.jsonl")
                if compare is not None:
                    row["export_matches"] = row["export"] == compare["export"]
                    row["compared_export_step"] = compare["step"]
                    if not row["export_matches"]:
                        raise ValueError("export differs when only description output changes")
            except (OSError, ValueError, KeyError) as exc:
                row.update(successful=False, error=f"missing or invalid output: {exc}")
        if measure_compression and row["successful"] and name in ("export:challenge", "export:solution"):
            try:
                row["compression"] = compression_profile(dest / "stdout", row["export"])
            except (OSError, EOFError, ValueError, zlib.error) as exc:
                row["compression"] = {"codec": "gzip", "level": 1, "roundtrip_verified": False,
                                      "error": str(exc)}
        report.write(json.dumps(row) + "\n")
        report.flush()
        print(f"{runtime} {name}: {row['process'].get('wall_s')} s; "
              f"peak={row['cgroup']['memory_peak_bytes'] if row['cgroup'] else None}; exit={row['exit']}", flush=True)
        return row["successful"], dest
    def build(module, role, sealed, visible, path, source_dir=inputs):
        ok, dest = step(f"build:{role}", [f"{TOOLCHAIN}/bin/lean", "-R", "/bench/input",
                                          "-o", "/result/out.olean", f"/bench/input/{module}.lean"],
                        visible, path, source_dir=source_dir)
        if ok:
            shutil.copyfile(dest / "out.olean", sealed / f"{module}.olean")
        return ok
    def measured_build(module, role, sealed, visible, path):
        def control():
            return build(module, f"{role}-import-only", control_modules[role], visible, path,
                         control_inputs[role])
        if measure_import_deltas and controls_first:
            control_ok[role] = control()
        ok = build(module, role, sealed, visible, path)
        if measure_import_deltas and not controls_first:
            control_ok[role] = control()
        return ok

    def measured_export(module, role, visible, path, control_visible):
        def control_export():
            if measure_import_deltas and control_ok[role]:
                step(f"export:{role}-import-only", export_command(module), control_visible, path,
                     source_dir=control_inputs[role])
        if controls_first:
            control_export()
        if measure_import_deltas and controls_first:
            other_ok, _ = step(f"export:{role}-no-describe", export_command(module, False), visible, path)
            other = entries[-1] if other_ok else None
            ok, dest = step(f"export:{role}", export_command(module), visible, path, compare=other)
        else:
            ok, dest = step(f"export:{role}", export_command(module), visible, path)
            proof = entries[-1] if ok else None
            if measure_import_deltas:
                step(f"export:{role}-no-describe", export_command(module, False), visible, path, compare=proof)
        if not controls_first:
            control_export()
        return ok, dest

    control_ok = {}
    ch_mount = [(ch, "/bench/challenge")]
    sol_mount = [(sol, "/bench/solution")]
    if not measured_build(CHALLENGE, "challenge", ch, [], lp):
        return False
    if not measured_build(SOLUTION, "solution", sol, ch_mount, lp + ":/bench/challenge"):
        return False
    ch_control = [(control_modules["challenge"], "/bench/challenge")] if measure_import_deltas else []
    sol_control = [(control_modules["solution"], "/bench/solution")] if measure_import_deltas else []
    ok, ch_export = measured_export(CHALLENGE, "challenge", ch_mount, lp + ":/bench/challenge", ch_control)
    if not ok:
        return False
    both = ch_mount + sol_mount
    pair_path = lp + ":/bench/solution:/bench/challenge"
    ok, sol_export = measured_export(SOLUTION, "solution", both, pair_path, ch_mount + sol_control)
    if not ok:
        return False
    if not step("check:modules", [MODCHECK, CHALLENGE, SOLUTION], both, pair_path)[0]:
        return False
    controls_ready = measure_import_deltas and all(control_ok.values())
    if controls_ready:
        controls_ready = step("check:modules-import-only", [MODCHECK, CHALLENGE, SOLUTION],
                              ch_control + sol_control, pair_path)[0]
    # Keep the established process-per-module measurement. The matched shared-mode control
    # uses the same signed binary and arguments as the full shared replay, with separate files.
    for name, binary in KERNELS.items():
        command = ["/bin/sh", "-ec", 'tool=$1; shift; for m do "$tool" -v "$m"; done',
                   "replay", binary, CHALLENGE, SOLUTION]
        step(name, command, both, pair_path)
        if measure_import_deltas:
            shared = [binary, "-v", CHALLENGE, SOLUTION]
            if controls_ready and controls_first:
                step(f"{name}:shared-import-only", shared, ch_control + sol_control, pair_path)
            step(f"{name}:shared", shared, both, pair_path)
            if controls_ready and not controls_first:
                step(f"{name}:shared-import-only", shared, ch_control + sol_control, pair_path)
    step("compare:comparator", comparator_command(), [(ch_export, "/bench/challenge-export"),
         (sol_export, "/bench/solution-export")], extra_env={"PATH": f"{COMP_TOOLCHAIN}/bin:/usr/bin:/bin",
         "TMPDIR": "/tmp", "HOME": "/tmp", "LEAN_ABORT_ON_PANIC": "1", "LANG": "C.UTF-8"})
    return all(row["successful"] and ("compression" not in row or row["compression"]["roundtrip_verified"])
               for row in entries)


def main():
    a = argparse.ArgumentParser(description=__doc__)
    for name in ("library", "library-commit", "verify", "verify-commit"):
        a.add_argument(f"--{name}", required=True)
    a.add_argument("--library-build-commit",
                   help="for ADR 0033's exact resumed image, its original OCI build revision; "
                        "otherwise defaults to --library-commit")
    a.add_argument("--runtime", choices=["runc", "runsc"], action="append")
    a.add_argument("--runs", type=int, default=1)
    a.add_argument("--timeout", type=int, default=900)
    a.add_argument("--measure-compression", action="store_true",
                   help="report host gzip-1 size and time of each full export, with a verified roundtrip")
    a.add_argument("--measure-import-deltas", action="store_true",
                   help="matched ordinary import-only builds, exports and shared kernel controls")
    a.add_argument("--out", type=Path, required=True)
    args = a.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        a.error("requires real Linux amd64, no emulation")
    if len(os.sched_getaffinity(0)) < CPUS:
        a.error("host must have at least two CPUs available")
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True).strip():
        a.error("run the recorded harness from a clean git checkout")
    if not (1 <= args.runs <= 10 and 1 <= args.timeout <= 1800):
        a.error("runs must be 1–10 and timeout 1–1800 seconds")
    runtimes = list(dict.fromkeys(args.runtime or ["runc", "runsc"]))
    info = json.loads(output("info", "--format", "{{json .}}"))
    if info["CgroupVersion"] != "2" or not all(r in info["Runtimes"] for r in runtimes):
        a.error("Docker needs cgroup v2 and the requested runtimes")
    runtime_info = {r: info["Runtimes"][r] for r in runtimes}
    if "runsc" in runtimes:
        executable = runtime_info["runsc"].get("path", "")
        if not executable or Path(executable).name != "runsc":
            a.error("runsc must name the pinned gVisor executable")
        version = subprocess.run([executable, "--version"], check=True, capture_output=True,
                                 text=True, timeout=10).stdout.strip()
        if "20261012.0" not in version:
            a.error("use gVisor release 20261012.0 (see gvisor-imports/common.py)")
        runtime_info["runsc"]["version_output"] = version
    args.out = args.out.resolve()
    args.out.mkdir()
    images = {"verify": signed_image(args.verify, "qed-verify", args.verify_commit, args.out),
               "library": signed_image(args.library, "qed-env", args.library_commit, args.out,
                                      args.library_build_commit)}
    with tempfile.TemporaryDirectory(prefix="qed-step-profile-") as tmp:
        work = Path(tmp)
        library = work / "library"
        library.mkdir()
        desc = extract_library(images["library"]["id"], library)
        got = output("run", "--rm", *sandbox("runc"), "--entrypoint", f"{TOOLCHAIN}/bin/lean",
                     images["verify"]["id"], "--githash")
        if got != desc["lean_githash"]:
            raise ValueError("verifier's Lean hash differs from source-built library")
        core = json.loads(output("run", "--rm", *sandbox("runc"), "--entrypoint", "/bin/cat",
                                images["verify"]["id"], "/opt/qed/environments/env-v4.33.1-core.json"))
        if (core["exporter"], core["module_check"], core["comparator"]["lake"]) != (
            EXPORTER, MODCHECK, f"{COMP_TOOLCHAIN}/bin/lake"
        ) or not set(KERNELS.values()) <= {k["argv"][0] for k in core["kernels"]}:
            raise ValueError("signed verifier tools differ from this harness's step commands")
        if args.measure_import_deltas:
            capable = {k["argv"][0] for k in core["kernels"] if k.get("shared_module_imports") is True}
            if not set(KERNELS.values()) <= capable:
                raise ValueError("the signed verifier must advertise both shared module kernels")
        timer = work / "timer"
        subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror", "-static", str(HERE / "timer.c"),
                        "-o", str(timer)], check=True, timeout=120)
        (args.out / "inputs.json").write_text(json.dumps({"images": images, "library": desc,
            "runtimes": runtime_info, "host": platform.platform(), "logical_cpus": len(os.sched_getaffinity(0)),
            "profile_tree": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(), "cpu_limit": CPUS,
            "memory_limit_bytes": MEMORY, "swap_limit_bytes": 0, "runs": args.runs,
            "timeout_s": args.timeout, "measure_compression": args.measure_compression,
            "measure_import_deltas": args.measure_import_deltas,
            "control_order": ("alternate: controls_first on odd repetitions, proof_first on even"
                              if args.measure_import_deltas else None)}, indent=2) + "\n")
        success = True
        with (args.out / "steps.jsonl").open("w") as report:
            for n in range(1, args.runs + 1):
                # Interleave runtimes between repetitions; do not claim a cold-cache measurement.
                for runtime in runtimes if n % 2 else reversed(runtimes):
                    ok = run_pair(images["verify"]["id"], runtime, library, desc, timer,
                                  args.out / f"{runtime}-{n}", report, args.timeout, args.measure_compression,
                                  args.measure_import_deltas, controls_first=n % 2 == 1)
                    success = success and ok
    return 0 if success else 1


if __name__ == "__main__":
    raise SystemExit(main())
