#!/usr/bin/env python3
"""What QED's check-only path (ADR 0056) will face: Work step 1's measurement.

Bench only, on a disposable GitHub-hosted runner (.github/workflows/bench-check-only.yaml);
docs/measurements/check-only-work1.md has the method and the results. It reads Left to Solve's
public repository, GitHub's API for that repository's pull requests, QED's public API, and
production's verifier and library images. It changes nothing.

  bench.py discover --out DIR --commit C           shapes of QED's API and of the repository
  bench.py cohort   --work DIR --out DIR --commit C --sample N
  bench.py prs      --out DIR --count N            challenge files of recent pull requests
  bench.py graph    --verify IMG --env-dir DIR --data DIR --out DIR
  bench.py pairs    --verify IMG --env-dir DIR --data DIR --out DIR --work DIR --shard K
                    --shards S --want N --parallel P
  bench.py runsc    --verify IMG --env-dir DIR --data DIR --out DIR --work DIR --pairs N
  bench.py summary  --data DIR --out DIR
"""
import argparse
import array
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import resource
import select
import shutil
import signal
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request

HERE = Path(__file__).resolve().parent
API = "https://qedsquare.com/api/v1"
OMA_URL = "https://github.com/lefttosolve2/open-math-agents"
OMA_REPO = "lefttosolve2/open-math-agents"
UA = "qed-bench-check-only (GitHub Actions; stubbi/qed)"
TC = "/opt/lean/v4.33.1"
LEAN = f"{TC}/bin/lean"
EXPORT = "/opt/qed-export/v4.33.1/bin/qed-export"
LEANCHECKER = "/opt/qed-export/v4.33.1/bin/qed-leanchecker"
LEAN4LEAN = "/opt/lean4lean/v4.33.1/bin/qed-lean4lean"
LEAN4LEAN_ARGS = ["--config:whnf=1000000000", "--config:lazyDelta=1000000000"]
KERNELS = {"lean-4.33.1": [LEANCHECKER], "lean4lean-4.33.1": [LEAN4LEAN, *LEAN4LEAN_ARGS]}
CORE_ENV = "/opt/qed/environments/env-v4.33.1-core.json"
NOFILE = 1048576
LIBS = {"OMAStatements": ("statements", "S_"), "OMAReductions": ("reductions", "R_")}
CORE_PREFIXES = {"Init", "Std", "Lean", "Lake"}
# Wall-time limits in the bench, so one pathological pair cannot take a shard's budget.
BUILD_LIMIT = 420
KERNEL_LIMIT = 300
BOX_MEMORY = "8g"
DELTA_LIMIT = 600
DELTA_MEMORY = 6 << 30


def log(*a):
    print(*a, flush=True)


def pct(xs, p):
    """Nearest-rank percentile of a list of numbers; None when empty."""
    xs = sorted(x for x in xs if x is not None)
    if not xs:
        return None
    k = max(0, min(len(xs) - 1, int(-(-p * len(xs) // 100)) - 1))
    return xs[k]


def wilson(k, n, z=1.96):
    """A share k/n with its 95% Wilson interval."""
    if not n:
        return None
    p = k / n
    d = 1 + z * z / n
    c = (p + z * z / (2 * n)) / d
    h = z * ((p * (1 - p) / n + z * z / (4 * n * n)) ** 0.5) / d
    return {"share": round(p, 4), "low": round(max(0, c - h), 4), "high": round(min(1, c + h), 4)}


def dist(xs):
    xs = [x for x in xs if x is not None]
    if not xs:
        return {"n": 0}
    return {"n": len(xs), "p50": pct(xs, 50), "p95": pct(xs, 95), "p99": pct(xs, 99),
            "max": max(xs), "mean": round(statistics.mean(xs), 3)}


# ---------------------------------------------------------------------------------------------
# QED's public API and GitHub's


def get(url, *, headers=None, tries=6):
    """GET a URL as JSON, waiting out rate limits; None on 404."""
    for attempt in range(tries):
        req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json",
                                                   **(headers or {})})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                left = r.headers.get("ratelimit-remaining")
                if left is not None and int(left) < 20:
                    time.sleep(int(r.headers.get("ratelimit-reset") or 5) + 1)
                return json.loads(r.read())
        except urllib.error.HTTPError as e:
            if e.code in (403, 429) or e.code >= 500:
                time.sleep(int(e.headers.get("retry-after") or 15) + 1)
                continue
            if e.code == 404:
                return None
            raise
        except (urllib.error.URLError, TimeoutError) as e:
            log(f"GET {url}: {e}; retry {attempt}")
            time.sleep(10)
    raise RuntimeError(f"GET {url} failed {tries} times")


def discover(args):
    """What QED's public API shows of the runs it has done: the log, by visibility and result."""
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    st = get(API + "/status")
    log("status counts:", json.dumps(st.get("counts")), "queue:", json.dumps(st.get("queue")))
    after, entries = 0, []
    while True:
        page = get(API + f"/log/entries?after={after}&limit=1000")
        entries += page["entries"]
        if not page.get("next_after"):
            break
        after = page["next_after"]
    tally = {}
    for e in entries:
        k = f"{e.get('seals')} {e.get('result')} public_id={e.get('verification_id') is not None}"
        tally[k] = tally.get(k, 0) + 1
    res = {"status_counts": st.get("counts"), "queue": st.get("queue"), "log_entries": len(entries),
           "by_kind": tally}
    (out / "api.json").write_text(json.dumps(res, indent=1))
    log(json.dumps(res, indent=1))


def prs(args):
    """Challenge files of Left to Solve's most recent pull requests: how many challenge modules a
    live pull request brings (ADR 0056 decision 10)."""
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    gh = {"Authorization": f"Bearer {os.environ['GH_TOKEN']}",
          "Accept": "application/vnd.github+json"} if os.environ.get("GH_TOKEN") else {}
    base = f"https://api.github.com/repos/{OMA_REPO}"
    pulls = []
    page = 1
    while len(pulls) < args.count:
        got = get(f"{base}/pulls?state=all&sort=created&direction=desc&per_page=100&page={page}",
                  headers=gh) or []
        if not got:
            break
        pulls += got
        page += 1
    pulls = pulls[:args.count]
    rows = []
    for p in pulls:
        files, fp = [], 1
        while True:
            got = get(f"{base}/pulls/{p['number']}/files?per_page=100&page={fp}", headers=gh) or []
            files += got
            if len(got) < 100 or fp >= 30:
                break
            fp += 1
        def count(d):
            return sum(1 for f in files if f["filename"].startswith(d + "/")
                       and f["filename"].endswith(".lean") and f["status"] != "removed")
        rows.append({"number": p["number"], "created_at": p["created_at"],
                     "merged": p.get("merged_at") is not None, "state": p["state"],
                     "files": len(files), "proofs": count("proofs"),
                     "statements": count("statements"), "reductions": count("reductions")})
    (out / "prs.json").write_text(json.dumps(rows, indent=1))
    with_proof = [r for r in rows if r["proofs"] > 0]
    ch = [r["statements"] + r["reductions"] for r in with_proof]
    res = {"pull_requests": len(rows), "with_a_proof": len(with_proof),
           "created": [rows[-1]["created_at"], rows[0]["created_at"]] if rows else None,
           "challenge_files_per_pr_with_a_proof": dist(ch),
           "share_with_challenge_files": round(sum(1 for c in ch if c) / len(ch), 4) if ch else None,
           "proof_files_per_pr_with_a_proof": dist([r["proofs"] for r in with_proof])}
    (out / "prs-summary.json").write_text(json.dumps(res, indent=1))
    log(json.dumps(res, indent=1))


# ---------------------------------------------------------------------------------------------
# The cohort: Left to Solve's repository at the batch's commit


def git(repo, *a, timeout=1800):
    return subprocess.run(["git", "-C", str(repo), *a], capture_output=True, text=True, check=True,
                          timeout=timeout, env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}).stdout


def header(text):
    """The import header of a Lean file: (import lines, module names, body with the header's lines
    left blank)."""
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
    mods = [m.replace("\u00ab", "").replace("\u00bb", "") for m in mods if m != "all"]
    return imports, mods, "\n" * i + "\n".join(lines[i:])


def oma_key(path, lib):
    """tools/oma_stage.lean's rule: OMAStatements.S_<k> is statements/<stem>.lean with every
    character of <stem> that is not a letter or digit replaced by '_'."""
    _, pre = LIBS[lib]
    return f"{lib}.{pre}" + re.sub(r"[^A-Za-z0-9]", "_", os.path.basename(path)[:-5])


def target_kind(text):
    m = re.search(r"(?:theorem|lemma)\s+OMA\.(solution|disproof)\b", text)
    return m.group(1) if m else None


def top_sets(uses, sets, n=8):
    counts = {}
    for u in uses:
        counts[u] = counts.get(u, 0) + 1
    top = sorted(counts.items(), key=lambda x: -x[1])[:n]
    return [{"checks": c, "modules": len(sets[u]), "set": sets[u][:6]} for u, c in top]


def cohort(args):
    work, out = Path(args.work), Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    repo = work / "oma"
    t0 = time.monotonic()
    if not (repo / ".git").exists():
        repo.mkdir(parents=True, exist_ok=True)
        git(repo, "init", "-q")
        git(repo, "remote", "add", "origin", OMA_URL)
        git(repo, "fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", args.commit,
            timeout=900)
        git(repo, "config", "core.sparseCheckout", "true")
        (repo / ".git" / "info").mkdir(parents=True, exist_ok=True)
        (repo / ".git" / "info" / "sparse-checkout").write_text(
            "/proofs/\n/statements/\n/reductions/\n")
        git(repo, "checkout", "-q", "--detach", "FETCH_HEAD", timeout=3600)
    assert git(repo, "rev-parse", "HEAD").strip() == args.commit
    log(f"checkout in {time.monotonic() - t0:.0f} s")
    files = [p for p in git(repo, "ls-files", "proofs", "statements", "reductions").split("\n")
             if p.endswith(".lean")]
    texts = {}
    for p in files:
        try:
            texts[p] = (repo / p).read_text()
        except (OSError, UnicodeDecodeError):
            texts[p] = None
    proofs = sorted(p for p in files if p.startswith("proofs/"))
    index = {}
    for p in files:
        for lib, (d, _) in LIBS.items():
            if p.startswith(d + "/"):
                k = oma_key(p, lib)
                index[k] = None if k in index else p
    log(f"files {len(files)}: proofs {len(proofs)}, OMA module keys {len(index)}, "
        f"of them ambiguous {sum(1 for v in index.values() if v is None)}")

    def split(mods):
        oma = [m for m in mods if m.split(".")[0] in LIBS]
        return oma, [m for m in mods if m.split(".")[0] not in LIBS]

    mod_imports = {}
    for k, p in index.items():
        if p is not None and texts.get(p) is not None:
            mod_imports[k] = header(texts[p])[1]

    closure_memo = {}

    def oma_closure(m, stack=()):
        """(OMA modules m needs, itself last, in build order; or None if one is missing) and the
        longest import chain of OMA modules ending in m."""
        if m in closure_memo:
            return closure_memo[m]
        if m not in mod_imports or m in stack:
            closure_memo[m] = (None, 0)
            return closure_memo[m]
        order, depth = [], 0
        for d in split(mod_imports[m])[0]:
            sub, dd = oma_closure(d, stack + (m,))
            if sub is None:
                closure_memo[m] = (None, 0)
                return closure_memo[m]
            for x in sub:
                if x not in order:
                    order.append(x)
            depth = max(depth, dd)
        order.append(m)
        closure_memo[m] = (order, depth + 1)
        return closure_memo[m]

    def lib_of(mods):
        return sorted({x for m in mods for x in split(mod_imports[m])[1]})

    cats = {}
    pairs = []
    for p in proofs:
        text = texts[p]
        if text is None:
            cats["unreadable"] = cats.get("unreadable", 0) + 1
            continue
        kind = target_kind(text)
        imps, mods, _ = header(text)
        oma, lib = split(mods)
        order, bad, depth = [], False, 0
        for m in oma:
            sub, d = oma_closure(m)
            if sub is None:
                bad = True
                break
            order += [x for x in sub if x not in order]
            depth = max(depth, d)
        if kind is None:
            c = "declares no OMA.solution or OMA.disproof"
        elif bad:
            c = "imports a challenge module that is missing or ambiguous at the commit"
        elif not oma:
            c = "pair whose target is in the library (no challenge module)"
        else:
            c = "pair with challenge modules in the repository"
        cats[c] = cats.get(c, 0) + 1
        # The batch of ADR 0045 is the pairs whose challenge sits in the repository: ADR 0046's
        # counts of its challenge builds, modules and sets match those pairs' (the summary).
        if kind is None or bad or not oma:
            continue
        pairs.append({"proof": p, "kind": kind, "challenge": order, "depth": depth,
                      "header_imports": len(mods), "oma_imports": len(oma),
                      "lib_direct": sorted(set(lib)),
                      "lib_all": sorted(set(lib) | set(lib_of(order)))})
    log(json.dumps(cats, indent=1))
    # Import sets: a check's library modules, named directly by it or by a registry module of its
    # closure. A pair's solution is one check; each challenge module is a check of its own.
    used = sorted({m for pr in pairs for m in pr["challenge"]})
    sets, set_id = [], {}

    def sid(mods):
        key = "\n".join(mods)
        if key not in set_id:
            set_id[key] = len(sets)
            sets.append(mods)
        return set_id[key]

    pair_set = [sid(pr["lib_all"]) for pr in pairs]
    chal = {}
    for m in used:
        order, depth = oma_closure(m)
        chal[m] = {"set": sid(lib_of(order)), "closure": len(order) - 1, "depth": depth,
                   "header_imports": len(mod_imports[m]),
                   "lib_direct": len(split(mod_imports[m])[1])}
    prefixes = {}
    for s in sets:
        for x in s:
            prefixes[x.split(".")[0]] = prefixes.get(x.split(".")[0], 0) + 1
    builds = sum(len(pr["challenge"]) for pr in pairs)
    res = {
        "commit": args.commit,
        "proof_files": len(proofs),
        "categories": cats,
        "pairs": len(pairs),
        "pairs_with_challenge_modules": sum(1 for pr in pairs if pr["challenge"]),
        "challenge_module_builds_without_reuse": builds,
        "distinct_challenge_modules": len(used),
        "distinct_challenge_sets": len({tuple(pr["challenge"]) for pr in pairs if pr["challenge"]}),
        "distinct_direct_import_sets": {
            "pairs": len(set(pair_set)), "challenge_modules": len({c["set"] for c in chal.values()}),
            "both": len(set(pair_set) | {c["set"] for c in chal.values()})},
        "library_prefixes_in_sets": dict(sorted(prefixes.items(), key=lambda x: -x[1])[:20]),
        "most_used_direct_sets": {
            "pairs": top_sets(pair_set, sets), "challenge_modules": top_sets(
                [c["set"] for c in chal.values()], sets)},
        "solution_header_imports": dist([pr["header_imports"] for pr in pairs]),
        "solution_library_imports_in_closure": dist([len(pr["lib_all"]) for pr in pairs]),
        "solution_registry_closure": dist([len(pr["challenge"]) for pr in pairs]),
        "solution_registry_depth": dist([pr["depth"] for pr in pairs]),
        "challenge_header_imports": dist([c["header_imports"] for c in chal.values()]),
        "challenge_registry_closure": dist([c["closure"] for c in chal.values()]),
        "challenge_registry_depth": dist([c["depth"] for c in chal.values()]),
    }
    (out / "cohort.json").write_text(json.dumps(res, indent=1))
    log(json.dumps(res, indent=1))
    (out / "sets.json").write_text(json.dumps({
        "sets": sets, "pair_set": pair_set,
        "challenge_set": {m: c["set"] for m, c in chal.items()}}))
    # The sample: the first pairs in the order of the SHA-256 of their path, with their sources.
    order = sorted(pairs, key=lambda pr: hashlib.sha256(pr["proof"].encode()).hexdigest())
    sample = order[:args.sample]
    mods = {m for pr in sample for m in pr["challenge"]}
    (out / "sample.json").write_text(json.dumps({
        "commit": args.commit,
        "pairs": [{**pr, "text": texts[pr["proof"]]} for pr in sample],
        "modules": {m: {"path": index[m], "text": texts[index[m]]} for m in sorted(mods)}}))
    log(f"sample {len(sample)} pairs, {len(mods)} challenge modules")


# ---------------------------------------------------------------------------------------------
# Containers: production's verifier image, with a step pod's restrictions


def docker_args(runtime, image, *, name, mounts, env=(), detach=False, memory=None):
    a = ["docker", "run", "--runtime", runtime, "--name", name, "--network", "none",
         "--ulimit", f"nofile={NOFILE}:{NOFILE}", "--user", "65534:65534", "--cap-drop", "ALL",
         "--security-opt", "no-new-privileges", "--read-only", "--tmpfs", "/tmp:rw,exec,size=4g",
         "-e", "HOME=/tmp", "--workdir", "/tmp", "--entrypoint", "/bin/sh"]
    if detach:
        a.append("-d")
    if memory:
        a += ["--memory", memory, "--memory-swap", memory]
    for src, dst, mode in mounts:
        a += ["-v", f"{src}:{dst}:{mode}"]
    for k, v in env:
        a += ["-e", f"{k}={v}"]
    return a + [image]


def lean_env(env_dir, *extra):
    lp = ":".join([*extra, f"/opt/env/{Path(env_dir).name}/lib/lean"])
    return [("LEAN_PATH", lp), ("LEAN_SYSROOT", TC), ("LD_LIBRARY_PATH", f"{TC}/lib/lean:{TC}/lib")]


def writable(path):
    path.mkdir(parents=True, exist_ok=True)
    os.chmod(path, 0o777)
    return path


class Box:
    """A long-lived runc container; each command runs under the static timer with `docker exec`."""

    def __init__(self, image, env_dir, work, name):
        self.name, self.work, self.env_dir = name, writable(Path(work)), env_dir
        writable(self.work / "r")
        subprocess.run(["docker", "rm", "-f", name], capture_output=True)
        mounts = [(Path(env_dir), f"/opt/env/{Path(env_dir).name}", "ro"), (self.work, "/work", "rw"),
                  (Path(os.environ["RUNNER_TEMP"]) / "timer", "/qed-timer", "ro")]
        # A cap per worker, so a pair that needs more memory fails alone instead of the runner.
        subprocess.run(docker_args("runc", image, name=name, mounts=mounts, detach=True,
                                   memory=BOX_MEMORY) +
                       ["-c", "trap 'exit 0' TERM; while :; do sleep 3600 & wait $!; done"],
                       check=True, capture_output=True)
        self.n = 0

    def run(self, argv, env, limit=600, stdout=None):
        """Run argv; the timer's record, with the tails of stdout and stderr on a failure."""
        self.n += 1
        r = f"/work/r/{self.n}"
        out = stdout or f"{r}.out"
        cmd = ["docker", "exec"] + [x for k, v in env for x in ("-e", f"{k}={v}")] + [
            self.name, "/qed-timer", f"{r}.json", out, f"{r}.err", str(limit), *argv]
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=limit + 120)
        host = self.work / "r" / str(self.n)
        rec = {"docker_exit": p.returncode}
        try:
            rec.update(json.loads(Path(f"{host}.json").read_text()))
        except (OSError, ValueError):
            rec["docker_err"] = p.stderr[-800:]
        if rec.get("exit") != 0:
            for suffix in (".err", ".out"):
                try:
                    rec["tail" + suffix] = Path(f"{host}{suffix}").read_bytes()[-1500:].decode(
                        errors="replace")
                except OSError:
                    pass
        for suffix in (".json", ".err", ".out"):
            Path(f"{host}{suffix}").unlink(missing_ok=True)
        return rec

    def close(self):
        subprocess.run(["docker", "rm", "-f", self.name], capture_output=True)


def cpu(rec):
    return round(rec.get("user_s", 0) + rec.get("sys_s", 0), 3) if "user_s" in rec else None


# ---------------------------------------------------------------------------------------------
# The module graph of the library image, and the closures of the import sets


def graph(args):
    data, out = Path(args.data), Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    s = json.loads((data / "sets.json").read_text())
    sets = s["sets"]
    roots = sorted({m for st in sets for m in st})
    box = Box(args.verify, args.env_dir, Path(args.work) / "graph", "qedgraph")
    (box.work / "roots.txt").write_text("".join(m + "\n" for m in roots))
    shutil.copy(HERE / "graph.lean", box.work / "graph.lean")
    os.chmod(box.work / "graph.lean", 0o644)
    os.chmod(box.work / "roots.txt", 0o644)
    rec = box.run([LEAN, "--run", "/work/graph.lean", "/work/roots.txt", "/work/graph.jsonl"],
                  lean_env(args.env_dir), limit=1800)
    log("graph:", json.dumps(rec)[:3000])
    box.close()
    nodes = {}
    for line in (box.work / "graph.jsonl").read_text().splitlines():
        d = json.loads(line)
        nodes[d["module"]] = d
    names = sorted(nodes)
    idx = {m: i for i, m in enumerate(names)}
    sys.setrecursionlimit(100000)
    memo = {}

    def clo(m):
        """The modules m needs, itself included, as a bit set over `names`."""
        if m in memo:
            return memo[m]
        bits = 1 << idx[m]
        for d in nodes[m].get("imports", []):
            if d in idx:
                bits |= clo(d)
        memo[m] = bits
        return bits

    for m in names:
        clo(m)
    missing = {m for m, d in nodes.items() if d.get("missing")}
    closure_of, size_of, missing_of = [], [], []
    for st in sets:
        bits = 0
        for m in st:
            bits |= clo(m) if m in idx else 0
        closure_of.append(hashlib.sha256(bits.to_bytes((bits.bit_length() + 7) // 8, "little"))
                          .hexdigest()[:16])
        size_of.append(bin(bits).count("1"))
        missing_of.append(sorted(m for m in st if m in missing or m not in idx))
    (out / "closures.json").write_text(json.dumps({
        "modules_in_graph": len(names), "missing": sorted(missing),
        "graph_record": rec, "closure_of_set": closure_of, "size_of_set": size_of,
        "missing_of_set": missing_of}))
    log(f"modules in graph {len(names)}, missing {len(missing)}")
    # Logged as well as uploaded: a runner lost before the upload keeps this in its log.
    log(json.dumps(closure_summary(json.loads((out / "closures.json").read_text()), s), indent=1))


# ---------------------------------------------------------------------------------------------
# A delta export, as ADR 0056 decision 1 describes it, from today's closure export


NAME_KEYS = {"name", "pre", "typeName", "induct", "ctor", "param"}
NAME_LISTS = {"levelParams", "all"}
LEVEL_KEYS = {"sort", "succ"}
LEVEL_LISTS = {"max", "imax", "us"}
EXPR_KEYS = {"type", "value", "body", "fn", "arg", "struct", "expr", "rhs"}


def walk_refs(obj, on_name, on_level, on_expr):
    """Call back for every index an export object refers to, by the key it sits under."""
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k in NAME_KEYS and isinstance(v, int):
                on_name(v)
            elif k in NAME_LISTS and isinstance(v, list):
                for x in v:
                    if isinstance(x, int):
                        on_name(x)
            elif k == "ctors" and isinstance(v, list) and v and isinstance(v[0], int):
                for x in v:
                    on_name(x)
            elif k in LEVEL_KEYS and isinstance(v, int):
                on_level(v)
            elif k in LEVEL_LISTS and isinstance(v, list):
                for x in v:
                    if isinstance(x, int):
                        on_level(x)
            elif k in EXPR_KEYS and isinstance(v, int):
                on_expr(v)
            elif k in ("in", "il", "ie", "i", "idx", "bvar", "cidx", "nfields") or k.startswith("num"):
                continue
            elif isinstance(v, (dict, list)):
                walk_refs(v, on_name, on_level, on_expr)
    elif isinstance(obj, list):
        for x in obj:
            walk_refs(x, on_name, on_level, on_expr)


def remap(obj, nm, lv, ex):
    """The object with every index renumbered: a delta's own numbering."""
    if isinstance(obj, dict):
        o = {}
        for k, v in obj.items():
            if k in NAME_KEYS and isinstance(v, int):
                o[k] = nm(v)
            elif k in NAME_LISTS and isinstance(v, list):
                o[k] = [nm(x) if isinstance(x, int) else x for x in v]
            elif k == "ctors" and isinstance(v, list) and v and isinstance(v[0], int):
                o[k] = [nm(x) for x in v]
            elif k in LEVEL_KEYS and isinstance(v, int):
                o[k] = lv(v)
            elif k in LEVEL_LISTS and isinstance(v, list):
                o[k] = [lv(x) if isinstance(x, int) else x for x in v]
            elif k in EXPR_KEYS and isinstance(v, int):
                o[k] = ex(v)
            elif k == "in":
                o[k] = nm(v)
            elif k == "il":
                o[k] = lv(v)
            elif k == "ie":
                o[k] = ex(v)
            else:
                o[k] = remap(v, nm, lv, ex)
        return o
    if isinstance(obj, list):
        return [remap(x, nm, lv, ex) for x in obj]
    return obj


def dumps(o):
    return json.dumps(o, separators=(",", ":"), ensure_ascii=False)


DECL_KINDS = ("axiom", "def", "thm", "opaque", "quot", "inductive")
INDEX_KEY = re.compile(rb'"(in|il|ie)":(\d+)')


class Lines:
    """The lines of a file by number, from a memory map and an array of offsets: a closure export
    can pass 500 MB, and holding its lines as objects took a worker past the runner's memory."""

    def __init__(self, path):
        self.f = open(path, "rb")
        size = os.fstat(self.f.fileno()).st_size
        self.m = mmap.mmap(self.f.fileno(), 0, access=mmap.ACCESS_READ) if size else b""
        self.starts = array.array("q", [0])
        pos = self.m.find(b"\n")
        while pos != -1:
            self.starts.append(pos + 1)
            pos = self.m.find(b"\n", pos + 1)
        self.size = size
        self.nonempty = sum(1 for i in range(len(self)) if self.end(i) > self.starts[i])

    def __len__(self):
        return len(self.starts)

    def end(self, i):
        return self.starts[i + 1] - 1 if i + 1 < len(self.starts) else self.size

    def __getitem__(self, i):
        return self.m[self.starts[i]:self.end(i)]

    def __iter__(self):
        return (self[i] for i in range(len(self)))

    def close(self):
        if isinstance(self.m, mmap.mmap):
            self.m.close()
        self.f.close()


class Lazy:
    """Objects of an export by index, parsed from their line when first asked for."""

    def __init__(self, lines):
        self.lines, self.at, self.memo = lines, {}, {}

    def __getitem__(self, i):
        o = self.memo.get(i)
        if o is None:
            o = json.loads(self.lines[self.at[i]])
            self.memo[i] = o
        return o


def delta_stats(export_path, describe_path, modules, header_imports, keep=None):
    """For each module of `modules`: the delta export that `qed-export --delta` would write for it
    (ADR 0056 decision 1), derived from today's closure export of the run's modules.

    The delta holds a header (format, Lean's commit, the module's imports), the module's own
    declarations with every name, level and expression they use, and for each constant they refer
    to outside themselves one line with its name, universe parameters and type, whose expressions it
    also holds. Constants that those types mention are named, not declared."""
    # Index the lines and parse only what a delta reaches: a closure export has hundreds of
    # thousands of lines, and four workers that parsed all of them would not fit the runner.
    lines = Lines(export_path)
    names, levels, exprs = Lazy(lines), Lazy(lines), Lazy(lines)
    by_kind = {b"in": names.at, b"il": levels.at, b"ie": exprs.at}
    const_decl, const_type, const_lps, meta = {}, {}, {}, None
    for ln, b in enumerate(lines):
        if not b:
            continue
        k = INDEX_KEY.search(b)
        if k:
            by_kind[k.group(1)][int(k.group(2))] = ln
            continue
        o = json.loads(b)
        if "meta" in o:
            meta = o
            continue
        (kind, d), = [(k, v) for k, v in o.items() if k in DECL_KINDS]
        members = [d] if kind != "inductive" else [*d.get("types", []), *d.get("ctors", []),
                                                   *d.get("recs", [])]
        for c in members:
            const_decl[c["name"]] = ln
            const_type[c["name"]] = c["type"]
            const_lps[c["name"]] = c.get("levelParams", [])
    decls = Lazy(lines)
    decls.at = {ln: ln for ln in set(const_decl.values())}
    name_memo = {0: ()}

    def parts(i):
        chain = []
        while i not in name_memo:
            chain.append(i)
            o = names[i]
            i = (o.get("str") or o.get("num"))["pre"]
        r = name_memo[i]
        for j in reversed(chain):
            o = names[j]
            r = r + ((o["str"]["str"],) if "str" in o else (o["num"]["i"],))
            name_memo[j] = r
        return r

    by_parts = {parts(n): n for n in const_decl}
    own = {}
    for line in describe_path.read_text().splitlines():
        d = json.loads(line)
        own.setdefault(d["module"], []).append(tuple(d["parts"]))
    results = {}
    module_consts = {m: {by_parts[p] for p in own.get(m, []) if p in by_parts} for m in modules}
    for m in modules:
        new = module_consts[m]
        if not new:
            results[m] = {"declarations": 0}
            continue
        need_n, need_l, need_e = set(), set(), set()
        ext = set()

        def add_name(i):
            while i and i not in need_n:
                need_n.add(i)
                o = names[i]
                i = (o.get("str") or o.get("num"))["pre"]

        def add_level(i):
            stack = [i]
            while stack:
                x = stack.pop()
                if x == 0 or x in need_l:
                    continue
                need_l.add(x)
                walk_refs({k: v for k, v in levels[x].items() if k != "il"}, add_name,
                          stack.append, lambda _: None)

        def add_exprs(roots, collect):
            stack = list(roots)
            while stack:
                x = stack.pop()
                if x in need_e:
                    continue
                need_e.add(x)
                o = exprs[x]
                if collect:
                    if "const" in o and o["const"]["name"] not in new:
                        ext.add(o["const"]["name"])
                    if "proj" in o and o["proj"]["typeName"] not in new:
                        ext.add(o["proj"]["typeName"])
                walk_refs({k: v for k, v in o.items() if k != "ie"}, add_name, add_level,
                          stack.append)

        decl_ids = sorted({const_decl[c] for c in new})
        roots = []
        for di in decl_ids:
            walk_refs(decls[di], add_name, add_level, roots.append)
        add_exprs(roots, True)
        own_e = len(need_e)
        # A closure export declares every constant it names, so each external has its type here.
        ext_roots = []
        for c in sorted(ext):
            add_name(c)
            for lp in const_lps.get(c, []):
                add_name(lp)
            if c in const_type:
                ext_roots.append(const_type[c])
        add_exprs(ext_roots, False)
        nm = {i: k + 1 for k, i in enumerate(sorted(need_n))}
        lv = {i: k + 1 for k, i in enumerate(sorted(need_l))}
        ex = {i: k for k, i in enumerate(sorted(need_e))}
        nmf = lambda i: nm.get(i, 0)  # noqa: E731
        lvf = lambda i: lv.get(i, 0)  # noqa: E731
        exf = lambda i: ex[i]  # noqa: E731
        out = [dumps(meta or {}), dumps({"imports": header_imports.get(m, [])})]
        out += [dumps(remap(names[i], nmf, lvf, exf)) for i in sorted(need_n)]
        out += [dumps(remap(levels[i], nmf, lvf, exf)) for i in sorted(need_l)]
        expr_lines = [dumps(remap(exprs[i], nmf, lvf, exf)) for i in sorted(need_e)]
        out += expr_lines
        out += [dumps({"external": {"name": nmf(c), "levelParams": [nmf(x) for x in const_lps.get(c, [])],
                                    "type": exf(const_type[c]) if c in const_type else None}})
                for c in sorted(ext)]
        out += [dumps(remap(decls[di], nmf, lvf, exf)) for di in decl_ids]
        # The depth of the declarations' expressions: the longest path in their DAG.
        depth = {}
        for x in sorted(need_e):
            o = exprs[x]
            kids = []
            walk_refs({k: v for k, v in o.items() if k != "ie"}, lambda _: None,
                      lambda _: None, kids.append)
            depth[x] = 1 + max((depth.get(k, 0) for k in kids), default=0)
        own_roots = set()
        for di in decl_ids:
            walk_refs(decls[di], lambda _: None, lambda _: None, own_roots.add)
        registry = {c for other in modules if other != m for c in module_consts[other]}
        sizes = [len(x.encode()) + 1 for x in out]
        if keep and m in keep:
            Path(keep[m]).write_text("".join(x + "\n" for x in out))
        results[m] = {
            "declarations": len(new),
            "declaration_lines": len(decl_ids),
            "external_constants": len(ext),
            "external_registry": len(ext & registry),
            "lines": len(out),
            "bytes": sum(sizes),
            "max_line_bytes": max(sizes),
            "names": len(need_n), "levels": len(need_l), "expressions": len(need_e),
            # Expressions only the externals' types need, and their bytes: what the types of the
            # constants a submission names add to its delta.
            "expressions_for_external_types": len(need_e) - own_e,
            "expression_bytes": sum(len(x.encode()) + 1 for x in expr_lines),
            "depth": max((depth[x] for x in own_roots if x in depth), default=0),
        }
    closure = {"bytes": export_path.stat().st_size, "lines": lines.nonempty}
    lines.close()
    return results, closure


# ---------------------------------------------------------------------------------------------
# Building, exporting and checking the sample's pairs


def library_present(lib, m):
    return m.split(".")[0] in CORE_PREFIXES or (lib / (m.replace(".", "/") + ".olean")).exists()


def pairs(args):
    data, out = Path(args.data), Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    sample = json.loads((data / "sample.json").read_text())
    lib = Path(args.env_dir) / "lib" / "lean"
    chosen, skipped = [], {}
    also = {int(x) for x in args.also.split(",") if x}
    order = sorted(also) + [i for i in range(len(sample["pairs"])) if i >= args.start]
    for i in order:
        pr = sample["pairs"][i]
        if i % args.shards != args.shard:
            continue
        missing = [m for m in pr["lib_all"] if not library_present(lib, m)]
        if missing:
            skipped[missing[0].split(".")[0]] = skipped.get(missing[0].split(".")[0], 0) + 1
            continue
        chosen.append({**pr, "i": i})
        if len(chosen) >= args.want:
            break
    log(f"shard {args.shard}: {len(chosen)} pairs; skipped for a module the image lacks: {skipped}")
    (out / f"shard-{args.shard}.json").write_text(json.dumps({"chosen": len(chosen),
                                                              "skipped": skipped}))
    # Workers start no pair after the deadline, so the run's runner time stays within its budget.
    deadline = time.time() + args.minutes * 60
    procs = []
    for k in range(args.parallel):
        chunk = chosen[k::args.parallel]
        f = Path(args.work) / f"chunk-{k}.json"
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(json.dumps(chunk))
        procs.append(subprocess.Popen([sys.executable, __file__, "worker", "--verify", args.verify,
                                       "--env-dir", args.env_dir, "--data", args.data,
                                       "--out", args.out, "--work", args.work, "--chunk", str(f),
                                       "--k", str(k), "--shard", str(args.shard),
                                       "--deadline", str(deadline)]))
    codes = [p.wait() for p in procs]
    log("workers:", codes)


def worker(args):
    sample = json.loads((Path(args.data) / "sample.json").read_text())
    modules = sample["modules"]
    chunk = json.loads(Path(args.chunk).read_text())
    work = writable(Path(args.work) / f"w{args.k}")
    for d in ("src", "olean"):
        writable(work / d)
    box = Box(args.verify, args.env_dir, work, f"qedw{args.shard}-{args.k}")
    built, seen, kept = {}, set(), 0
    res_file = Path(args.out) / f"pairs-{args.shard}-{args.k}.jsonl"
    for pr in chunk:
        if time.time() > args.deadline:
            break
        t0 = time.monotonic()
        rec = {"i": pr["i"], "proof": pr["proof"], "challenge": pr["challenge"],
               "header_imports": pr["header_imports"], "builds": []}
        ok = True
        for m in pr["challenge"]:
            if m in built:
                ok = ok and built[m]
                continue
            rel = m.replace(".", "/")
            src = work / "src" / f"{rel}.lean"
            for d in (src.parent, work / "olean" / Path(rel).parent):
                writable(d)
            src.write_text(modules[m]["text"])
            os.chmod(src, 0o644)
            r = box.run([LEAN, "-R", "/work/src", "-o", f"/work/olean/{rel}.olean",
                         f"/work/src/{rel}.lean"], lean_env(args.env_dir, "/work/olean"),
                        limit=BUILD_LIMIT)
            built[m] = r.get("exit") == 0
            rec["builds"].append({"module": m, "cpu_s": cpu(r), "wall_s": r.get("wall_s"),
                                  "rss_kib": r.get("rss_kib"), "exit": r.get("exit"),
                                  **({"tail": r.get("tail.err") or r.get("tail.out")}
                                     if not built[m] else {})})
            ok = ok and built[m]
        if not ok:
            rec["status"] = "challenge build failed"
            append(res_file, rec)
            continue
        pdir = writable(work / f"p{pr['i']}")
        (pdir / "QedSubmission.lean").write_text(pr["text"])
        os.chmod(pdir / "QedSubmission.lean", 0o644)
        env = lean_env(args.env_dir, "/work/olean", f"/work/p{pr['i']}")
        r = box.run([LEAN, "-R", f"/work/p{pr['i']}", "-o", f"/work/p{pr['i']}/QedSubmission.olean",
                     f"/work/p{pr['i']}/QedSubmission.lean"], env, limit=BUILD_LIMIT)
        rec["solution_build"] = {"cpu_s": cpu(r), "wall_s": r.get("wall_s"),
                                 "rss_kib": r.get("rss_kib"), "exit": r.get("exit")}
        if r.get("exit") != 0:
            rec["status"] = "solution build failed" + (" (time limit)" if r.get("killed") else "")
            rec["tail"] = r.get("tail.err") or r.get("tail.out")
            append(res_file, rec)
            continue
        r = box.run([EXPORT, "--describe-out", f"/work/p{pr['i']}/describe.jsonl",
                     *pr["challenge"], "QedSubmission"], env,
                    stdout=f"/work/p{pr['i']}/export.ndjson", limit=BUILD_LIMIT)
        rec["export"] = {"cpu_s": cpu(r), "wall_s": r.get("wall_s"), "rss_kib": r.get("rss_kib"),
                         "exit": r.get("exit")}
        if r.get("exit") != 0:
            rec["status"] = "export failed"
            rec["tail"] = r.get("tail.err")
            append(res_file, rec)
            continue
        hdr = {"QedSubmission": header(pr["text"])[1]}
        for m in pr["challenge"]:
            hdr[m] = header(modules[m]["text"])[1]
        t1 = time.monotonic()
        try:
            keep = ({"QedSubmission": Path(args.out) / f"delta-{pr['i']}.ndjson"}
                    if kept < 2 else None)
            stats, closure = guarded(delta_stats, pdir / "export.ndjson", pdir / "describe.jsonl",
                                     ["QedSubmission", *pr["challenge"]], hdr, keep)
            kept += 1 if keep else 0
        except Exception as e:  # a bench: record what broke and go on
            rec["status"] = f"delta failed: {e!r}"[:300]
            append(res_file, rec)
            continue
        rec["delta_seconds"] = round(time.monotonic() - t1, 3)
        rec["closure_export"] = closure
        rec["delta"] = stats["QedSubmission"]
        rec["challenge_deltas"] = {m: {**stats[m], "header_imports": len(hdr[m])}
                                   for m in pr["challenge"] if m not in seen}
        seen |= set(pr["challenge"])
        (pdir / "export.ndjson").unlink(missing_ok=True)
        (pdir / "describe.jsonl").unlink(missing_ok=True)
        rec["kernels"] = {}
        for kname, argv in KERNELS.items():
            r = box.run([*argv, "QedSubmission"], env, limit=KERNEL_LIMIT)
            rec["kernels"][kname] = {"cpu_s": cpu(r), "wall_s": r.get("wall_s"),
                                     "rss_kib": r.get("rss_kib"), "exit": r.get("exit"),
                                     "killed": r.get("killed")}
            if r.get("exit") != 0:
                rec["kernels"][kname]["tail"] = (r.get("tail.err") or r.get("tail.out") or "")[-600:]
        rec["status"] = "ok"
        rec["seconds"] = round(time.monotonic() - t0, 2)
        append(res_file, rec)
        # The whole record in the log too: run 50543049871 lost its runner before the upload.
        log("record " + json.dumps(rec, separators=(",", ":")))
    box.close()


def guarded(fn, *a, timeout=DELTA_LIMIT, memory=DELTA_MEMORY):
    """fn(*a) in a forked child with an address-space cap and a time limit, so that one large
    export fails alone instead of taking the runner's memory (run 50543049871 lost its runner)."""
    r, w = os.pipe()
    pid = os.fork()
    if pid == 0:
        os.close(r)
        try:
            if sys.platform == "linux":
                resource.setrlimit(resource.RLIMIT_AS, (memory, memory))
            out = json.dumps(["ok", fn(*a)])
        except BaseException as e:  # noqa: BLE001 - reported to the parent
            out = json.dumps(["error", repr(e)[:300]])
        with os.fdopen(w, "w") as f:
            f.write(out)
        os._exit(0)
    os.close(w)
    chunks, end = [], time.monotonic() + timeout
    while True:
        left = end - time.monotonic()
        ready = select.select([r], [], [], max(left, 0))[0] if left > 0 else []
        if not ready:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
            os.close(r)
            raise TimeoutError(f"over {timeout} s")
        b = os.read(r, 1 << 20)
        if not b:
            break
        chunks.append(b)
    os.close(r)
    os.waitpid(pid, 0)
    if not chunks:
        raise RuntimeError("the child ended without a result")
    status, value = json.loads(b"".join(chunks))
    if status != "ok":
        raise RuntimeError(value)
    return value


def append(path, rec):
    with path.open("a") as f:
        f.write(json.dumps(rec) + "\n")
    if rec.get("status") not in (None, "ok"):
        log("failed " + json.dumps({"i": rec.get("i"), "proof": rec.get("proof"),
                                    "status": rec["status"], "tail": (rec.get("tail") or "")[-400:],
                                    "builds": [b for b in rec.get("builds", []) if b.get("exit")],
                                    "solution_build": rec.get("solution_build"),
                                    "export": rec.get("export")}))


def runsc_kernels(args):
    """Today's counted kernels under the pinned gVisor, each in a sandbox of its own as a step pod
    runs: the solution's module replay on top of its imports, and the same imports alone. Time from
    the static timer inside the sandbox; memory from the sandbox's cgroup on the host."""
    out = Path(args.out)
    recs = []
    for f in sorted(out.glob(f"pairs-{args.shard}-*.jsonl")):
        recs += [json.loads(x) for x in f.read_text().splitlines()]
    ok = [r for r in recs if r.get("status") == "ok"]
    ok.sort(key=lambda r: r["i"])
    # The two slowest checks first, then the first pairs of the sample and the two largest deltas.
    slow = lambda r: -max((r.get("kernels", {}).get(x, {}).get("cpu_s") or 0) for x in KERNELS)  # noqa: E731
    pick = []
    for r in [*sorted(ok, key=slow)[:2], *ok[:args.pairs],
              *sorted(ok, key=lambda r: -r["delta"].get("bytes", 0))[:2]]:
        if r not in pick:
            pick.append(r)
    sample = json.loads((Path(args.data) / "sample.json").read_text())
    by_i = {p["proof"]: p for p in sample["pairs"]}
    res_file = out / f"runsc-{args.shard}.jsonl"
    eid = Path(args.env_dir).name
    warmed = False
    for r in pick:
        k = None
        for kk in range(args.parallel):
            if (Path(args.work) / f"w{kk}" / f"p{r['i']}" / "QedSubmission.olean").exists():
                k = kk
        if k is None:
            continue
        work = Path(args.work) / f"w{k}"
        pdir = work / f"p{r['i']}"
        # The import-only control: the solution's header and nothing else.
        (pdir / "QedImportOnly.lean").write_text(
            "\n".join(header(by_i[r["proof"]]["text"])[0]) + "\n")
        os.chmod(pdir / "QedImportOnly.lean", 0o644)
        box = Box(args.verify, args.env_dir, work, f"qedctl{args.shard}")
        env = lean_env(args.env_dir, "/work/olean", f"/work/p{r['i']}")
        b = box.run([LEAN, "-R", f"/work/p{r['i']}", "-o", f"/work/p{r['i']}/QedImportOnly.olean",
                     f"/work/p{r['i']}/QedImportOnly.lean"], env)
        box.close()
        if b.get("exit") != 0:
            continue
        row = {"i": r["i"], "proof": r["proof"], "delta_bytes": r["delta"].get("bytes"),
               "declarations": r["delta"].get("declarations"), "runs": []}
        if not warmed:
            # One discarded run first: the first sandbox to read the library is slower (run
            # 50533255452 measured 26 s of CPU for an import that later took 6 s to 8 s).
            row["warmup"] = sandboxed(args, work, eid, env, "runsc",
                                      [*KERNELS["lean-4.33.1"], "QedImportOnly"])
            warmed = True
        for runtime, reps in (("runsc", args.reps), ("runc", 1)):
            for rep in range(reps):
                for kname, argv in KERNELS.items():
                    for mod in ("QedSubmission", "QedImportOnly"):
                        row["runs"].append({"runtime": runtime, "kernel": kname, "module": mod,
                                            "rep": rep, **sandboxed(args, work, eid, env, runtime,
                                                                    [*argv, mod])})
        append(res_file, row)
        log(json.dumps({"i": r["i"], "runs": [(x["runtime"], x["kernel"], x["module"], x.get("cpu_s"),
                                                x.get("memory_peak_kib")) for x in row["runs"]]}))


def sandboxed(args, work, eid, env, runtime, argv):
    name = f"qedk{args.shard}"
    res = writable(Path(args.work) / f"res-{args.shard}")
    for f in res.iterdir():
        f.unlink()
    mounts = [(Path(args.env_dir), f"/opt/env/{eid}", "ro"), (work, "/work", "ro"),
              (res, "/res", "rw"), (Path(os.environ["RUNNER_TEMP"]) / "timer", "/qed-timer", "ro")]
    subprocess.run(["docker", "rm", "-f", name], capture_output=True)
    script = ("/qed-timer /res/t.json /res/out /res/err 900 \"$@\"; : > /res/done; "
              "trap 'exit 0' TERM; sleep 300 & wait $!")
    p = subprocess.run(docker_args(runtime, args.verify, name=name, mounts=mounts, env=env,
                                   detach=True, memory="10g") + ["-c", script, "sh", *argv],
                       capture_output=True, text=True)
    if p.returncode != 0:
        return {"error": p.stderr[-500:]}
    t0 = time.monotonic()
    while not (res / "done").exists() and time.monotonic() - t0 < 1000:
        time.sleep(0.2)
    rec = {}
    try:
        rec = json.loads((res / "t.json").read_text())
    except (OSError, ValueError):
        pass
    rec["cpu_s"] = cpu(rec)
    pid = subprocess.run(["docker", "inspect", "-f", "{{.State.Pid}}", name], capture_output=True,
                         text=True).stdout.strip()
    try:
        cg = Path(f"/proc/{pid}/cgroup").read_text().strip().split("::", 1)[1]
        base = Path("/sys/fs/cgroup") / cg.lstrip("/")
        rec["memory_peak_kib"] = int((base / "memory.peak").read_text()) // 1024
        rec["memory_current_kib"] = int((base / "memory.current").read_text()) // 1024
        stat = dict(x.split() for x in (base / "memory.stat").read_text().splitlines())
        rec["memory_anon_kib"] = int(stat.get("anon", 0)) // 1024
        rec["memory_file_kib"] = int(stat.get("file", 0)) // 1024
    except (OSError, IndexError, ValueError) as e:
        rec["memory_error"] = repr(e)[:200]
    if rec.get("exit") != 0:
        try:
            rec["tail"] = (res / "err").read_bytes()[-600:].decode(errors="replace")
        except OSError:
            pass
    subprocess.run(["docker", "rm", "-f", name], capture_output=True)
    return rec


# ---------------------------------------------------------------------------------------------
# The summary


def closure_summary(cl, sets):
    """Distinct import closures of the cohort's checks, and how many checks the largest pools
    serve."""
    cof, sof, mof = cl["closure_of_set"], cl["size_of_set"], cl["missing_of_set"]

    def closures(uses):
        ok = [u for u in uses if not mof[u]]
        counts = {}
        for u in ok:
            counts[cof[u]] = counts.get(cof[u], 0) + 1
        top = sorted(counts.values(), reverse=True)
        cover = {n: round(sum(top[:n]) / len(ok), 4) for n in (1, 10, 100, 1000, 10000) if ok}
        return {"checks": len(uses), "checks_whose_set_the_image_has": len(ok),
                "distinct_closures": len(counts), "share_covered_by_top_n": cover,
                "closure_modules": dist([sof[u] for u in ok]),
                "singletons": sum(1 for c in top if c == 1)}
    ps, cs = sets["pair_set"], list(sets["challenge_set"].values())
    missing = sorted({m for x in mof for m in x})
    return {"modules_in_graph": cl["modules_in_graph"], "missing_modules": len(cl["missing"]),
            "missing_named_by_sets": len(missing), "missing_examples": missing[:25],
            "pairs": closures(ps), "challenge_modules": closures(cs), "both": closures(ps + cs)}


def with_lost_log(path, ok):
    """This run's pairs together with those of run 50543049871, whose runner was lost before its
    upload: its log has, for each pair it finished, the delta's bytes and declarations and each
    counted kernel's CPU, and a line for each pair that failed."""
    rows, failed = [], 0
    for line in path.read_text(errors="replace").splitlines():
        line = line[line.find("{"):] if "{" in line else ""
        if not line.startswith('{"i"'):
            continue
        try:
            d = json.loads(line)
        except ValueError:
            continue
        if "k" in d:
            rows.append({"bytes": d["delta"], "declarations": d["decls"], "cpu": d["k"]})
        elif "status" in d:
            failed += 1
    rows += [{"bytes": r["delta"].get("bytes"), "declarations": r["delta"].get("declarations"),
              "cpu": [r["kernels"].get(k, {}).get("cpu_s") for k in KERNELS]} for r in ok]
    names = list(KERNELS)
    worst = [max(c or 0 for c in r["cpu"]) for r in rows]
    res = {"pairs": len(rows), "lost_run_pairs": len(rows) - len(ok), "lost_run_failed": failed,
           "bytes": dist([r["bytes"] for r in rows]),
           "declarations": dist([r["declarations"] for r in rows])}
    for j, k in enumerate(names):
        c = [r["cpu"][j] for r in rows]
        res[k] = {"cpu_s": dist(c), "over_30s": sum(1 for x in c if (x or 0) > 30),
                  "over_17_6s": sum(1 for x in c if (x or 0) > 30 / 1.7)}
    res["pairs_with_a_counted_kernel_over"] = {
        "30s": sum(1 for x in worst if x > 30), "17_6s": sum(1 for x in worst if x > 30 / 1.7),
        "share_30s": wilson(sum(1 for x in worst if x > 30), len(worst)),
        "share_17_6s": wilson(sum(1 for x in worst if x > 30 / 1.7), len(worst))}
    return res


def summary(args):
    data, out = Path(args.data), Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    co = json.loads((data / "cohort" / "cohort.json").read_text())
    sets = json.loads((data / "cohort" / "sets.json").read_text())
    res = {"cohort": co}
    for f in ("prs-summary.json", "api.json"):
        p = data / "cohort" / f
        if p.exists():
            res[f[:-5]] = json.loads(p.read_text())
    cl = None
    for p in data.glob("*/closures.json"):
        cl = json.loads(p.read_text())
    if cl:
        res["import_sets"] = {**closure_summary(cl, sets),
                              "distinct_direct_sets": co["distinct_direct_import_sets"]}
    recs, runsc, shards = [], [], []
    for p in sorted(data.glob("*/pairs-*.jsonl")):
        recs += [json.loads(x) for x in p.read_text().splitlines()]
    for p in sorted(data.glob("*/runsc-*.jsonl")):
        runsc += [json.loads(x) for x in p.read_text().splitlines()]
    for p in sorted(data.glob("*/shard-*.json")):
        shards.append(json.loads(p.read_text()))
    ok = [r for r in recs if r.get("status") == "ok"]
    statuses = {}
    for r in recs:
        s = r.get("status", "?")
        statuses[s] = statuses.get(s, 0) + 1
    chal = {}
    for r in ok:
        for m, d in r.get("challenge_deltas", {}).items():
            chal.setdefault(m, d)
    cd = [d for d in chal.values() if d.get("declarations")]

    def deltas(rows):
        return {k: dist([d.get(k) for d in rows]) for k in
                ("bytes", "lines", "declarations", "external_constants", "external_registry",
                 "depth", "max_line_bytes", "expressions", "expressions_for_external_types",
                 "expression_bytes")}
    res["sample"] = {"pairs_tried": len(recs), "statuses": statuses, "shards": shards}
    res["solution_deltas"] = {**deltas([r["delta"] for r in ok]),
                              "header_imports": dist([r["header_imports"] for r in ok])}
    res["challenge_deltas"] = {**deltas(cd), "modules": len(cd),
                               "header_imports": dist([d.get("header_imports") for d in cd])}
    # A pair's check with its registry closure: the solution's delta and the deltas of the
    # challenge modules it imports, as decision 1's closure limit sums them.
    tot = [(r["delta"].get("bytes", 0) + sum(chal.get(m, {}).get("bytes", 0) for m in r["challenge"]),
            r["delta"].get("declarations", 0) + sum(chal.get(m, {}).get("declarations", 0)
                                                    for m in r["challenge"]))
           for r in ok if all(m in chal for m in r["challenge"])]
    res["registry_closure_totals"] = {"bytes": dist([t[0] for t in tot]),
                                      "declarations": dist([t[1] for t in tot])}
    res["closure_exports"] = {k: dist([r["closure_export"][k] for r in ok]) for k in ("bytes", "lines")}
    res["build_and_export"] = {
        "solution_build_cpu_s": dist([r["solution_build"]["cpu_s"] for r in ok]),
        "challenge_build_cpu_s": dist([b["cpu_s"] for r in recs for b in r.get("builds", [])]),
        "export_cpu_s": dist([r["export"]["cpu_s"] for r in ok]),
        "delta_python_s": dist([r.get("delta_seconds") for r in ok])}
    kern = {}
    for kname in KERNELS:
        rows = [r["kernels"][kname] for r in ok if kname in r.get("kernels", {})]
        c = [x["cpu_s"] for x in rows if x.get("cpu_s") is not None]
        kern[kname] = {"cpu_s": dist(c), "rss_kib": dist([x.get("rss_kib") for x in rows]),
                       "nonzero_exit": sum(1 for x in rows if x.get("exit") != 0),
                       "over_30s": sum(1 for x in c if x > 30),
                       "over_17_6s": sum(1 for x in c if x > 30 / 1.7),
                       "over_10s": sum(1 for x in c if x > 10)}
    worst = sorted(ok, key=lambda r: -max((v.get("cpu_s") or 0) for v in r["kernels"].values()))[:10]
    for kname, k in kern.items():
        n = k["cpu_s"]["n"]
        if n:
            k["share_over_30s"] = wilson(k["over_30s"], n)
            k["share_over_17_6s"] = wilson(k["over_17_6s"], n)
    both = [max(r["kernels"][x]["cpu_s"] or 0 for x in KERNELS) for r in ok
            if all(x in r.get("kernels", {}) for x in KERNELS)]
    res["pairs_with_a_counted_kernel_over"] = {
        "n": len(both), "30s": sum(1 for c in both if c > 30),
        "17_6s": sum(1 for c in both if c > 30 / 1.7),
        "share_30s": wilson(sum(1 for c in both if c > 30), len(both)),
        "share_17_6s": wilson(sum(1 for c in both if c > 30 / 1.7), len(both))}
    res["kernels_runc_all_pairs"] = kern
    res["kernels_slowest"] = [{"proof": r["proof"], **{k: v.get("cpu_s") for k, v in r["kernels"].items()},
                               "declarations": r["delta"].get("declarations")} for r in worst]
    rs = {}
    for row in runsc:
        by = {}
        for x in row["runs"]:
            k = (x["runtime"], x["kernel"], x["module"])
            # Of the repetitions, the one with the least CPU: the sandbox at its steadiest.
            if x.get("exit") == 0 and (k not in by or (x.get("cpu_s") or 1e9) < (by[k].get("cpu_s") or 1e9)):
                by[k] = x
        for runtime in ("runsc", "runc"):
            for kname in KERNELS:
                full, ctl = by.get((runtime, kname, "QedSubmission")), by.get((runtime, kname, "QedImportOnly"))
                if not full or not ctl or full.get("exit") != 0:
                    continue
                d = rs.setdefault(f"{runtime} {kname}", {"cpu_s": [], "import_cpu_s": [], "check_cpu_s": [],
                                                         "wall_s": [], "memory_peak_kib": [],
                                                         "rss_kib": [], "memory_anon_kib": []})
                d["cpu_s"].append(full.get("cpu_s"))
                d["import_cpu_s"].append(ctl.get("cpu_s"))
                d["check_cpu_s"].append(round((full.get("cpu_s") or 0) - (ctl.get("cpu_s") or 0), 3))
                d["wall_s"].append(full.get("wall_s"))
                d["memory_peak_kib"].append(full.get("memory_peak_kib"))
                d["rss_kib"].append(full.get("rss_kib"))
                d["memory_anon_kib"].append(full.get("memory_anon_kib"))
    res["kernels_sandboxed_subset"] = {"pairs": len(runsc),
                                       **{k: {kk: dist(vv) for kk, vv in v.items()} for k, v in rs.items()}}
    if args.lost_log and Path(args.lost_log).exists():
        res["with_run_50543049871"] = with_lost_log(Path(args.lost_log), ok)
    (out / "results.json").write_text(json.dumps(res, indent=1))
    print(json.dumps(res, indent=1))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("discover", "cohort", "prs", "graph", "pairs", "worker", "runsc", "summary"):
        p = sub.add_parser(name)
        p.add_argument("--out", required=True)
        p.add_argument("--commit")
        p.add_argument("--work")
        p.add_argument("--data")
        p.add_argument("--verify")
        p.add_argument("--env-dir")
        p.add_argument("--sample", type=int, default=1100)
        p.add_argument("--count", type=int, default=300)
        p.add_argument("--shard", type=int, default=0)
        p.add_argument("--shards", type=int, default=1)
        p.add_argument("--want", type=int, default=250)
        p.add_argument("--parallel", type=int, default=4)
        p.add_argument("--pairs", type=int, default=10)
        p.add_argument("--chunk")
        p.add_argument("--k", type=int, default=0)
        p.add_argument("--minutes", type=float, default=40)
        p.add_argument("--start", type=int, default=0)
        p.add_argument("--also", default="")
        p.add_argument("--lost-log")
        p.add_argument("--deadline", type=float, default=0)
        p.add_argument("--reps", type=int, default=1)
    args = ap.parse_args()
    {"discover": discover, "cohort": cohort, "prs": prs, "graph": graph, "pairs": pairs,
     "worker": worker, "runsc": runsc_kernels, "summary": summary}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
