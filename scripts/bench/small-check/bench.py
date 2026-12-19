#!/usr/bin/env python3
"""Where the time of one small QED check goes, natively (Docker runc) and under gVisor (runsc).

Bench only, on a disposable GitHub-hosted runner (bench/small-check-latency). Every command runs
in a fresh container with a step pod's limits (2 CPU, 10 GiB, no network, uid 65534, read-only
root). A static timer inside the container measures the command; the host measures the whole
`docker run`, so outer minus inner is the sandbox's own start and stop.

  bench.py core --verify IMG --timer T --out DIR --course web/courses/lean-4-from-scratch.json
  bench.py fc   --verify IMG --timer T --out DIR --env-dir DIR --repo DIR --proof proofs/x.lean
  bench.py cr   --verify IMG --out DIR [--env-dir DIR --repo DIR --proof proofs/x.lean]
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import time

NOFILE = 1048576
MEM = "10g"
LEAN36 = "/opt/lean/v4.36.0/bin/lean"
LEAN33 = "/opt/lean/v4.33.1/bin/lean"
TC33 = "/opt/lean/v4.33.1"
QV = "/usr/local/bin/qed-verify"
ENV36 = "/opt/qed/environments/env-v4.36.0-core.json"
FC_ID = "v4.33.1-fc-9097e2f9"
FC_ROOT = f"/opt/env/{FC_ID}"
EXPORT33 = "/opt/qed-export/v4.33.1/bin/qed-export"
MODCHECK33 = "/opt/qed-export/v4.33.1/bin/qed-modcheck"
LC33 = "/opt/qed-export/v4.33.1/bin/qed-leanchecker"
L4L33 = "/opt/lean4lean/v4.33.1/bin/qed-lean4lean"
L4L_ARGS = ["--config:whnf=1000000000", "--config:lazyDelta=1000000000"]
PRIMITIVES = (
    "propext", "Classical.choice", "Quot.sound", "Quot", "Quot.mk", "Quot.lift",
    "Quot.ind", "Nat.add", "Nat.sub", "Nat.mul", "Nat.pow", "Nat.gcd", "Nat.div",
    "Nat.mod", "Nat.beq", "Nat.ble", "Nat.land", "Nat.lor", "Nat.xor", "Nat.shiftLeft",
    "Nat.shiftRight", "String.ofList", "Char.ofNat", "List", "eagerReduce", "Nat",
    "String", "String.mk", "Char", "optParam", "autoParam", "semiOutParam", "outParam",
)
RUNTIMES = ("runc", "runsc")
HERE = Path(__file__).resolve().parent


def slug(s):
    return re.sub(r"[^A-Za-z0-9_.-]+", "_", s)[:60]


def tail(path, n=3000):
    try:
        return Path(path).read_bytes()[-n:].decode(errors="replace")
    except OSError:
        return ""


def drop_caches():
    subprocess.run(["sync"], check=False)
    subprocess.run(["sudo", "sh", "-c", "echo 3 > /proc/sys/vm/drop_caches"], check=True)


class Bench:
    def __init__(self, image, out, timer):
        self.image, self.out, self.timer = image, Path(out), timer
        self.out.mkdir(parents=True, exist_ok=True)
        self.records = []
        self.jsonl = (self.out / "records.jsonl").open("a")

    def note(self, **kw):
        self.jsonl.write(json.dumps({"note": True, **kw}) + "\n")
        self.jsonl.flush()
        print(json.dumps(kw)[:1500], flush=True)

    def box(self, runtime, name, argv, mounts=(), env=(), timeout=1200, shell=None, **meta):
        res = self.out / "runs" / f"{len(self.records):04d}-{runtime}-{slug(name)}"
        res.mkdir(parents=True)
        os.chmod(res, 0o777)
        args = ["docker", "run", "--rm", "--runtime", runtime, "--network", "none",
                "--cpus", "2", "--memory", MEM, "--memory-swap", MEM,
                "--ulimit", f"nofile={NOFILE}:{NOFILE}", "--user", "65534:65534",
                "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--read-only",
                "--tmpfs", "/tmp:rw,exec,size=6g", "--workdir", "/tmp", "-e", "HOME=/tmp",
                "-v", f"{self.timer}:/qed-timer:ro", "-v", f"{res}:/res:rw"]
        for src, dst, mode in mounts:
            args += ["-v", f"{src}:{dst}:{mode}"]
        for k, v in env:
            args += ["-e", f"{k}={v}"]
        command = ["/bin/sh", "-c", shell] if shell else list(argv)
        args += ["--entrypoint", "/qed-timer", self.image, "/res/time.json", "/res/out.log", *command]
        t0 = time.monotonic()
        try:
            p = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
            code, err = p.returncode, p.stderr
        except subprocess.TimeoutExpired:
            code, err = "timeout", ""
        outer = time.monotonic() - t0
        inner = {}
        if (res / "time.json").exists():
            inner = json.loads((res / "time.json").read_text())
        rec = {"runtime": runtime, "name": name, "outer_s": round(outer, 4), **inner,
               "docker_exit": code, "res": str(res.relative_to(self.out)), **meta}
        if code != 0:
            rec["docker_err"] = err[-1500:]
            rec["log_tail"] = tail(res / "out.log")
        self.records.append(rec)
        self.jsonl.write(json.dumps(rec) + "\n")
        self.jsonl.flush()
        print(json.dumps({k: rec.get(k) for k in ("runtime", "name", "outer_s", "wall_s", "user_s",
                                                  "rss_kib", "exit", "docker_exit")}), flush=True)
        if code != 0:
            print(rec.get("log_tail", "")[-1500:], rec.get("docker_err", "")[-800:], flush=True)
        return rec, res


# ---------------------------------------------------------------------------------------------
# Inputs


def name_examples(text, k):
    out = []
    for line in text.split("\n"):
        if line.startswith("example"):
            out.append(f"theorem qed_example_{k}{line[len('example'):]}")
            k += 1
        else:
            out.append(line)
    return "\n".join(out), k


def course_file(course, code, n):
    """The file QED checks for a course task with the course's own solution
    (crates/qed-web/src/course.rs, `Course::file`, without equivalence tasks)."""
    e = next(x for x in course["episodes"] if x["code"] == code)
    t = e["tasks"][n - 1]
    given, k = name_examples(t.get("given", ""), 1)
    after, k = name_examples(t.get("after", ""), k)
    region = (t.get("solution") or t.get("starter") or "").replace("\r\n", "\n").strip("\n").rstrip()
    region, _ = name_examples(region, k)
    s = f"-- {course['title']}, episode {code}, task {n}\n"
    if t.get("preamble", "").strip():
        s += t["preamble"].rstrip() + "\n"
    s += "\n"
    if given.strip():
        s += given.rstrip() + "\n"
    s += region + "\n"
    if after.strip():
        s += "\n" + after.rstrip() + "\n"
    return s


def revision(toolchain, lean):
    source = {"schema": "qed.source/v1", "toolchain": toolchain, "lean": lean, "citation": None}
    digest = hashlib.sha256(json.dumps(source, separators=(",", ":"), ensure_ascii=False)
                            .encode()).hexdigest()
    return {"revision": digest, "source": source}


def header(text):
    """The import header of a Lean file: (import lines, module names, body)."""
    lines = text.split("\n")
    i, imports, mods, in_block = 0, [], [], False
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
                imports.append(lines[i])
                mods += s.split("import", 1)[1].split()
        else:
            break
        i += 1
    return imports, [m for m in mods if m not in ("all",)], "\n".join(lines[i:])


# ---------------------------------------------------------------------------------------------
# Attestation


def steps_of(att_path):
    try:
        att = json.loads(Path(att_path).read_text())
    except (OSError, ValueError):
        return None
    steps = [{"name": s["name"], "kind": s.get("kind"), "wall_ms": s.get("wall_ms"),
              "cpu_ms": s.get("cpu_ms"), "peak_memory_bytes": s.get("peak_memory_bytes"),
              "exit": s.get("exit_code"), "verdict": s.get("verdict"), "counts": s.get("counts"),
              "started_at": s.get("started_at"), "finished_at": s.get("finished_at")}
             for s in att.get("steps", [])]
    return {"result": att.get("claim", {}).get("result") or att.get("run", {}).get("result"),
            "profile": att.get("environment", {}).get("kernel_profile"), "steps": steps}


# ---------------------------------------------------------------------------------------------
# v4.36.0-core: a course check


def core(b, args):
    course = json.loads(Path(args.course).read_text())
    inputs = {
        "trivial": "theorem qed_trivial : True := trivial\n",
        "course_0_1_t1": course_file(course, "0.1", 1),
        "course_P_5_t1": course_file(course, "P.5", 1),
    }
    ind = b.out / "core-in"
    ind.mkdir(exist_ok=True)
    (ind / "prelude_only.lean").write_text("prelude\n")
    (ind / "empty.lean").write_text("\n")
    for name, text in inputs.items():
        (ind / f"{name}.lean").write_text(text)
        (ind / f"{name}.qed.json").write_text(json.dumps(revision("leanprover/lean4:v4.36.0", text)))
        sig = ind / f"sig-{name}"
        sig.mkdir(exist_ok=True)
        _, _, body = header(text)
        (sig / "input.lean").write_text(body)
        os.chmod(sig, 0o777)
    shutil.copy(HERE / "elab.lean", ind / "elab.lean")
    os.chmod(ind, 0o755)
    m = [(ind, "/in", "ro")]
    atts = []
    for rep in range(args.reps):
        for rt in RUNTIMES:
            b.box(rt, "sandbox start+stop (/bin/true)", ["/bin/true"], rep=rep)
            b.box(rt, "lean --version (process start)", [LEAN36, "--version"], rep=rep)
            b.box(rt, "lean prelude-only file", [LEAN36, "/in/prelude_only.lean"], m, rep=rep)
            b.box(rt, "lean empty file (import Init)", [LEAN36, "/in/empty.lean"], m, rep=rep)
            for name in inputs:
                b.box(rt, f"lean -o {name}", [LEAN36, "-R", "/in", "-o", "/tmp/o.olean",
                                              f"/in/{name}.lean"], m, rep=rep, input=name)
                rec, res = b.box(rt, f"qed-verify run {name}",
                                 [QV, "run", "--sandbox", "none", "--revision", f"/in/{name}.qed.json",
                                  "--env", ENV36, "--out", "/res/att.json", "--blobs", "/tmp/blobs",
                                  "--work", "/tmp/work"], m, rep=rep, input=name)
                st = steps_of(res / "att.json")
                b.note(kind="attestation", runtime=rt, rep=rep, input=name, outer_s=rec["outer_s"],
                       result=(st or {}).get("result"),
                       steps=[(s_["name"], s_["wall_ms"], s_["cpu_ms"], s_["verdict"], s_["exit"])
                              for s_ in (st or {}).get("steps", [])])
                atts.append({"runtime": rt, "rep": rep, "input": name, "outer_s": rec["outer_s"],
                             "wall_s": rec.get("wall_s"), "attestation": st})
            # A warm process: import Init (+ Lean for the frontend), then elaborate the file body.
            for name in inputs:
                b.box(rt, f"warm-elab {name}", [LEAN36, "--run", "/in/elab.lean", "Init",
                                                 f"/sig", "nowait"],
                      [(ind, "/in", "ro"), (ind / f"sig-{name}", "/sig", "rw")],
                      [("LEAN_SYSROOT", "/opt/lean/v4.36.0")], rep=rep, input=name)
                try:
                    b.note(kind="elab", name=f"warm-elab {name}", runtime=rt, rep=rep,
                           elab=json.loads((ind / f"sig-{name}" / "elab.json").read_text()))
                    (ind / f"sig-{name}" / "elab.json").unlink()
                except (OSError, ValueError):
                    pass
            # What a warm exporter would pay: import Init and the run's compiled module again.
            work = Path(args.scratch) / f"core-work-{rt}-{rep}"
            (work / "sig").mkdir(parents=True)
            (work / "sig" / "input.lean").write_text("theorem qed_probe : True := trivial\n")
            for d in (work, work / "sig"):
                os.chmod(d, 0o777)
            b.box(rt, "lean -o course_P_5_t1 into a work directory",
                  [LEAN36, "-R", "/in", "-o", "/work/course_P_5_t1.olean", "/in/course_P_5_t1.lean"],
                  [(ind, "/in", "ro"), (work, "/work", "rw")], rep=rep)
            b.box(rt, "warm-reimport Init with the course module", [LEAN36, "--run", "/in/elab.lean",
                                                                    "Init", "/sig", "nowait",
                                                                    "course_P_5_t1"],
                  [(ind, "/in", "ro"), (work, "/work", "ro"), (work / "sig", "/sig", "rw")],
                  [("LEAN_SYSROOT", "/opt/lean/v4.36.0"), ("LEAN_PATH", "/work")], rep=rep)
            try:
                b.note(kind="elab", name="warm-reimport Init with the course module", runtime=rt,
                       rep=rep, elab=json.loads((work / "sig" / "elab.json").read_text()))
            except (OSError, ValueError):
                pass
    (b.out / "core-attestations.json").write_text(json.dumps(atts, indent=1))


# ---------------------------------------------------------------------------------------------
# v4.33.1-fc-9097e2f9: a Formal Conjectures solution


def fc_inputs(args, ind):
    """The solution, the run's own modules it imports (the challenge chain), in build order,
    and the library modules the chain imports."""
    lib = Path(args.env_dir) / "lib" / "lean"
    repo = Path(args.repo)
    text = (repo / args.proof).read_text()
    imports, mods, body = header(text)
    local, lib_imports, seen = [], [], set()

    def find(mod):
        # tools/oma_stage.lean: OMAStatements.S_<k> is statements/<stem>.lean, OMAReductions.R_<k>
        # reductions/<stem>.lean, with every non-alphanumeric character of <stem> replaced by '_'.
        parts = mod.split(".")
        libs = {"OMAStatements": ("statements/", "S_"), "OMAReductions": ("reductions/", "R_")}
        if len(parts) == 2 and parts[0] in libs:
            d, pre = libs[parts[0]]
            hits = [p for p in args.tree if p.startswith(d) and p.endswith(".lean") and
                    pre + re.sub(r"[^A-Za-z0-9]", "_", Path(p).stem) == parts[1]]
            print(f"{mod}: {hits[:3]}", flush=True)
            if hits:
                return hits[0]
        rel = mod.replace(".", "/") + ".lean"
        hits = [p for p in args.tree if p.endswith("/" + rel) or p == rel]
        if hits:
            return hits[0]
        last = mod.split(".")[-1]
        stems = {last, last.removeprefix("S_"), last.removeprefix("S_").replace("_", "-")}
        hits = [p for p in args.tree if p.endswith(".lean") and not p.startswith("proofs/")
                and Path(p).stem.replace("_", "-") in {s.replace("_", "-") for s in stems}]
        print(f"{mod}: candidates {hits[:10]}", flush=True)
        return hits[0] if hits else None

    def resolve(mod):
        if mod in seen:
            return
        seen.add(mod)
        if (lib / (mod.replace(".", "/") + ".olean")).exists() or mod.split(".")[0] in (
                "Init", "Std", "Lean", "Lake"):
            lib_imports.append(mod)
            return
        path = find(mod)
        if not path:
            print(f"warning: cannot resolve import {mod}", flush=True)
            return
        src = subprocess.run(["git", "-C", str(repo), "show", f"HEAD:{path}"],
                             capture_output=True, text=True, check=True, timeout=300,
                             env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}).stdout
        for m2 in header(src)[1]:
            resolve(m2)
        rel = mod.replace(".", "/") + ".lean"
        (ind / rel).parent.mkdir(parents=True, exist_ok=True)
        (ind / rel).write_text(src)
        local.append((mod, path))

    for m_ in mods:
        resolve(m_)
    print("local modules:", local, "library imports:", lib_imports, flush=True)
    return text, body, [m for m, _ in local], lib_imports, local


def full_imports(args):
    """The library's own roots that exist in the image, from `--imports`."""
    lib = Path(args.env_dir) / "lib" / "lean"
    have = [m for m in args.imports.split(",") if (lib / (m.replace(".", "/") + ".olean")).exists()]
    print("full imports:", have, "of", args.imports, flush=True)
    return have


def fcfull(b, args):
    """`import Mathlib` and the Formal Conjectures root, cold and warm page cache."""
    ind = b.out / "fcfull-in"
    ind.mkdir(exist_ok=True)
    mods = full_imports(args)
    (ind / "Full.lean").write_text("".join(f"import {m}\n" for m in mods))
    for d in [ind, *ind.rglob("*")]:
        os.chmod(d, 0o755 if d.is_dir() else 0o644)
    m = [(Path(args.env_dir), FC_ROOT, "ro"), (ind, "/in", "ro")]
    e = [("LEAN_PATH", f"{FC_ROOT}/lib/lean:{TC33}/lib/lean"), ("LEAN_SYSROOT", TC33)]
    lib = Path(args.env_dir) / "lib" / "lean"
    olean = sum(p.stat().st_size for p in lib.rglob("*.olean"))
    b.note(kind="sizes", runtime="host", rep=0, sizes={"library .olean bytes": olean,
                                                         "imports": mods})
    for rep in range(args.reps):
        for rt in RUNTIMES:
            drop_caches()
            b.box(rt, "import Mathlib and FC root, cold page cache", [LEAN33, "/in/Full.lean"], m, e,
                  rep=rep)
            b.box(rt, "import Mathlib and FC root, warm page cache", [LEAN33, "/in/Full.lean"], m, e,
                  rep=rep)


def fc(b, args):
    env_dir = Path(args.env_dir)
    ind = b.out / "fc-in"
    ind.mkdir(exist_ok=True)
    text, body, local, lib_imports, local_paths = fc_inputs(args, ind)
    sub = "QedSubmission"
    (ind / f"{sub}.lean").write_text(text)
    (ind / "QedImportOnly.lean").write_text("".join(f"import {m}\n" for m in lib_imports))
    sig = ind / "sig"
    sig.mkdir(exist_ok=True)
    (sig / "input.lean").write_text(body)
    shutil.copy(HERE / "elab.lean", ind / "elab.lean")
    for d in [ind, *ind.rglob("*")]:
        os.chmod(d, 0o777 if d.is_dir() else 0o644)
    (b.out / "fc-inputs.json").write_text(json.dumps(
        {"proof": args.proof, "local_modules": local_paths, "library_imports": lib_imports,
         "bytes": len(text), "sha256": hashlib.sha256(text.encode()).hexdigest()}, indent=1))
    lp = f"{FC_ROOT}/lib/lean:{TC33}/lib/lean"
    prims = " ".join(f"--also {p}" for p in PRIMITIVES)
    for rep in range(args.reps):
        for rt in RUNTIMES:
            work = Path(args.scratch) / f"fc-work-{rt}-{rep}"
            work.mkdir(parents=True)
            os.chmod(work, 0o777)
            m = [(env_dir, FC_ROOT, "ro"), (ind, "/in", "ro"), (work, "/work", "rw")]
            e = [("LEAN_PATH", f"/work:{lp}"), ("LEAN_SYSROOT", TC33)]
            b.box(rt, "sandbox start+stop (/bin/true)", ["/bin/true"], rep=rep)
            drop_caches()
            b.box(rt, "import library (Mathlib, FC), cold page cache", [LEAN33, "/in/QedImportOnly.lean"],
                  m, e, rep=rep)
            b.box(rt, "import library (Mathlib, FC), warm page cache", [LEAN33, "/in/QedImportOnly.lean"],
                  m, e, rep=rep)
            for mod in local:
                rel = mod.replace(".", "/")
                b.box(rt, "build:challenge (one module)", None, m, e, rep=rep, module=mod, shell=(
                    f"mkdir -p /work/$(dirname {rel}) && exec {LEAN33} -R /in -o /work/{rel}.olean "
                    f"/in/{rel}.lean"))
            b.box(rt, "build:solution (imports challenge, elaborates proof)",
                  [LEAN33, "-R", "/in", "-o", "/work/QedSubmission.olean", "/in/QedSubmission.lean"],
                  m, e, rep=rep)
            b.box(rt, "build import-only control module", [LEAN33, "-R", "/in", "-o",
                                                           "/work/QedImportOnly.olean",
                                                           "/in/QedImportOnly.lean"], m, e, rep=rep)
            b.box(rt, "export:solution (closure, with describe)", None, m, e, rep=rep, shell=(
                f"exec {EXPORT33} --describe-out /work/describe.jsonl {prims} {sub} "
                f"> /work/export.ndjson"))
            if local:
                b.box(rt, "export:challenge (closure, with describe)", None, m, e, rep=rep, shell=(
                    f"exec {EXPORT33} --describe-out /work/describe-c.jsonl {prims} {' '.join(local)} "
                    f"> /work/export-c.ndjson"))
            b.box(rt, "export import-only control", None, m, e, rep=rep, shell=(
                f"exec {EXPORT33} --describe-out /work/describe0.jsonl {prims} QedImportOnly "
                f"> /work/export0.ndjson"))
            sizes = {}
            for f in ("export.ndjson", "describe.jsonl", "export-c.ndjson", "export0.ndjson",
                      "describe0.jsonl", "QedSubmission.olean"):
                p = work / f
                if p.exists():
                    sizes[f] = {"bytes": p.stat().st_size, "lines": sum(1 for _ in p.open("rb"))}
            b.note(kind="sizes", runtime=rt, rep=rep, sizes=sizes)
            b.box(rt, "check:modules (qed-modcheck)", [MODCHECK33, *local, sub], m, e, rep=rep)
            for mod in [*local, sub]:
                b.box(rt, "kernel lean-4.33.1 module replay", [LC33, mod], m, e, rep=rep, module=mod)
                b.box(rt, "kernel lean4lean-4.33.1 module replay", [L4L33, *L4L_ARGS, mod], m, e,
                      rep=rep, module=mod)
            b.box(rt, "kernel lean-4.33.1 on import-only control", [LC33, "QedImportOnly"], m, e,
                  rep=rep)
            b.box(rt, "kernel lean4lean-4.33.1 on import-only control",
                  [L4L33, *L4L_ARGS, "QedImportOnly"], m, e, rep=rep)
            b.box(rt, "analyze proxy: qed-verify inspect solution export", None, m, e, rep=rep,
                  shell=f"exec {QV} inspect /work/export.ndjson > /dev/null")
            b.box(rt, "advisory export kernel leanchecker 4.36 on solution closure",
                  ["/opt/lean/v4.36.0/bin/leanchecker", "--silent", "--from-export",
                   "/work/export.ndjson"], m, e, rep=rep)
            sigr = Path(args.scratch) / f"fc-sig-{rt}-{rep}"
            shutil.copytree(sig, sigr)
            os.chmod(sigr, 0o777)
            b.box(rt, "warm-elab: import library, re-import with challenge, elaborate proof",
                  [LEAN33, "--run", "/in/elab.lean", ",".join(["Lean", *lib_imports]), "/sig", "nowait",
                   ",".join(local)],
                  [*m, (sigr, "/sig", "rw")], e, rep=rep)
            try:
                b.note(kind="elab", name="warm-elab FC proof", runtime=rt, rep=rep,
                       elab=json.loads((sigr / "elab.json").read_text()))
            except (OSError, ValueError):
                pass
            # The challenge's statement elaborated as source on top of the library, then the proof.
            sigs = Path(args.scratch) / f"fc-sigsrc-{rt}-{rep}"
            sigs.mkdir()
            (sigs / "input.lean").write_text("\n".join(
                [header((ind / (m_.replace(".", "/") + ".lean")).read_text())[2] for m_ in local]
                + [body]))
            os.chmod(sigs, 0o777)
            os.chmod(sigs / "input.lean", 0o644)
            b.box(rt, "warm-elab: import library, elaborate challenge source and proof",
                  [LEAN33, "--run", "/in/elab.lean", ",".join(["Lean", *lib_imports]), "/sig", "nowait"],
                  [*m, (sigs, "/sig", "rw")], e, rep=rep)
            try:
                b.note(kind="elab", name="warm-elab FC challenge source + proof", runtime=rt, rep=rep,
                       elab=json.loads((sigs / "elab.json").read_text()))
            except (OSError, ValueError):
                pass
            for f in ("export0.ndjson", "export-c.ndjson"):
                (work / f).unlink(missing_ok=True)


# ---------------------------------------------------------------------------------------------
# runsc checkpoint and restore of a Lean process that already imported its environment


RS_ROOT = "/run/qed-bench-runsc"
WAIT_LEAN = """def qedWait : IO Unit := do
  IO.FS.writeFile "/sig/ready" ""
  repeat
    if (← System.FilePath.pathExists "/sig/go") then break
    IO.sleep 1
  IO.FS.writeFile "/sig/done" ""

#eval qedWait
"""


def runsc(*args, timeout=900, **kw):
    cmd = ["sudo", "runsc", "--root", RS_ROOT, "--platform=systrap", "--network=none",
           "--ignore-cgroups", f"--fdlimit={NOFILE}", *args]
    t0 = time.monotonic()
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, **kw)
    return p, time.monotonic() - t0


def bundle(path, rootfs, argv, envs, mounts):
    path.mkdir(parents=True, exist_ok=True)
    cfg = {
        "ociVersion": "1.0.0",
        "process": {"user": {"uid": 65534, "gid": 65534}, "args": argv, "cwd": "/tmp",
                    "env": ["PATH=/usr/local/bin:/usr/bin:/bin", "HOME=/tmp", *envs],
                    "rlimits": [{"type": "RLIMIT_NOFILE", "hard": NOFILE, "soft": NOFILE}],
                    "noNewPrivileges": True},
        "root": {"path": str(rootfs), "readonly": True},
        "hostname": "step",
        "mounts": [{"destination": "/proc", "type": "proc", "source": "proc"},
                   {"destination": "/tmp", "type": "tmpfs", "source": "tmpfs",
                    "options": ["rw", "size=2g"]},
                   *[{"destination": d, "type": "bind", "source": str(s),
                      "options": ["rbind", mode]} for s, d, mode in mounts]],
        "linux": {"namespaces": [{"type": t} for t in ("pid", "ipc", "uts", "mount", "network")]},
    }
    (path / "config.json").write_text(json.dumps(cfg, indent=1))
    return path


def running(cid):
    p, _ = runsc("state", cid, timeout=30)
    try:
        return json.loads(p.stdout).get("status") in ("running", "created", "paused")
    except ValueError:
        return False


def wait_file(p, timeout, cid=None):
    """Seconds until `p` exists, or None after `timeout` or once the sandbox `cid` has ended."""
    t0 = last = time.monotonic()
    while time.monotonic() - t0 < timeout:
        if p.exists():
            return time.monotonic() - t0
        if cid and time.monotonic() - last > 1:
            last = time.monotonic()
            if not running(cid):
                return None if not p.exists() else time.monotonic() - t0
        time.sleep(0.002)
    return None


def meminfo():
    d = {}
    for line in Path("/proc/meminfo").read_text().splitlines():
        k, v = line.split(":", 1)
        d[k] = int(v.split()[0]) * 1024
    return d


def sandbox_memory(cid):
    """Rss and Pss of every host process of a sandbox (sentry, gofer), from smaps_rollup."""
    total = {"rss": 0, "pss": 0, "procs": 0}
    for proc in Path("/proc").iterdir():
        if not proc.name.isdigit():
            continue
        try:
            cmd = (proc / "cmdline").read_bytes().split(b"\0")
            if not any(c.decode(errors="ignore") == cid for c in cmd):
                continue
            roll = subprocess.run(["sudo", "cat", str(proc / "smaps_rollup")], capture_output=True,
                                  text=True).stdout
        except OSError:
            continue
        for line in roll.splitlines():
            parts = line.split()
            if parts and parts[0] == "Rss:":
                total["rss"] += int(parts[1]) * 1024
            if parts and parts[0] == "Pss:":
                total["pss"] += int(parts[1]) * 1024
        total["procs"] += 1
    return total


def cr(b, args):
    """Cold start to ready, checkpoint, and restores (one, then several at once)."""
    rootfs = Path(args.rootfs)
    label = args.label
    work = b.out / f"cr-{label}"
    work.mkdir()
    src = work / "src"
    src.mkdir()
    shutil.copy(HERE / "elab.lean", src / "elab.lean")
    results = {"label": label}
    (work / "runsc-help.txt").write_text("\n".join(
        runsc(c, "--help")[0].stderr + runsc(c, "--help")[0].stdout for c in ("checkpoint", "restore")))
    if args.env_dir and args.imports:
        lib_imports, local = full_imports(args), []
        body = "theorem qed_probe : True := trivial\n"
    if args.env_dir and not args.imports:
        cind = work / "in"
        cind.mkdir()
        _, body, local, lib_imports, _ = fc_inputs(args, cind)
    if args.env_dir:
        lean = LEAN33
        envs = [f"LEAN_PATH=/work:{FC_ROOT}/lib/lean:{TC33}/lib/lean", f"LEAN_SYSROOT={TC33}"]
        (Path(args.scratch) / "fc-work-runc-0").mkdir(parents=True, exist_ok=True)
        # The challenge's compiled module from the phases above: run data, mounted after restore.
        extra = [(Path(args.env_dir), FC_ROOT, "ro"), (Path(args.scratch) / "fc-work-runc-0", "/work", "ro")]
        modlist, extras = ",".join(["Lean", *lib_imports]), ",".join(local)
        head = [f"import {m}" for m in lib_imports]
    else:
        course = json.loads(Path(args.course).read_text())
        body = header(course_file(course, "P.5", 1))[2]
        lean, envs, extra, modlist, head, extras = LEAN36, ["LEAN_SYSROOT=/opt/lean/v4.36.0"], [], "Init", [], ""
    (src / "input.lean").write_text(body)
    for d in (work, src):
        os.chmod(d, 0o755)

    def sigdir(n):
        s = work / f"sig{n}"
        s.mkdir(exist_ok=True)
        shutil.copy(src / "input.lean", s / "input.lean")
        os.chmod(s, 0o777)
        return s

    if args.simple:
        # The file's own imports, then an #eval that waits: nothing beyond Init's IO.
        (src / "wait.lean").write_text(("\n".join(head) + "\n\n" if head else "") + WAIT_LEAN)
        argv = [lean, "/src/wait.lean"]
        done_name = "done"
    else:
        argv = [lean, "--run", "/src/elab.lean", modlist, "/sig", "wait", extras]
        done_name = "elab.json"

    def mk(n):
        return bundle(work / f"b{n}", rootfs, argv, envs,
                      [(src, "/src", "ro"), (sigdir(n), "/sig", "rw"), *extra])

    # A fresh sandbox with nothing in it, as each step pod is.
    tb = bundle(work / "btrue", rootfs, ["/bin/true"], [], [])
    starts = []
    for i in range(5):
        p, dt = runsc("run", "--bundle", str(tb), f"true-{label}-{i}")
        starts.append({"seconds": round(dt, 4), "exit": p.returncode, "err": p.stderr[-300:]})
        runsc("delete", "--force", f"true-{label}-{i}")
    results["runsc_run_true"] = starts
    print(json.dumps(starts), flush=True)

    # Cold: start the warm process and wait until it has imported.
    b0 = mk(0)
    cid = f"warm-{label}-0"
    mem0 = meminfo()
    log0 = (work / "warm0.log").open("w")
    t0 = time.monotonic()
    proc = subprocess.Popen(["sudo", "runsc", "--root", RS_ROOT, "--platform=systrap",
                             "--network=none", "--ignore-cgroups", f"--fdlimit={NOFILE}",
                             "run", "--detach", "--bundle", str(b0), cid],
                            stdin=subprocess.DEVNULL, stdout=log0, stderr=subprocess.STDOUT)
    proc.wait(timeout=600)
    t_detach = time.monotonic() - t0
    ready = wait_file(work / "sig0" / "ready", 900, cid)
    results["cold"] = {"run_detach_s": round(t_detach, 4),
                       "to_ready_s": None if ready is None else round(time.monotonic() - t0, 4),
                       "import_ns_inside": (work / "sig0" / "ready").read_text()
                       if (work / "sig0" / "ready").exists() else None,
                       "memory": sandbox_memory(cid),
                       "mem_available_drop": mem0["MemAvailable"] - meminfo()["MemAvailable"]}
    print(json.dumps(results["cold"]), flush=True)
    if ready is None:
        results["error"] = "the warm process never became ready: " + tail(work / "warm0.log")
        runsc("delete", "--force", cid)
        (b.out / f"cr-{label}.json").write_text(json.dumps(results, indent=1))
        return
    # Also measure the same process, go immediately (no checkpoint): elaboration in a warm process.
    t1 = time.monotonic()
    (work / "sig0" / "go").write_text("")
    done = wait_file(work / "sig0" / done_name, 600, cid)
    results["cold"]["go_to_elab_done_s"] = None if done is None else round(time.monotonic() - t1, 4)
    results["cold"]["elab"] = tail(work / "sig0" / done_name)
    runsc("delete", "--force", cid)

    # Start again, and checkpoint once ready.
    for f in ("ready", "go", "elab.json", "done"):
        (work / "sig0" / f).unlink(missing_ok=True)
    cid = f"warm-{label}-c"
    proc = subprocess.Popen(["sudo", "runsc", "--root", RS_ROOT, "--platform=systrap",
                             "--network=none", "--ignore-cgroups", f"--fdlimit={NOFILE}",
                             "run", "--detach", "--bundle", str(b0), cid],
                            stdin=subprocess.DEVNULL, stdout=log0, stderr=subprocess.STDOUT)
    proc.wait(timeout=600)
    if wait_file(work / "sig0" / "ready", 900, cid) is None:
        results["error"] = "second start never became ready"
        (b.out / f"cr-{label}.json").write_text(json.dumps(results, indent=1))
        return
    time.sleep(1)
    img = Path(args.ckpt_dir) / label
    help_text = (work / "runsc-help.txt").read_text()
    ck_flags = []
    if "-compression" in help_text:
        ck_flags.append("--compression=none")
    p, dt = runsc("checkpoint", *ck_flags, "--image-path", str(img), cid)
    if p.returncode != 0 and ck_flags:
        results["checkpoint_with_flags_error"] = (p.stderr + p.stdout)[-1500:]
        ck_flags = []
        p, dt = runsc("checkpoint", "--image-path", str(img), cid)
    size = subprocess.run(["sudo", "du", "-sb", str(img)], capture_output=True, text=True).stdout
    files = subprocess.run(["sudo", "ls", "-la", str(img)], capture_output=True, text=True).stdout
    results["checkpoint"] = {"seconds": round(dt, 4), "exit": p.returncode, "flags": ck_flags,
                             "err": (p.stderr + p.stdout)[-1500:], "du": size.strip(),
                             "files": files}
    print(json.dumps(results["checkpoint"]), flush=True)
    runsc("delete", "--force", cid)
    if p.returncode != 0:
        (b.out / f"cr-{label}.json").write_text(json.dumps(results, indent=1))
        return

    # Restores, then trigger: restore to a finished elaboration of the proof.
    def run_restores(k, specs):
        mem_before = meminfo()
        started = [(cid_n, bn, sig_n, *restore(cid_n, bn)) for cid_n, bn, sig_n in specs]
        rows = []
        for cid_n, bn, sig_n, pr, t in started:
            code = pr.wait(timeout=900)
            rows.append({"cid": cid_n, "restore_cmd_s": round(time.monotonic() - t, 4), "exit": code,
                         "log": tail(work / f"restore-{cid_n}.log", 1200)})
        mem_restored = meminfo()
        sandbox_mem = [sandbox_memory(cid_n) for cid_n, *_ in started]
        trig = time.monotonic()
        for cid_n, bn, sig_n, pr, t in started:
            (sig_n / "go").write_text("")
        for row, (cid_n, bn, sig_n, pr, t) in zip(rows, started):
            d = wait_file(sig_n / done_name, 600 if row["exit"] == 0 else 1, cid_n)
            row["go_to_elab_done_s"] = None if d is None else round(time.monotonic() - trig, 4)
            row["elab"] = tail(sig_n / done_name)
            row["restore_to_elab_done_s"] = None if d is None else round(time.monotonic() - t, 4)
        for cid_n, *_ in started:
            runsc("delete", "--force", cid_n)
        return {"rows": rows, "sandbox_memory": sandbox_mem,
                "mem_available_drop_after_restore": mem_before["MemAvailable"] - mem_restored["MemAvailable"],
                "page_cache_before": mem_before.get("Cached"), "page_cache_after": mem_restored.get("Cached")}

    def restore(cid_n, bundle_n):
        logn = (work / f"restore-{cid_n}.log").open("w")
        t = time.monotonic()
        pr = subprocess.Popen(["sudo", "runsc", "--root", RS_ROOT, "--platform=systrap",
                               "--network=none", "--ignore-cgroups", f"--fdlimit={NOFILE}",
                               "restore", "--detach", "--image-path", str(img), "--bundle",
                               str(bundle_n), cid_n],
                              stdin=subprocess.DEVNULL, stdout=logn, stderr=subprocess.STDOUT)
        return pr, t

    r1 = run_restores(1, [(f"rest-{label}-1", mk(101), work / "sig101")])
    results["restore_x1"] = r1
    print(json.dumps(r1)[:3000], flush=True)
    same = False
    if r1["rows"][0]["exit"] != 0:
        # The restore may require the checkpointed bundle's own mount sources.
        same = True
        for f in ("ready", "go", "elab.json", "done"):
            (work / "sig0" / f).unlink(missing_ok=True)
        r1 = run_restores(1, [(f"rest-{label}-same", b0, work / "sig0")])
        results["restore_x1_same_bundle"] = r1
        print(json.dumps(r1)[:3000], flush=True)
    if not same and args.parallel > 1:
        k = args.parallel
        rk = run_restores(k, [(f"rest-{label}-{k}-{n}", mk(100 * k + n), work / f"sig{100 * k + n}")
                              for n in range(1, k + 1)])
        results[f"restore_x{k}"] = rk
        print(json.dumps(rk)[:3000], flush=True)
    (b.out / f"cr-{label}.json").write_text(json.dumps(results, indent=1))


# ---------------------------------------------------------------------------------------------


def summarize(out):
    out = Path(out)
    allrecs = [json.loads(line) for line in (out / "records.jsonl").read_text().splitlines()]
    recs = [r for r in allrecs if not r.get("note")]
    notes = [r for r in allrecs if r.get("note")]
    groups = {}
    for r in recs:
        groups.setdefault((r["name"], r["runtime"]), []).append(r)
    names = list(dict.fromkeys(r["name"] for r in recs))
    lines = ["| Phase | runc inner (s) | runc docker run (s) | runsc inner (s) | runsc docker run (s) | n | ok |",
             "| --- | ---: | ---: | ---: | ---: | ---: | --- |"]

    def med(rs, key):
        v = [r[key] for r in rs if isinstance(r.get(key), (int, float))]
        return f"{statistics.median(v):.3f}" if v else "n/a"

    for n in names:
        a, s = groups.get((n, "runc"), []), groups.get((n, "runsc"), [])
        ok = all(r.get("exit") == 0 and r.get("docker_exit") == 0 for r in a + s)
        lines.append(f"| {n} | {med(a, 'wall_s')} | {med(a, 'outer_s')} | {med(s, 'wall_s')} | "
                     f"{med(s, 'outer_s')} | {len(a)}+{len(s)} | {'yes' if ok else 'NO'} |")
    elab = [r for r in notes if r.get("kind") == "elab"]
    for r in notes:
        if r.get("kind") == "sizes":
            lines += ["", f"Sizes ({r['runtime']}, rep {r['rep']}): `{json.dumps(r['sizes'])}`"]
    if elab:
        lines += ["", "| Warm process | runtime | import (ms) | re-import with run modules (ms) | elaboration (ms) | errors |",
                  "| --- | --- | ---: | ---: | ---: | --- |"]
        for r in elab:
            x = r["elab"]
            lines.append(f"| {r['name']} | {r['runtime']} | {x['import_ns'] / 1e6:.1f} | "
                         f"{x.get('reimport_ns', 0) / 1e6:.1f} | {x['elab_ns'] / 1e6:.1f} | {x['errors']} |")
    att = out / "core-attestations.json"
    if att.exists():
        rows = json.loads(att.read_text())
        lines += ["", "| qed-verify run | runtime | rep | result | " + "step wall ms (cpu ms) |",
                  "| --- | --- | ---: | --- | --- |"]
        for a in rows:
            st = a.get("attestation") or {}
            steps = "; ".join(f"{s['name']} {s['wall_ms']} ({s['cpu_ms']})" for s in st.get("steps", []))
            lines.append(f"| {a['input']} | {a['runtime']} | {a['rep']} | {st.get('result')} | {steps} |")
    for crf in sorted(out.glob("cr-*.json")):
        c = json.loads(crf.read_text())
        lines += ["", f"### Checkpoint and restore: {c['label']}", "",
                  "```", json.dumps({k: v for k, v in c.items() if k != "label"}, indent=1)[:6000], "```"]
    md = "\n".join(lines) + "\n"
    (out / "summary.md").write_text(md)
    return md


def main():
    a = argparse.ArgumentParser()
    a.add_argument("mode", choices=["core", "fc", "fcfull", "cr", "summary"])
    a.add_argument("--verify")
    a.add_argument("--timer")
    a.add_argument("--out", required=True)
    a.add_argument("--course", default=str(HERE.parents[2] / "web/courses/lean-4-from-scratch.json"))
    a.add_argument("--env-dir")
    a.add_argument("--repo")
    a.add_argument("--proof")
    a.add_argument("--reps", type=int, default=3)
    a.add_argument("--rootfs")
    a.add_argument("--label", default="core")
    a.add_argument("--ckpt-dir", default="/mnt/b/ckpt")
    a.add_argument("--parallel", type=int, default=3)
    a.add_argument("--scratch", default="/mnt/b/scratch")
    a.add_argument("--imports", default="",
                   help="cr and fcfull: these library modules instead of the solution's")
    a.add_argument("--simple", action="store_true",
                   help="checkpoint a process that only waits (no frontend API)")
    args = a.parse_args()
    if args.mode == "summary":
        md = summarize(args.out)
        print(md)
        return
    b = Bench(args.verify, args.out, args.timer)
    if args.mode == "core":
        core(b, args)
        return
    if args.repo:
        args.tree = subprocess.run(["git", "-C", args.repo, "ls-tree", "-r", "--name-only", "HEAD"],
                                   capture_output=True, text=True, check=True).stdout.splitlines()
    if args.mode == "fc":
        fc(b, args)
    elif args.mode == "fcfull":
        fcfull(b, args)
    elif args.mode == "cr":
        cr(b, args)


if __name__ == "__main__":
    sys.exit(main())
