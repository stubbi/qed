#!/usr/bin/env python3
"""How many Left to Solve pairs one CPU core checks when the library stays loaded.

Bench only, on a disposable GitHub-hosted runner (.github/workflows/bench-warm-pairs.yaml);
docs/measurements/warm-pair-throughput.md has the method and the results. Every Lean process runs
in a container of the production verifier image with a step pod's restrictions (no network, user
65534, read-only root, no capabilities), under Docker's runc or under the pinned gVisor (runsc).

  bench.py sample   --repo DIR --commit C --env-dir DIR --out DIR --pairs N
  bench.py envjson  --verify IMG --env-dir DIR --env-image IMG --out FILE
  bench.py build    --verify IMG --work DIR --lean4lean COMMIT
  bench.py baseline --verify IMG --env-dir DIR --data DIR --out DIR --pairs N
  bench.py single   --verify IMG --env-dir DIR --data DIR --out DIR --pairs N --runtime R
  bench.py warm     --verify IMG --env-dir DIR --data DIR --bin DIR --out DIR --pairs N
                    --runtime R --procs K [--fork]
  bench.py summary  --out DIR
"""
import argparse
import glob
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import threading
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent.parent
OMA_URL = "https://github.com/lefttosolve2/open-math-agents"
TC = "/opt/lean/v4.33.1"
LEAN = f"{TC}/bin/lean"
MODCHECK = "/opt/qed-export/v4.33.1/bin/qed-modcheck"
LEANCHECKER = "/opt/qed-export/v4.33.1/bin/qed-leanchecker"
LEAN4LEAN = "/opt/lean4lean/v4.33.1/bin/qed-lean4lean"
LEAN4LEAN_ARGS = ["--config:whnf=1000000000", "--config:lazyDelta=1000000000"]
QV = "/usr/local/bin/qed-verify"
NOFILE = 1048576
CANDIDATES = ["OMA.solution", "OMA.disproof"]
ALLOWED_AXIOMS = {"propext", "Classical.choice", "Quot.sound"}
LIBS = {"OMAStatements": ("statements", "S_"), "OMAReductions": ("reductions", "R_")}


def log(*a):
    print(*a, flush=True)


def env_id(env_dir):
    return Path(env_dir).name


def lib_env(env_dir, extra=None):
    lp = f"/opt/env/{env_id(env_dir)}/lib/lean"
    return [("LEAN_PATH", f"{extra}:{lp}" if extra else lp), ("LEAN_SYSROOT", TC),
            ("LD_LIBRARY_PATH", f"{TC}/lib/lean:{TC}/lib")]


def docker(runtime, image, argv, *, mounts=(), env=(), name=None, cpus=None, cpuset=None,
           memory="10g", tmp="6g", entrypoint=None, network=False):
    a = ["docker", "run", "--rm", "--runtime", runtime]
    if name:
        a += ["--name", name]
    if not network:
        a += ["--network", "none"]
    if cpus:
        a += ["--cpus", str(cpus)]
    if cpuset is not None:
        a += ["--cpuset-cpus", str(cpuset)]
    a += ["--memory", memory, "--memory-swap", memory, "--ulimit", f"nofile={NOFILE}:{NOFILE}",
          "--user", "65534:65534", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
          "--read-only", "--tmpfs", f"/tmp:rw,exec,size={tmp}", "-e", "HOME=/tmp", "--workdir", "/tmp"]
    for src, dst, mode in mounts:
        a += ["-v", f"{src}:{dst}:{mode}"]
    for k, v in env:
        a += ["-e", f"{k}={v}"]
    if entrypoint:
        a += ["--entrypoint", entrypoint]
    return a + [image, *argv]


def writable(path):
    path.mkdir(parents=True, exist_ok=True)
    os.chmod(path, 0o777)
    return path


def readable(root):
    for d in [root, *root.rglob("*")]:
        os.chmod(d, 0o755 if d.is_dir() else 0o644)


def timed(b_out, runtime, image, name, argv, timer, mounts=(), env=(), timeout=1800, **kw):
    """Run argv under the static timer inside the container; the timer's JSON, with the
    container's own wall time from the host."""
    res = writable(b_out / "runs" / f"{time.time_ns()}-{re.sub(r'[^A-Za-z0-9_.-]+', '_', name)[:50]}")
    args = docker(runtime, image, ["/res/time.json", "/res/out.log", *argv],
                  mounts=[(timer, "/qed-timer", "ro"), (res, "/res", "rw"), *mounts], env=env,
                  entrypoint="/qed-timer", **kw)
    t0 = time.monotonic()
    try:
        p = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
        code, err = p.returncode, p.stderr[-1500:]
    except subprocess.TimeoutExpired:
        code, err = "timeout", ""
    rec = {"name": name, "runtime": runtime, "outer_s": round(time.monotonic() - t0, 4),
           "docker_exit": code}
    if (res / "time.json").exists():
        rec.update(json.loads((res / "time.json").read_text()))
    if code != 0:
        rec["docker_err"] = err
        try:
            rec["log_tail"] = (res / "out.log").read_bytes()[-2500:].decode(errors="replace")
        except OSError:
            pass
    return rec, res


# ---------------------------------------------------------------------------------------------
# The sample


def git(repo, *a, timeout=900):
    return subprocess.run(["git", "-C", str(repo), *a], capture_output=True, text=True, check=True,
                          timeout=timeout, env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}).stdout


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
    # Keep the body's line numbers: blank lines stand for the header.
    return imports, [m for m in mods if m != "all"], "\n" * i + "\n".join(lines[i:])


def listing(repo, d):
    """(path, blob id) of the .lean files in directory d at HEAD, without fetching blobs."""
    out = []
    for line in git(repo, "ls-tree", "HEAD", d + "/").splitlines():
        meta, path = line.split("\t", 1)
        if path.endswith(".lean") and not os.path.basename(path).startswith("."):
            out.append(path)
    return out


def module_index(paths, lib):
    """tools/oma_stage.lean's index: module key to its unique source, None on a collision."""
    d, pre = LIBS[lib]
    index = {}
    for p in paths:
        key = f"{lib}.{pre}" + re.sub(r"[^A-Za-z0-9]", "_", os.path.basename(p)[:-5])
        index[key] = None if key in index else p
    return index


def checkout(repo, paths):
    """Materialise exactly these files: one sparse checkout, one batch fetch of their blobs."""
    pats = "".join("/" + re.sub(r"([\\\[\]*?!# ])", r"\\\1", p) + "\n" for p in sorted(paths))
    subprocess.run(["git", "-C", str(repo), "sparse-checkout", "set", "--no-cone", "--stdin"],
                   input=pats, text=True, check=True, timeout=1800,
                   env={**os.environ, "GIT_TERMINAL_PROMPT": "0"})


def target_of(text):
    """The target a solution names: `theorem OMA.solution : type_of% @X` (or its negation), or a
    statement that is one constant. Returns (candidate names, solution or disproof)."""
    m = re.search(r"(?:theorem|lemma)\s+OMA\.(solution|disproof)\b(.*?):=", text, re.S)
    if not m:
        return None, None
    ty = m.group(2).strip()
    if ty.startswith(":"):
        ty = ty[1:].strip()
    t = re.search(r"type_of%\s*\(?\s*@?\s*([^\s()]+)", ty)
    if t:
        x = t.group(1)
    else:
        bare = re.fullmatch(r"(?:¬\s*)?\(?\s*@?([A-Za-z_][\w.'«»]*)\s*\)?", ty)
        if not bare:
            return None, m.group(1)
        x = bare.group(1)
    x = x.removeprefix("_root_.")
    names = [x] if x.startswith("OMA.") else [x, "OMA." + x]
    return names, m.group(1)


def sample(args):
    repo, out, env_dir = Path(args.repo), Path(args.out), Path(args.env_dir)
    lib = env_dir / "lib" / "lean"
    if not (repo / ".git").exists():
        repo.mkdir(parents=True, exist_ok=True)
        git(repo, "init", "-q")
        git(repo, "remote", "add", "origin", OMA_URL)
        for attempt in range(4):
            try:
                git(repo, "fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", args.commit,
                    timeout=300)
                break
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as e:
                log(f"fetch attempt {attempt}: {e}")
                time.sleep(15)
        git(repo, "config", "core.sparseCheckout", "true")
        (repo / ".git" / "info").mkdir(parents=True, exist_ok=True)
        (repo / ".git" / "info" / "sparse-checkout").write_text("/lean-toolchain\n")
        git(repo, "checkout", "-q", "--detach", "FETCH_HEAD")
    head = git(repo, "rev-parse", "HEAD").strip()
    assert head == args.commit, head
    proofs = listing(repo, "proofs")
    index = {**module_index(listing(repo, "statements"), "OMAStatements"),
             **module_index(listing(repo, "reductions"), "OMAReductions")}
    log(f"proofs {len(proofs)}, merged modules {len(index)}")
    order = sorted(proofs, key=lambda p: hashlib.sha256(p.encode()).hexdigest())
    frame = {"proofs_at_commit": len(proofs), "examined": 0, "accepted": 0, "excluded": {}}
    have = {"lean-toolchain"}
    accepted = []
    sources = {}

    def exclude(why):
        frame["excluded"][why] = frame["excluded"].get(why, 0) + 1

    pos = 0
    while len(accepted) < args.pairs and pos < len(order):
        batch = order[pos:pos + max(50, 2 * (args.pairs - len(accepted)))]
        pos += len(batch)
        have |= set(batch)
        checkout(repo, have)
        texts = {}
        for p in batch:
            try:
                texts[p] = (repo / p).read_text()
            except (OSError, UnicodeDecodeError):
                texts[p] = None
        # The merged modules each proof reaches, read in rounds of one batch fetch each.
        pending = {}
        for p in batch:
            frame["examined"] += 1
            if texts[p] is None:
                exclude("unreadable")
                continue
            _, mods, _ = header(texts[p])
            oma = [m for m in mods if m.split(".")[0] in LIBS]
            if not oma:
                exclude("imports no merged module (a Formal Conjectures or Mathlib problem)")
                continue
            pending[p] = oma
        frontier = {m for ms in pending.values() for m in ms} - set(sources)
        while frontier:
            paths = {index.get(m) for m in frontier} - {None}
            have |= paths
            checkout(repo, have)
            nxt = set()
            for m in frontier:
                path = index.get(m)
                if path is None:
                    sources[m] = None
                    continue
                text = (repo / path).read_text()
                sources[m] = (path, text)
                nxt |= {d for d in header(text)[1] if d.split(".")[0] in LIBS and d not in sources}
            frontier = nxt - set(sources)
        for p, oma in pending.items():
            if len(accepted) >= args.pairs:
                break
            names, kind = target_of(texts[p])
            if not names:
                exclude("no `OMA.solution` or `OMA.disproof` whose target the bench can read")
                continue
            order_mods, seen, bad = [], set(), []

            def visit(m):
                if m in seen:
                    return
                seen.add(m)
                if sources.get(m) is None:
                    bad.append(m)
                    return
                for d in header(sources[m][1])[1]:
                    if d.split(".")[0] in LIBS:
                        visit(d)
                order_mods.append(m)

            for m in oma:
                visit(m)
            if bad:
                exclude("a merged module has no unique source")
                continue
            lib_imports = sorted({d for m in order_mods for d in header(sources[m][1])[1]
                                  if d.split(".")[0] not in LIBS} |
                                 {d for d in header(texts[p])[1] if d.split(".")[0] not in LIBS})
            missing = [d for d in lib_imports
                       if not (lib / (d.replace(".", "/") + ".olean")).exists()]
            if missing:
                exclude("imports a module the library image does not have")
                continue
            # The target module: the merged import whose key the target names, else the first.
            tm = next((m for m in oma if m.split(".")[1] in names[-1]), oma[0])
            # `theorem OMA.solution` elaborates in namespace OMA, so a name may be relative to it.
            target = names[0]
            if len(names) > 1 and re.search(r"^\s*namespace\s+OMA\b", sources[tm][1], re.M):
                target = names[1]
            accepted.append({"proof": p, "text": texts[p], "challenge": order_mods,
                             "target": target, "targets": names, "target_module": tm, "kind": kind,
                             "library_imports": lib_imports})
    frame["accepted"] = len(accepted)
    log(json.dumps(frame))
    # Write the inputs: the warm process's, the baseline's pair specs and the single-use sources.
    for d in ("pairs", "specs", "src"):
        shutil.rmtree(out / d, ignore_errors=True)
    union = set()
    rows = []
    for i, a in enumerate(accepted):
        pd = out / "pairs" / str(i)
        pd.mkdir(parents=True)
        mods = [*a["challenge"], "QedSubmission"]
        texts = [sources[m][1] for m in a["challenge"]] + [a["text"]]
        (pd / "mods").write_text("\n".join(mods) + "\n")
        (pd / "target").write_text("\n".join(a["targets"]) + "\n")
        for k, t in enumerate(texts):
            (pd / f"{k}.lean").write_text(header(t)[2])
        spec = {"source": "open-math-agents", "external_id": Path(a["proof"]).stem,
                "challenge": [{"module": m, "path": sources[m][0], "text": sources[m][1]}
                              for m in a["challenge"]],
                "solution": {"module": "QedSubmission", "path": a["proof"], "text": a["text"]},
                "target": a["target"], "target_module": a["target_module"],
                "candidates": CANDIDATES, "style": "statement", "theorem_names": []}
        (out / "specs").mkdir(exist_ok=True)
        (out / "specs" / f"{i}.json").write_text(json.dumps(spec))
        sd = out / "src" / str(i)
        for m in a["challenge"]:
            f = sd / (m.replace(".", "/") + ".lean")
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text(sources[m][1])
        sd.mkdir(parents=True, exist_ok=True)
        (sd / "QedSubmission.lean").write_text(a["text"])
        (sd / "QedImportOnly.lean").write_text("\n".join(header(a["text"])[0]) + "\n")
        union |= set(a["library_imports"])
        rows.append({"i": i, "proof": a["proof"], "bytes": len(a["text"].encode()),
                     "sha256": hashlib.sha256(a["text"].encode()).hexdigest(),
                     "challenge": a["challenge"], "target": a["target"], "targets": a["targets"],
                     "target_module": a["target_module"], "kind": a["kind"],
                     "library_imports": a["library_imports"]})
    (out / "pairs" / "count").write_text(f"{len(accepted)}\n")
    (out / "imports.txt").write_text("".join(m + "\n" for m in sorted(union)))
    (out / "sample.json").write_text(json.dumps({"commit": head, "frame": frame, "pairs": rows},
                                                indent=1))
    readable(out)
    sizes = [r["bytes"] for r in rows]
    log(f"pairs {len(rows)}; union of library imports {len(union)}: {sorted(union)[:40]}")
    log(f"solution bytes p50 {statistics.median(sizes)}, max {max(sizes)}; challenge modules "
        f"{statistics.mean(len(r['challenge']) for r in rows):.2f} a pair")
    for r in rows[:5]:
        log(json.dumps({k: r[k] for k in ("proof", "challenge", "target", "targets",
                                          "target_module", "kind")}))


# ---------------------------------------------------------------------------------------------
# The library environment for `qed-verify run`, as the worker builds it (Environments::load_images)


def envjson(args):
    eid = env_id(args.env_dir)
    core = json.loads(subprocess.run(
        ["docker", "run", "--rm", "--network", "none", "--entrypoint", "cat", args.verify,
         "/opt/qed/environments/env-v4.33.1-core.json"], capture_output=True, text=True,
        check=True).stdout)
    library = json.loads((Path(args.env_dir) / "library.json").read_text())
    assert library["schema"] == "qed.library/v1" and library["id"] == eid
    root = f"/opt/env/{eid}"
    env = dict(core)
    env["id"] = eid
    env["lean_path"] = [f"{root}/{p}" for p in library["lean_path"]]
    env["packages_dir"] = f"{root}/{library['packages_dir']}" if library.get("packages_dir") else None
    env["read_only"] = [*core.get("read_only", []), root]
    env["packages"] = library["packages"]
    kernels = []
    for k in core["kernels"]:
        k = dict(k)
        if k["input"] == "fresh":
            # Environment::library_profile: the fresh kernels replay the run's own modules.
            ph = "{modules}" if k.get("shared_module_imports") else "{module}"
            k["argv"] = [ph if a == "{root}" else a for a in k["argv"] if a != "--fresh"]
            k["input"] = "module"
            k["note"] = (f"{k['name']} replays the run's own modules, each on top of its imports' "
                         "compiled modules, which this run takes as given")
        kernels.append(k)
    env["kernels"] = kernels
    env["kernel_profile"] = core["kernel_profile"].replace("-fresh", "-module-replay", 1)
    env["images"] = {**core.get("images", {}), "environment": args.env_image}
    Path(args.out).write_text(json.dumps(env, indent=1))
    log(env["kernel_profile"], [k["name"] for k in kernels if k.get("counts")])


def build(args):
    work = writable(Path(args.work))
    src = writable(work / "src")
    for f in ("QedWarmElab.lean", "QedWarmKernel.lean", "build.sh"):
        shutil.copy(HERE / f, src / f)
    for f in ("QedModules.lean", "lean4lean-replay.sha256"):
        shutil.copy(ROOT / "deploy" / "lean" / "replay" / f, src / f)
    readable(src)
    t0 = time.monotonic()
    subprocess.run(["docker", "run", "--rm", "--user", f"{os.getuid()}:{os.getgid()}",
                    "-v", f"{work}:/w", "--entrypoint", "/bin/bash", args.verify,
                    "/w/src/build.sh", "/w/src", "/w", args.lean4lean], check=True, timeout=3000)
    log(f"built in {time.monotonic() - t0:.0f} s")


# ---------------------------------------------------------------------------------------------
# Baseline: today's `qed-verify run` of a pair, every step, one after another in one container


def steps_of(att_path):
    try:
        att = json.loads(Path(att_path).read_text())
    except (OSError, ValueError):
        return None
    steps = [{"name": s["name"], "kind": s.get("kind"), "wall_ms": s.get("wall_ms"),
              "cpu_ms": s.get("cpu_ms"), "peak_memory_bytes": s.get("peak_memory_bytes"),
              "exit": s.get("exit_code"), "verdict": s.get("verdict"), "reason": s.get("reason")}
             for s in att.get("steps", [])]
    claim = att.get("claim", {})
    return {"result": claim.get("result"), "reason": claim.get("reason"),
            "profile": att.get("environment", {}).get("kernel_profile"), "steps": steps}


def baseline(args):
    data, out = Path(args.data), writable(Path(args.out))
    mounts = [(Path(args.env_dir), f"/opt/env/{env_id(args.env_dir)}", "ro"), (data, "/in", "ro")]
    with (out / "baseline.jsonl").open("a") as f:
        for i in range(args.pairs):
            rec, res = timed(out, "runc", args.verify, f"baseline {i}",
                             [QV, "run", "--sandbox", "none", "--spec", f"/in/specs/{i}.json",
                              "--env", "/in/env-fc.json", "--out", "/res/att.json", "--blobs",
                              "/tmp/blobs", "--work", "/tmp/work", "--steps-at-once", "1"],
                             args.timer, mounts, cpus=2, tmp="8g", timeout=1800)
            rec.update(i=i, attestation=steps_of(res / "att.json"))
            f.write(json.dumps(rec) + "\n")
            f.flush()
            a = rec["attestation"] or {}
            log(json.dumps({"i": i, "result": a.get("result"), "reason": (a.get("reason") or "")[:300],
                            "wall_s": rec.get("wall_s"), "user_s": rec.get("user_s"),
                            "steps": [(s["name"], s["cpu_ms"], s["verdict"]) for s in a.get("steps", [])]}))
            if not a:
                log(rec.get("log_tail", "")[-2000:], rec.get("docker_err", ""))


# ---------------------------------------------------------------------------------------------
# The single-use model of ADR 0055: each step a fresh process that imports what it reads


def single(args):
    data, out = Path(args.data), writable(Path(args.out))
    sample_rows = json.loads((data / "sample.json").read_text())["pairs"]
    eid = env_id(args.env_dir)
    rt = args.runtime
    with (out / f"single-{rt}.jsonl").open("a") as f:
        for i in range(args.pairs):
            row = sample_rows[i]
            work = writable(out / "single-work" / f"{rt}-{i}")
            for m in row["challenge"]:
                writable(work / Path(m.replace(".", "/")).parent)
            mounts = [(Path(args.env_dir), f"/opt/env/{eid}", "ro"), (data / "src" / str(i), "/in", "ro"),
                      (work, "/work", "rw")]
            env = lib_env(args.env_dir, "/work")
            recs = []

            def step(name, argv):
                rec, _ = timed(out, rt, args.verify, name, argv, args.timer, mounts, env, cpus=2)
                rec.update(i=i, step=name)
                recs.append(rec)
                f.write(json.dumps(rec) + "\n")
                f.flush()
                return rec

            for m in row["challenge"]:
                rel = m.replace(".", "/")
                step("build:challenge", [LEAN, "-R", "/in", "-o", f"/work/{rel}.olean", f"/in/{rel}.lean"])
            step("build:solution", [LEAN, "-R", "/in", "-o", "/work/QedSubmission.olean",
                                    "/in/QedSubmission.lean"])
            step("import only (solution's header)", [LEAN, "-R", "/in", "-o",
                                                     "/work/QedImportOnly.olean", "/in/QedImportOnly.lean"])
            step("check:modules", [MODCHECK, *row["challenge"], "QedSubmission"])
            step("kernel:lean-4.33.1 (solution)", [LEANCHECKER, "QedSubmission"])
            step("kernel:lean4lean-4.33.1 (solution)", [LEAN4LEAN, *LEAN4LEAN_ARGS, "QedSubmission"])
            step("kernel:lean-4.33.1 import only", [LEANCHECKER, "QedImportOnly"])
            step("kernel:lean4lean-4.33.1 import only", [LEAN4LEAN, *LEAN4LEAN_ARGS, "QedImportOnly"])
            log(json.dumps({"i": i, "runtime": rt, "steps": [
                (r["step"], round(r.get("user_s", 0) + r.get("sys_s", 0), 2), r.get("wall_s"),
                 r.get("exit")) for r in recs]}))
            shutil.rmtree(work, ignore_errors=True)


# ---------------------------------------------------------------------------------------------
# The warm path: K processes, each with the library imported once


def smaps(pid):
    p = subprocess.run(["sudo", "cat", f"/proc/{pid}/smaps_rollup"], capture_output=True, text=True)
    out = {}
    for line in p.stdout.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[0].endswith(":") and parts[1].isdigit():
            out[parts[0][:-1]] = int(parts[1])
    return out


def container_memory(name, runtime):
    """Host-side memory of a running container, KiB: smaps_rollup of its processes (for runsc the
    sandbox's sentry and gofer), and its cgroup's anonymous and file memory."""
    p = subprocess.run(["docker", "inspect", "-f", "{{.Id}} {{.State.Pid}} {{.State.Running}}", name],
                       capture_output=True, text=True)
    if p.returncode != 0:
        return None
    cid, pid, running = p.stdout.split()
    if running != "true":
        return None
    total = {}
    pids = [pid]
    if runtime == "runsc":
        pids = []
        for proc in glob.glob("/proc/[0-9]*"):
            try:
                cmd = Path(proc, "cmdline").read_bytes().split(b"\0")
            except OSError:
                continue
            if any(c.decode(errors="ignore") == cid for c in cmd):
                pids.append(Path(proc).name)
    for q in pids:
        for k, v in smaps(q).items():
            total[k] = total.get(k, 0) + v
    out = {"procs": len(pids), **{k: total.get(k) for k in ("Rss", "Pss", "Anonymous",
                                                            "Private_Clean", "Private_Dirty",
                                                            "Shared_Clean")}}
    for d in glob.glob(f"/sys/fs/cgroup/**/*{cid}*", recursive=True)[:1]:
        try:
            stat = dict(line.split() for line in Path(d, "memory.stat").read_text().splitlines())
            out["cg_anon"] = int(stat.get("anon", 0)) // 1024
            out["cg_file"] = int(stat.get("file", 0)) // 1024
            out["cg_current"] = int(Path(d, "memory.current").read_text()) // 1024
            out["cg_peak"] = int(Path(d, "memory.peak").read_text()) // 1024
        except (OSError, ValueError):
            pass
    return out


def meminfo():
    d = {}
    for line in Path("/proc/meminfo").read_text().splitlines():
        k, v = line.split(":", 1)
        d[k] = int(v.split()[0])
    return {k: d[k] for k in ("MemTotal", "MemAvailable", "Cached", "AnonPages", "Shmem")}


class Sampler(threading.Thread):
    def __init__(self, names, runtime):
        super().__init__(daemon=True)
        self.names, self.runtime = names, runtime
        self.samples = {n: [] for n in names}
        self.host = []
        self.halt = threading.Event()

    def run(self):
        while not self.halt.is_set():
            t = time.monotonic()
            for n in self.names:
                m = container_memory(n, self.runtime)
                if m:
                    self.samples[n].append({"t": round(t, 2), **m})
            self.host.append({"t": round(t, 2), **meminfo()})
            self.halt.wait(2.0)


def phase(label, runtime, names, commands, out):
    """Run the containers of one phase at once and sample their memory until all exit."""
    sampler = Sampler(names, runtime)
    sampler.start()
    t0 = time.monotonic()
    procs = []
    for name, (argv, logfile) in zip(names, commands):
        procs.append(subprocess.Popen(argv, stdout=open(logfile, "w"),
                                      stderr=open(f"{logfile}.err", "w")))
    for p in procs:
        try:
            p.wait(timeout=3600)
        except subprocess.TimeoutExpired:
            p.kill()
    wall = time.monotonic() - t0
    sampler.halt.set()
    sampler.join()
    rec = {"phase": label, "runtime": runtime, "procs": len(commands), "wall_s": round(wall, 3),
           "exit": [p.returncode for p in procs], "memory": sampler.samples, "host": sampler.host}
    with (out / "phases.jsonl").open("a") as f:
        f.write(json.dumps(rec) + "\n")
    for (argv, logfile), p in zip(commands, procs):
        if p.returncode != 0:
            log(f"{label}: exit {p.returncode}:", Path(f"{logfile}.err").read_text()[-3000:])
    return rec


def warm(args):
    data, out = Path(args.data), writable(Path(args.out))
    tag = f"{args.runtime}-k{args.procs}" + ("-fork" if args.fork else "")
    run = writable(out / f"warm-{tag}")
    deltas = writable(run / "deltas")
    eid = env_id(args.env_dir)
    mounts = [(Path(args.env_dir), f"/opt/env/{eid}", "ro"), (data, "/in", "ro"),
              (Path(args.bin), "/warm", "ro"), (run, "/out", "rw")]
    env = lib_env(args.env_dir)
    k_count = args.procs
    per = math.ceil(args.pairs / k_count)
    mode = "fork" if args.fork else "warm"
    commands, names = [], [f"qw-elab-{tag}-{k}" for k in range(k_count)]
    for k in range(k_count):
        commands.append((docker(args.runtime, args.verify,
                                [mode, "/in/imports.txt", "/in/pairs", "/out/deltas", str(k),
                                 str(k_count), str(per)],
                                mounts=mounts, env=env, cpuset=k % os.cpu_count(), memory=args.memory,
                                entrypoint="/warm/qed-warm-elab", name=names[k]),
                         run / f"elab-{k}.jsonl"))
    rec = phase(f"elab-{tag}", args.runtime, names, commands, run)
    log(json.dumps({k: rec[k] for k in ("phase", "wall_s", "exit")}))
    if args.fork:
        return
    for kernel in ("lean", "lean4lean"):
        commands, names = [], [f"qw-{kernel}-{tag}-{k}" for k in range(k_count)]
        for k in range(k_count):
            lines = []
            for line in (run / f"elab-{k}.jsonl").read_text().splitlines():
                r = json.loads(line)
                if r.get("delta"):
                    lines.append(f"{r['i']}\t/out/deltas/{r['i']}.olean")
            (run / f"list-{k}.txt").write_text("\n".join(lines) + "\n")
            os.chmod(run / f"list-{k}.txt", 0o644)
            commands.append((docker(args.runtime, args.verify,
                                    [kernel, "/in/imports.txt", f"/out/list-{k}.txt"],
                                    mounts=mounts, env=env, cpuset=k % os.cpu_count(),
                                    memory=args.memory, entrypoint="/warm/qed-warm-kernel",
                                    name=names[k]),
                             run / f"kernel-{kernel}-{k}.jsonl"))
        rec = phase(f"kernel-{kernel}-{tag}", args.runtime, names, commands, run)
        log(json.dumps({k: rec[k] for k in ("phase", "wall_s", "exit")}))
    shutil.rmtree(deltas, ignore_errors=True)


# ---------------------------------------------------------------------------------------------
# Summary


def pct(xs, q):
    xs = sorted(xs)
    if not xs:
        return None
    return xs[min(len(xs) - 1, math.ceil(q * len(xs)) - 1)]


def jsonl(path):
    if not Path(path).exists():
        return []
    out = []
    for line in Path(path).read_text().splitlines():
        try:
            out.append(json.loads(line))
        except ValueError:
            pass
    return out


def mem_summary(samples):
    """Peak and steady (last sample) of each memory figure, KiB, per container."""
    res = {}
    for name, ss in samples.items():
        if not ss:
            continue
        keys = [k for k in ss[-1] if k not in ("t", "procs")]
        res[name] = {"peak": {k: max((s.get(k) or 0) for s in ss) for k in keys},
                     "last": {k: ss[-1].get(k) for k in keys}, "samples": len(ss)}
    return res


def warm_summary(run):
    elab = [r for f in sorted(run.glob("elab-*.jsonl")) for r in jsonl(f) if "i" in r]
    imports = [r for f in sorted(run.glob("*.jsonl")) if f.name != "phases.jsonl"
               for r in jsonl(f) if r.get("event") == "imported"]
    kern = {k: {r["i"]: r for f in sorted(run.glob(f"kernel-{k}-*.jsonl")) for r in jsonl(f) if "i" in r}
            for k in ("lean", "lean4lean")}
    phases = jsonl(run / "phases.jsonl")
    pairs = []
    for r in elab:
        i = r["i"]
        if "child" in r:
            c = r["child"] or {}
            pairs.append({"i": i, "fork_wall_s": r["wall_ns"] / 1e9, "fork_ns": c.get("fork_ns"),
                          "child_cpu_s": (c.get("cpu_ticks") or 0) / 100,
                          "elab_s": ((c.get("elab_challenge_ns") or 0) + (c.get("elab_solution_ns") or 0)) / 1e9,
                          "ok": bool(c) and not c.get("errors"), "status": c.get("status")})
            continue
        lk, l4 = kern["lean"].get(i), kern["lean4lean"].get(i)
        e_s = (r["elab_challenge_ns"] + r["elab_solution_ns"] + r["check_ns"] + r["write_ns"]) / 1e9
        k_s = sum((x["read_ns"] + x["check_ns"]) / 1e9 for x in (lk, l4) if x)
        cpu = r["cpu_ticks"] / 100 + sum(x["cpu_ticks"] / 100 for x in (lk, l4) if x)
        axioms = set(r.get("axioms") or [])
        verdict = ("elab error" if r["errors"] else
                   "statement" if not r["statement"].get("ok") else
                   "axioms" if not axioms <= ALLOWED_AXIOMS else
                   "kernel lean" if not (lk and lk["ok"]) else
                   "kernel lean4lean" if not (l4 and l4["ok"]) else "pass")
        pairs.append({"i": i, "elab_s": e_s, "elab_challenge_s": r["elab_challenge_ns"] / 1e9,
                      "elab_solution_s": r["elab_solution_ns"] / 1e9, "check_s": r["check_ns"] / 1e9,
                      "write_s": r["write_ns"] / 1e9,
                      "kernel_lean_s": ((lk["read_ns"] + lk["check_ns"]) / 1e9) if lk else None,
                      "kernel_lean4lean_s": ((l4["read_ns"] + l4["check_ns"]) / 1e9) if l4 else None,
                      "pair_s": e_s + k_s, "cpu_s": cpu, "verdict": verdict,
                      "errors": [e[:400] for e in r["errors"][:2]], "statement": r["statement"],
                      "axioms": sorted(axioms - ALLOWED_AXIOMS),
                      "kernel_errors": [x["error"][:400] for x in (lk, l4) if x and x.get("error")],
                      "constants": lk["constants"] if lk else None, "status": r.get("status")})
    return {"pairs": pairs, "imports": imports, "phases": phases}


def summary(args):
    out = Path(args.out)
    res = {"warm": {}, "single": {}, "baseline": []}
    for run in sorted(out.glob("warm-*")):
        res["warm"][run.name] = warm_summary(run)
    for f in sorted(out.glob("single-*.jsonl")):
        res["single"][f.stem] = jsonl(f)
    res["baseline"] = jsonl(out / "baseline.jsonl")
    lines = []
    for name, w in res["warm"].items():
        ps = w["pairs"]
        if not ps:
            continue
        if "fork_wall_s" in ps[0]:
            ok = [p for p in ps if p["ok"]]
            lines.append(f"{name}: {len(ok)}/{len(ps)} children answered; fork wall p50 "
                         f"{pct([p['fork_wall_s'] for p in ok], .5)} s, child CPU p50 "
                         f"{pct([p['child_cpu_s'] for p in ok], .5)} s, child elab p50 "
                         f"{pct([p['elab_s'] for p in ok], .5)} s")
            continue
        full = [p for p in ps if p["kernel_lean_s"] is not None and p["kernel_lean4lean_s"] is not None]
        if not full:
            lines.append(f"{name}: no pair reached both kernels; {[p['verdict'] for p in ps][:20]}")
            for p in ps[:5]:
                lines.append(f"  {p['i']}: {p['verdict']} {p['errors'][:1]} {p['kernel_errors'][:1]}")
            continue
        verdicts = {}
        for p in ps:
            verdicts[p["verdict"]] = verdicts.get(p["verdict"], 0) + 1
        busy = sum(p["pair_s"] for p in full)
        cpu = sum(p["cpu_s"] for p in full)
        mem = {ph["phase"]: mem_summary(ph["memory"]) for ph in w["phases"]}
        walls = {ph["phase"]: ph["wall_s"] for ph in w["phases"]}
        lines.append(f"{name}: {len(ps)} pairs, verdicts {verdicts}; pair wall p50 "
                     f"{pct([p['pair_s'] for p in full], .5):.3f} s, p95 "
                     f"{pct([p['pair_s'] for p in full], .95):.3f} s; busy {busy:.1f} s, CPU {cpu:.1f} s; "
                     f"phase walls {walls}; imports "
                     f"{[(r.get('kernel', 'elab'), round(r['import_ns'] / 1e9, 2), r['cpu_ticks'] / 100) for r in w['imports']]}")
        lines.append(f"  elab p50 {pct([p['elab_s'] for p in full], .5):.3f} s (challenge "
                     f"{pct([p['elab_challenge_s'] for p in full], .5):.3f}, solution "
                     f"{pct([p['elab_solution_s'] for p in full], .5):.3f}, check "
                     f"{pct([p['check_s'] for p in full], .5):.3f}), kernel lean p50 "
                     f"{pct([p['kernel_lean_s'] for p in full], .5):.3f} s, lean4lean p50 "
                     f"{pct([p['kernel_lean4lean_s'] for p in full], .5):.3f} s")
        for ph, m in mem.items():
            for c, v in m.items():
                lines.append(f"  memory {ph} {c}: peak {v['peak']}, last {v['last']}")
        for p in ps:
            if p["verdict"] != "pass":
                lines.append(f"  not passed {p['i']}: {p['verdict']} {p['errors'][:1]} "
                             f"{p['statement'] if p['verdict'] == 'statement' else ''} "
                             f"{p['axioms']} {p['kernel_errors'][:1]}")
    for name, recs in res["single"].items():
        by = {}
        for r in recs:
            by.setdefault(r["step"], []).append(r.get("user_s", 0) + r.get("sys_s", 0))
        lines.append(f"{name}: " + "; ".join(f"{k} CPU p50 {pct(v, .5):.2f} s (n {len(v)})"
                                              for k, v in by.items()))
    for r in res["baseline"]:
        a = r.get("attestation") or {}
        lines.append(f"baseline {r['i']}: {a.get('result')} wall {r.get('wall_s')} s CPU "
                     f"{(r.get('user_s') or 0) + (r.get('sys_s') or 0):.1f} s; "
                     f"{(a.get('reason') or '')[:200]}")
    text = "\n".join(lines)
    log(text)
    (out / "summary.json").write_text(json.dumps(res))
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            f.write("```\n" + text + "\n```\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd")
    ap.add_argument("--repo")
    ap.add_argument("--commit")
    ap.add_argument("--env-dir")
    ap.add_argument("--env-image")
    ap.add_argument("--verify")
    ap.add_argument("--data")
    ap.add_argument("--bin")
    ap.add_argument("--out")
    ap.add_argument("--work")
    ap.add_argument("--lean4lean")
    ap.add_argument("--timer")
    ap.add_argument("--pairs", type=int, default=200)
    ap.add_argument("--runtime", default="runc")
    ap.add_argument("--procs", type=int, default=1)
    ap.add_argument("--memory", default="12g")
    ap.add_argument("--fork", action="store_true")
    args = ap.parse_args()
    {"sample": sample, "envjson": envjson, "build": build, "baseline": baseline, "single": single,
     "warm": warm, "summary": summary}[args.cmd](args)


if __name__ == "__main__":
    main()
