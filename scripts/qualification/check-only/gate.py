#!/usr/bin/env python3
"""ADR 0056's Qualification gate (Work 10): the corpus and the cohort through the check-only path.

docs/qualification/check-only.md says how to run it and what counts as a pass. In short:

  gate.py classes   [--mode local|api]          which classes and cases can run, and what each waits for
  gate.py cohort    --oma DIR --baseline FILE   draw the cohort's pairs, in a fixed order
  gate.py baseline  --batch ID...               the compile path's attested verdicts, from the batch API
  gate.py prepare   --cohort FILE --image I --env-dir D --out DIR
                                                the pairs' delta exports, as a client would make them
  gate.py run       --mode local|api ...        run the corpus and the cohort and write results.jsonl
  gate.py report    --results DIR...            judge the results and write report.json and report.md

Local mode runs the step commands of local-steps.json, one-shot, as the batch path does (ADR 0056,
decision 12). API mode uses only the public API of a deployed environment, with an account token
from QED_GATE_TOKEN, and never has more checks in flight than --in-flight.

The gate never turns anything on. Its report says whether the gate and both bars of decision 10
passed; only then may QED_EXPORT_CHECKS name the environment.
"""
import argparse
import hashlib
import json
import os
import re
import statistics
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import corpus  # noqa: E402

LOCAL_STEPS = HERE / "local-steps.json"
ENVIRONMENT = "v4.33.1-fc-9097e2f9"
# Decision 10's bars, measured in production on cpx52 for the cohort pairs in the lane.
BAR_P50_COUNTED_MS = 970
BAR_CPU_PER_CHECK_MS = 8000
BAR_HARDWARE = "cpx52"
# Decision 10's model adds 0.3 s of CPU for each pod a check uses.
POD_CPU_MS = 300
COHORT_PAIRS = 1000
OUTCOMES = ("pass", "fail", "refused", "fault")
# The error codes ADR 0056 names. A case may expect only these.
ADR_CODES = ("export_checks_off", "in_flight_cap", "kernel_time_limit", "environment_defect",
             "entry_not_counted")
# What a case needs from a deployment that API mode cannot have from one account's token.
API_ONLY_LOCAL = {"plant", "successor", "defects", "budget", "cap", "memory-fault", "request",
                  "roundtrip"}


def log(*a):
    print(*a, file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------------------------
# Capabilities: what the pipeline can run now


def load_steps(path=LOCAL_STEPS):
    return json.loads(Path(path).read_text())


def ready_needs(mode, steps, env=os.environ):
    """{need: (ready, why not)} for a mode."""
    out = {}
    for need, cap in steps["capabilities"].items():
        if mode == "local":
            ok = bool(cap.get("ready"))
            why = "" if ok else "waits for " + ", ".join(cap.get("waits_for", ["its work step"]))
        else:
            ok, why = True, ""
            if need in API_ONLY_LOCAL:
                ok, why = False, "needs the test harness of local mode"
            elif need == "accounts" and not env.get("QED_GATE_TOKEN_OTHER"):
                ok, why = False, "needs a second account's token in QED_GATE_TOKEN_OTHER"
            elif need == "public" and env.get("QED_GATE_ALLOW_PUBLIC") != "1":
                ok, why = False, "makes a public listing; set QED_GATE_ALLOW_PUBLIC=1 to allow it"
            elif not cap.get("deployed", True):
                ok, why = False, "waits for " + ", ".join(cap.get("waits_for", []))
        out[need] = (ok, why)
    return out


def command_of(case):
    if case.get("kernel_request"):
        return "kernel_request"
    if case.get("fuzz"):
        return "roundtrip"
    e = case.get("export", {})
    if "world" in e or "world" in case or "load" in case or "source" in case:
        return "world"
    return "check"


def plan(cases, index, mode, steps, env=os.environ):
    """{case id: None if runnable, else the list of reasons it is not}."""
    needs = ready_needs(mode, steps, env)
    by_id = {c["id"]: c for c in cases}
    memo = {}

    def why(cid, stack=()):
        if cid in memo:
            return memo[cid]
        c = by_id.get(cid)
        if c is None:
            return [f"no case {cid}"]
        out = []
        if mode not in c.get("modes", ["local", "api"]):
            out.append(f"runs in {', '.join(c['modes'])} mode only")
        if c.get("applies"):
            out.append(f"applies {c['applies']}")
        for n in c.get("needs", []):
            ok, w = needs.get(n, (False, f"unknown need {n}"))
            if not ok:
                out.append(f"{n}: {w}")
        if mode == "local":
            cmd = command_of(c)
            if not steps["commands"].get(cmd, {}).get("argv"):
                w = steps["commands"].get(cmd, {}).get("waits_for", [])
                out.append(f"local command {cmd}: " + ("waits for " + ", ".join(w) if w else "not set"))
        e = c.get("export", {})
        src = by_id.get(e["same_as"], {}).get("id") if "same_as" in e else cid
        rec = index.get("cases", {}).get(src or "", {})
        if "none" not in e and "world" not in e and rec.get("status") != "made":
            out.append(f"export: {rec.get('status', 'not in the corpus index')}")
        for s in c.get("setup", []):
            if s in stack:
                out.append(f"setup loop at {s}")
            elif why(s, stack + (cid,)):
                out.append(f"setup {s} cannot run")
        memo[cid] = out
        return out

    return {c["id"]: (why(c["id"]) or None) for c in cases}


def cmd_classes(args):
    cases = corpus.load_cases()
    index = load_index(args.corpus)
    steps = load_steps(args.steps)
    p = plan(cases, index, args.mode, steps)
    rows = []
    for cls in corpus.load_classes():
        mine = [c for c in cases if c["class"] == cls["id"]]
        runnable = [c["id"] for c in mine if p[c["id"]] is None]
        rows.append({"class": cls["id"], "title": cls["title"], "steps": cls["steps"],
                     "cases": len(mine), "runnable": len(runnable),
                     "not_runnable": {c["id"]: p[c["id"]] for c in mine if p[c["id"]]}})
    out = {"mode": args.mode, "classes": rows}
    if args.json:
        print(json.dumps(out, indent=1))
        return 0
    print(f"{'class':<24} {'steps':<10} {'cases':>5} {'runnable':>8}  waits for")
    for r in rows:
        mine = [c for c in cases if c["class"] == r["class"] and p[c["id"]]]
        waits = sorted({x for c in mine for w in waits_of(c, args.mode, steps)
                        for x in short(w).split(" and ")})
        exports = sum(1 for c in mine if any(x.startswith("export:") for x in p[c["id"]]))
        if exports:
            waits.append(f"{exports} exports not made")
        steps_s = ",".join(map(str, r["steps"])) or "-"
        print(f"{r['class']:<24} {steps_s:<10} {r['cases']:>5} {r['runnable']:>8}  {', '.join(waits)}")
    return 0


def short(w):
    return w.split(" (")[0]


def waits_of(case, mode, steps):
    """The work a case waits for, as local-steps.json names it."""
    out = []
    needs = ready_needs(mode, steps)
    for n in case.get("needs", []):
        if not needs.get(n, (False, ""))[0]:
            out += steps["capabilities"].get(n, {}).get("waits_for", [n])
    if mode == "local":
        cmd = steps["commands"].get(command_of(case), {})
        if not cmd.get("argv"):
            out += cmd.get("waits_for", [])
    return out


def load_index(path):
    p = Path(path) / "index.json" if path else None
    if p and p.exists():
        return json.loads(p.read_text())
    return {"cases": {}}


# ---------------------------------------------------------------------------------------------
# The cohort and the compile path's verdicts


def draw(pairs, baseline, n, salt):
    """The first `n` pairs with a pass or fail verdict on the compile path, in the order of the
    SHA-256 of `salt`, a newline and the pair's proof path. Faults on the compile path have no
    verdict to compare with and are skipped, and counted."""
    order = sorted(pairs, key=lambda p: hashlib.sha256(f"{salt}\n{p['proof']}".encode()).hexdigest())
    out, skipped = [], {"no_baseline": 0, "fault": 0}
    for p in order:
        b = baseline.get(p["proof"])
        if b is None:
            skipped["no_baseline"] += 1
            continue
        if b["verdict"] not in ("pass", "fail"):
            skipped["fault"] += 1
            continue
        out.append({**p, "baseline": b})
        if len(out) == n:
            break
    return out, skipped


def read_baseline(path):
    out = {}
    for line in Path(path).read_text().splitlines():
        if line.strip():
            r = json.loads(line)
            out[r["proof"]] = r
    return out


def cmd_cohort(args):
    """Draw the gate's pairs from Left to Solve's repository at the cohort's commit (as Work 1's
    bench reads it: scripts/bench/check-only/bench.py on bench/check-only-work1)."""
    repo = Path(args.oma)
    head = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True,
                          text=True, check=True).stdout.strip()
    if args.commit and head != args.commit:
        raise SystemExit(f"{repo} is at {head}, not {args.commit}")
    files = subprocess.run(["git", "-C", str(repo), "ls-files", "proofs", "statements", "reductions"],
                           capture_output=True, text=True, check=True).stdout.split("\n")
    files = [f for f in files if f.endswith(".lean")]
    index = {}
    for f in files:
        for lib, (d, pre) in OMA_LIBS.items():
            if f.startswith(d + "/"):
                k = f"{lib}.{pre}" + re.sub(r"[^A-Za-z0-9]", "_", os.path.basename(f)[:-5])
                index[k] = None if k in index else f
    texts = {}
    imports_of = {}
    for k, f in index.items():
        if f:
            texts[k] = (repo / f).read_text(errors="replace")
            imports_of[k] = lean_header_imports(texts[k])
    pairs = []
    for f in sorted(x for x in files if x.startswith("proofs/")):
        text = (repo / f).read_text(errors="replace")
        m = re.search(r"(?:theorem|lemma)\s+OMA\.(solution|disproof)\b", text)
        if not m:
            continue
        mods = lean_header_imports(text)
        oma = [x for x in mods if x.split(".")[0] in OMA_LIBS]
        order, ok = [], True
        for x in oma:
            sub = oma_closure(x, imports_of)
            if sub is None:
                ok = False
                break
            order += [y for y in sub if y not in order]
        if ok:
            pairs.append({"proof": f, "kind": m.group(1), "challenge": order})
    baseline = read_baseline(args.baseline)
    drawn, skipped = draw(pairs, baseline, args.pairs, args.salt)
    mods = sorted({m for p in drawn for m in p["challenge"]})
    out = {"schema": "qed.check-only-cohort/v1", "commit": head, "salt": args.salt,
           "environment": args.environment, "asked": args.pairs, "drawn": len(drawn),
           "skipped": skipped, "pairs": drawn,
           "modules": {m: {"path": index[m]} for m in mods}}
    Path(args.out).write_text(json.dumps(out, indent=1) + "\n")
    log(f"cohort: {len(drawn)} pairs drawn of {len(pairs)}, {len(mods)} challenge modules; "
        f"skipped {skipped}")
    return 0 if len(drawn) == args.pairs else 1


OMA_LIBS = {"OMAStatements": ("statements", "S_"), "OMAReductions": ("reductions", "R_")}


def lean_header_imports(text):
    mods = []
    in_block = False
    for line in text.split("\n"):
        s = line.strip()
        if in_block:
            in_block = "-/" not in s
            continue
        if s.startswith("/-"):
            in_block = "-/" not in s[2:]
            continue
        if s == "" or s.startswith("--") or s in ("module", "prelude"):
            continue
        m = re.match(r"^(?:public\s+)?(?:meta\s+)?import\s+(.*)$", s)
        if not m:
            break
        mods += [x for x in m.group(1).split() if x != "all"]
    return mods


def oma_closure(m, imports_of, stack=()):
    if m not in imports_of or m in stack:
        return None
    order = []
    for d in imports_of[m]:
        if d.split(".")[0] in OMA_LIBS:
            sub = oma_closure(d, imports_of, stack + (m,))
            if sub is None:
                return None
            order += [x for x in sub if x not in order]
    return order + [m]


def jcs(o):
    """RFC 8785 canonical JSON, as QED hashes an attestation."""
    if o is None:
        return "null"
    if o is True:
        return "true"
    if o is False:
        return "false"
    if isinstance(o, int):
        return str(o)
    if isinstance(o, float):
        return es6_number(o)
    if isinstance(o, str):
        return json.dumps(o, ensure_ascii=False)
    if isinstance(o, list):
        return "[" + ",".join(jcs(x) for x in o) + "]"
    keys = sorted(o, key=lambda k: k.encode("utf-16-be"))
    return "{" + ",".join(json.dumps(k, ensure_ascii=False) + ":" + jcs(o[k]) for k in keys) + "}"


def es6_number(x):
    if x != x or x in (float("inf"), float("-inf")):
        raise ValueError("JSON has no NaN or infinity")
    if x == 0:
        return "0"
    sign = "-" if x < 0 else ""
    d = Decimal(repr(abs(x)))
    t = d.normalize().as_tuple()
    digits = "".join(map(str, t.digits))
    n = len(digits) + t.exponent  # the decimal point's position
    k = len(digits)
    if k <= n <= 21:
        return sign + digits + "0" * (n - k)
    if 0 < n <= 21:
        return sign + digits[:n] + "." + digits[n:]
    if -6 < n <= 0:
        return sign + "0." + "0" * (-n) + digits
    e = n - 1
    mant = digits[0] + ("." + digits[1:] if k > 1 else "")
    return f"{sign}{mant}e{'+' if e > 0 else '-'}{abs(e)}"


def attestation_digest(att):
    body = {k: v for k, v in att.items() if k != "attestation_sha256"}
    return hashlib.sha256(jcs(body).encode()).hexdigest()


def cmd_baseline(args):
    """The compile path's attested verdicts for the cohort's environment, from the batch API.
    Each item's sealed attestation is read, and its digest computed again; an item whose digest
    does not match is left out and counted."""
    token = os.environ.get("QED_VERIFICATION_TOKEN", "")
    if not token.startswith("qedv_"):
        raise SystemExit("QED_VERIFICATION_TOKEN must hold a qedv_ credential")
    api = Api(args.api, token, in_flight=1)
    keymap = json.loads(Path(args.key_map).read_text()) if args.key_map else {}
    out, counts = [], {"items": 0, "other_environment": 0, "no_verdict": 0, "digest_mismatch": 0,
                       "no_path": 0, "kept": 0}
    for batch in args.batch:
        status = api.get(f"/api/v1/verification-batches/{batch}")
        for it in status.get("items", []):
            counts["items"] += 1
            if it.get("environment") != args.environment:
                counts["other_environment"] += 1
                continue
            if not it.get("verdict") or not it.get("verification_id"):
                counts["no_verdict"] += 1
                continue
            proof = keymap.get(it.get("key")) or (it.get("origin") or {}).get("path")
            if not proof:
                counts["no_path"] += 1
                continue
            ev = api.get(f"/api/v1/verification-batches/{batch}/items/{it['id']}/verification"
                         f"?verification_id={it['verification_id']}")
            att = ev.get("attestation") or {}
            if attestation_digest(att) != ev.get("attestation_sha256"):
                counts["digest_mismatch"] += 1
                continue
            claim = att.get("claim") or {}
            out.append({"proof": proof, "verdict": claim.get("result", it["verdict"]),
                        "reason": claim.get("reason"), "target": claim.get("target"),
                        "polarity": claim.get("polarity"), "batch": batch, "item": it["id"],
                        "verification_id": it["verification_id"],
                        "attestation_sha256": ev["attestation_sha256"],
                        "environment": it["environment"]})
            counts["kept"] += 1
    Path(args.out).write_text("".join(json.dumps(r, sort_keys=True) + "\n" for r in out))
    log(f"baseline: {json.dumps(counts)}")
    return 0


# ---------------------------------------------------------------------------------------------
# Preparing the pairs' exports, as Left to Solve's CI would make them


def cmd_prepare(args):
    """Compile each drawn pair's challenge modules and solution against the library image, as a
    client does, and write each module's delta export. Shard i of n takes every n-th pair."""
    co = json.loads(Path(args.cohort).read_text())
    repo = Path(args.oma)
    out = corpus.writable(Path(args.out))
    tc = corpus.Toolchain(args.image, Path(args.work), args.env_dir)
    use_delta = tc.has_delta()
    shard, of = (int(x) for x in args.shard.split("/"))
    pairs = [p for k, p in enumerate(co["pairs"]) if k % of == shard]
    made = {"schema": "qed.check-only-prepared/v1", "made_by": "qed-export --delta" if use_delta
            else "cut from qed-export's closure export", "pairs": {}, "modules": {}}

    def one(p):
        sources = {m: (repo / co["modules"][m]["path"]).read_text() for m in p["challenge"]}
        sources["QedSubmission"] = (repo / p["proof"]).read_text()
        root = "p-" + hashlib.sha256(p["proof"].encode()).hexdigest()[:16]
        res = corpus.compile_unit(tc, unit=p["proof"], sources=sources, root=root,
                                  use_delta=use_delta)
        rec = {"modules": {}}
        for mod, (d, raw, err, why) in res.items():
            if err:
                rec["modules"][mod] = {"error": err, "why": why}
                continue
            text = raw if raw is not None else d.text()
            name = hashlib.sha256(text.encode()).hexdigest()
            (out / f"{name}.ndjson").write_text(text)
            rec["modules"][mod] = {"file": f"{name}.ndjson", "sha256": name, "bytes": len(text)}
        return p["proof"], rec

    with ThreadPoolExecutor(args.jobs) as pool:
        for proof, rec in pool.map(one, pairs):
            made["pairs"][proof] = rec
    Path(out / f"prepared-{shard}.json").write_text(json.dumps(made, indent=1) + "\n")
    bad = sum(1 for r in made["pairs"].values() if any("error" in m for m in r["modules"].values()))
    log(f"prepare: {len(pairs)} pairs, {bad} with a module that did not compile or export")
    return 0


# ---------------------------------------------------------------------------------------------
# Running checks


class LocalBackend:
    """One-shot step commands (local-steps.json): each reads one JSON request on standard input
    and writes one JSON result on standard output."""

    def __init__(self, steps, timeout):
        self.steps, self.timeout = steps, timeout

    def run(self, command, request):
        argv = self.steps["commands"][command]["argv"]
        t0 = time.monotonic()
        try:
            p = subprocess.run(argv, input=json.dumps(request).encode(), capture_output=True,
                               timeout=self.timeout)
        except subprocess.TimeoutExpired:
            return {"outcome": None, "error": f"no result in {self.timeout} s"}
        wall = int((time.monotonic() - t0) * 1000)
        try:
            res = json.loads(p.stdout.decode())
        except ValueError:
            return {"outcome": None, "error": f"exit {p.returncode}, no JSON result: "
                    + p.stderr.decode(errors="replace")[-600:]}
        res.setdefault("timing", {}).setdefault("wall_ms", wall)
        return res


class Api:
    """The public API, with an account token, never more than `in_flight` checks at once, and
    every 429 waited out as its Retry-After says."""

    def __init__(self, base, token, in_flight=4, poll_ms=250, deadline_s=1800):
        self.base, self.token = base.rstrip("/"), token
        self.slots = threading.BoundedSemaphore(in_flight)
        self.poll_ms, self.deadline_s = poll_ms, deadline_s

    def request(self, method, path, body=None, accept="application/json"):
        """(status, JSON body, headers). A 429 is waited out as its Retry-After says, and a
        connection error is tried again three times, all within the deadline; a body that is not
        JSON raises ValueError, which the caller records as that check's error."""
        url = path if path.startswith("http") else self.base + path
        data = json.dumps(body).encode() if body is not None else None
        end = time.monotonic() + self.deadline_s
        tries = 0
        while True:
            req = urllib.request.Request(url, data=data, method=method, headers={
                "Authorization": f"Bearer {self.token}", "Accept": accept,
                "Content-Type": "application/json", "User-Agent": "qed-check-only-gate"})
            try:
                with urllib.request.urlopen(req, timeout=120) as r:
                    return r.status, json.loads(r.read() or b"{}"), dict(r.headers)
            except urllib.error.HTTPError as e:
                if e.code == 429:
                    wait = retry_after(e.headers.get("Retry-After"))
                    if time.monotonic() + wait > end:
                        raise TimeoutError(f"{method} {path}: still rate limited at the deadline")
                    log(f"429 on {path}: waiting {wait:.0f} s")
                    time.sleep(wait)
                    continue
                try:
                    return e.code, json.loads(e.read() or b"{}"), dict(e.headers)
                except ValueError:
                    return e.code, {}, dict(e.headers)
            except (urllib.error.URLError, OSError) as e:
                tries += 1
                if tries > 3 or time.monotonic() + 5 * tries > end:
                    raise
                log(f"{method} {path}: {e}; trying again")
                time.sleep(5 * tries)

    def get(self, path):
        code, body, _ = self.request("GET", path)
        if code != 200:
            raise RuntimeError(f"GET {path}: {code} {body.get('error', {}).get('code')}")
        return body

    def serves_exports(self):
        """Whether the deployment's OpenAPI document has the export kind on the draft endpoint."""
        code, doc, _ = self.request("GET", "/api/openapi.json")
        if code != 200:
            return False, f"GET /api/openapi.json answered {code}"
        text = json.dumps(doc)
        if '"export"' not in text:
            return False, "the deployment's OpenAPI document has no export kind (feat/check-intake)"
        return True, ""

    def follow(self, status_url, events_url, t0):
        """Wait for the counted result and then the end of the run. Returns (status, counted_ms,
        sealed_ms, how the counted time was seen)."""
        counted_ms, how, last = None, "poll", {}
        if events_url:
            counted_ms = self.events(events_url, t0)
            how = "events" if counted_ms is not None else "poll"
        end = time.monotonic() + self.deadline_s
        while time.monotonic() < end:
            code, last, _ = self.request("GET", status_url)
            now = int((time.monotonic() - t0) * 1000)
            if counted_ms is None and counted_of(last) is not None:
                counted_ms = now
            if ended(last):
                return last, counted_ms, now, how
            time.sleep(self.poll_ms / 1000)
        return last, counted_ms, None, how

    def events(self, url, t0):
        req = urllib.request.Request(self.base + url if url.startswith("/") else url, headers={
            "Authorization": f"Bearer {self.token}", "Accept": "text/event-stream",
            "User-Agent": "qed-check-only-gate"})
        try:
            with urllib.request.urlopen(req, timeout=self.deadline_s) as r:
                data = []
                for raw in r:
                    line = raw.decode(errors="replace").rstrip("\n")
                    if line.startswith("data:"):
                        data.append(line[5:].strip())
                    elif line == "" and data:
                        try:
                            ev = json.loads("\n".join(data))
                        except ValueError:
                            ev = {}
                        data = []
                        if counted_of(ev) is not None or ev.get("result") in OUTCOMES:
                            return int((time.monotonic() - t0) * 1000)
        except (urllib.error.URLError, OSError):
            return None
        return None


def retry_after(value):
    """Seconds to wait from a Retry-After header: a number of seconds or an HTTP date."""
    if not value:
        return 5.0
    try:
        return max(0.0, float(value))
    except ValueError:
        pass
    try:
        from email.utils import parsedate_to_datetime
        when = parsedate_to_datetime(value)
        return max(0.0, when.timestamp() - time.time())
    except (TypeError, ValueError):
        return 5.0


def safe_run(backend, command, request):
    """One check's result. An exception in it is that check's error, never the whole run's."""
    try:
        return backend.run(command, request)
    except Exception as err:  # noqa: BLE001 the run records it and goes on
        return {"outcome": None, "error": f"{type(err).__name__}: {err}"[:600]}


def counted_of(status):
    v = status.get("counted_result")
    if v is None:
        v = (status.get("verification") or {}).get("counted_result")
    return v


def ended(status):
    r = status.get("result") or (status.get("verification") or {}).get("result")
    return r in OUTCOMES or status.get("state") in ("done", "ended", "refused")


class ApiBackend:
    """Checks through the public API. The request body's field names are those ADR 0056 gives
    (decision 1: export, source, module name, environment and target; decision 6: imports,
    namespace, visibility, statements; decision 4: kernel_time), until feat/check-intake fixes
    them; `body()` is the one place to change."""

    def __init__(self, api, project, environment):
        self.api, self.project, self.environment = api, project, environment

    def body(self, request):
        s = request["submit"]
        b = {"kind": "export", "export": Path(request["export"]).read_text(),
             "module": s.get("module"), "environment": s.get("environment") or self.environment}
        for k in ("imports", "target", "expected", "statements", "namespace", "visibility",
                  "kernel_time", "fresh", "source"):
            if s.get(k) is not None:
                b[k] = s[k]
        return b

    def run(self, command, request):
        if command != "check":
            return {"outcome": None, "error": f"API mode has no {command}"}
        with self.api.slots:
            t0 = time.monotonic()
            if request.get("path") == "batch":
                return self.batch(request, t0)
            code, body, headers = self.api.request(
                "POST", f"/api/v1/native/projects/{self.project}/drafts", self.body(request))
            if code >= 400:
                err = body.get("error", {})
                return {"outcome": "refused", "code": err.get("code"), "message": err.get("message"),
                        "http": code, "timing": {"answer_ms": int((time.monotonic() - t0) * 1000)}}
            status, counted_ms, sealed_ms, how = self.api.follow(
                body.get("status_url"), body.get("events_url"), t0)
            return result_of_status(status, counted_ms, sealed_ms, how)

    def batch(self, request, t0):
        token = os.environ.get("QED_GATE_VERIFICATION_TOKEN", "")
        if not token:
            return {"outcome": None, "error": "the batch path needs QED_GATE_VERIFICATION_TOKEN"}
        api = Api(self.api.base, token, in_flight=1, poll_ms=2000)
        body = self.body(request)
        env = body.pop("environment")
        item = {"key": hashlib.sha256(request["case"].encode()).hexdigest()[:32],
                "environment": env, "input": body}
        rid = hashlib.sha256(json.dumps(item, sort_keys=True).encode()).hexdigest()
        rid = f"{rid[:8]}-{rid[8:12]}-4{rid[13:16]}-8{rid[17:20]}-{rid[20:32]}"
        code, body, _ = api.request("POST", "/api/v1/verification-batches",
                                    {"schema": "qed.verification-batch/v1", "request_id": rid,
                                     "items": [item]})
        if code >= 400:
            err = body.get("error", {})
            return {"outcome": "refused", "code": err.get("code"), "message": err.get("message")}
        end = time.monotonic() + self.api.deadline_s
        while time.monotonic() < end:
            st = api.get(f"/api/v1/verification-batches/{body['id']}")
            it = (st.get("items") or [{}])[0]
            if it.get("verdict"):
                return {"outcome": it["verdict"], "code": it.get("reason"),
                        "verification_id": it.get("verification_id"),
                        "timing": {"sealed_ms": int((time.monotonic() - t0) * 1000)}}
            time.sleep(2)
        return {"outcome": None, "error": "the batch item did not end in time"}


def result_of_status(status, counted_ms, sealed_ms, how):
    v = status.get("verification") or {}
    att = v.get("attestation") or status.get("attestation") or {}
    steps = att.get("steps") or []
    res = {"outcome": status.get("result") or v.get("result"),
           "code": (status.get("error") or {}).get("code") or v.get("code"),
           "message": v.get("reason"), "run_id": status.get("run_id"),
           "attestation_sha256": v.get("attestation_sha256"),
           "registry_module": status.get("registry_module") or v.get("registry_module"),
           "timing": {"counted_ms": counted_ms, "sealed_ms": sealed_ms, "counted_seen_by": how}}
    claim = att.get("claim") or {}
    for k in ("polarity", "theorem", "target"):
        v = status.get(k) if status.get(k) is not None else v_or(v, k, claim.get(k))
        if v is not None:
            res[k] = v
    if steps:
        res["kernels"] = [{"name": s.get("name"), "exit": s.get("exit_code"),
                           "cpu_ms": s.get("cpu_ms"), "counts": s.get("counts", True),
                           "sandbox": s.get("sandbox")} for s in steps if s.get("kind") == "kernel"]
        res["cpu"] = cpu_of_steps(steps)
    for k in ("names", "left_out", "copies", "printed", "own_definitions", "reused_entries",
              "kernels_ran", "cache_hit", "export_sha256", "canonical_sha256", "slot"):
        if k in status:
            res[k] = status[k]
        elif k in v:
            res[k] = v[k]
    return res


def v_or(v, k, default):
    return v.get(k) if v.get(k) is not None else default


def cpu_of_steps(steps):
    """CPU per check in decision 10's sense: the counted kernels and the reader and analysis, as
    the attestation records them, plus 0.3 s for each pod they used. Advisory kernels are reported
    apart and are not in the bar."""
    counted, advisory, pods = 0, 0, 0
    have = True
    for s in steps:
        c = s.get("cpu_ms")
        is_kernel = s.get("kind") == "kernel"
        if is_kernel and s.get("counts") is False:
            advisory += c or 0
            continue
        if is_kernel or s.get("kind") in ("analyze", "reader", "read"):
            if c is None:
                have = False
            counted += c or 0
            if str(s.get("sandbox", "")).startswith("pod"):
                pods += 1
    return {"check_ms": counted + POD_CPU_MS * pods if have else None, "steps_ms": counted,
            "pods": pods, "advisory_ms": advisory}


# ---------------------------------------------------------------------------------------------
# The run


def resolve(value, results, found):
    """A case's reference to another case's result: `@case` is that case's registry module,
    `@case#Name` an entry of it, `@case#by-name` its name in its namespace."""
    if isinstance(value, dict):
        if set(value) == {"found"}:
            return found.get(value["found"])
        return {k: resolve(v, results, found) for k, v in value.items()}
    if isinstance(value, list):
        return [resolve(v, results, found) for v in value]
    if isinstance(value, str) and value.startswith("@") and value not in ("@gate", "@off", "@planted"):
        cid, _, rest = value[1:].partition("#")
        r = results.get(cid) or {}
        mod = r.get("registry_module")
        if mod is None:
            raise LookupError(f"{cid} has no registry module in its result")
        if rest == "by-name":
            return {"namespace": r.get("namespace"), "module": r.get("module_name")}
        if rest:
            return {"registry_module": mod, "name": rest}
        return mod
    return value


def header_imports(path):
    """The modules a delta export's header imports, dotted; None if it has no such header."""
    try:
        with open(path, "rb") as f:
            head = json.loads(f.readline())
    except (OSError, ValueError):
        return None
    q = (head.get("meta") or {}).get("qed") if isinstance(head, dict) else None
    if not isinstance(q, dict):
        return None
    return {".".join(map(str, m)) for m in q.get("imports", [])}


def order_cases(cases):
    by_id = {c["id"]: c for c in cases}
    seen, out = set(), []

    def visit(c):
        if c["id"] in seen:
            return
        seen.add(c["id"])
        for s in c.get("setup", []):
            if s in by_id:
                visit(by_id[s])
        same = c.get("export", {}).get("same_as")
        if same in by_id and by_id[same]["role"] == "setup":
            visit(by_id[same])
        out.append(c)

    for c in cases:
        visit(c)
    return out


def run_corpus(backend, cases, index, corpus_dir, mode, steps, args, write):
    p = plan(cases, index, mode, steps)
    results, found = {}, index.get("found", {})
    for c in order_cases(cases):
        if p[c["id"]]:
            write({"kind": "corpus", "case": c["id"], "class": c["class"], "role": c["role"],
                   "ran": False, "why_not": p[c["id"]]})
            continue
        e = c.get("export", {})
        src = e.get("same_as", c["id"])
        rec = index["cases"].get(src, {})
        try:
            submit = resolve(c.get("submit", {}), results, found)
        except LookupError as err:
            write({"kind": "corpus", "case": c["id"], "class": c["class"], "role": c["role"],
                   "ran": False, "why_not": [str(err)]})
            continue
        if submit.get("environment") == "@off":
            submit["environment"] = args.off_environment
        elif submit.get("environment") in (None, "@gate"):
            submit["environment"] = args.environment
        submit.setdefault("module", ".".join(map(str, corpus.parse_name(
            e.get("lean") or e.get("module") or "QedGate.Case"))))
        export = Path(corpus_dir) / rec["file"] if rec.get("file") else None
        if export and isinstance(submit.get("imports"), dict):
            # Send an import only for a module the export's header imports, as a client would.
            header = header_imports(export)
            if header is not None:
                submit["imports"] = {m: v for m, v in submit["imports"].items() if m in header}
        if mode == "api":
            submit.setdefault("namespace", f"{args.namespace}")
            submit.setdefault("visibility", "private")
            submit.setdefault("fresh", True)
        request = {"schema": "qed.gate-check-request/v1", "case": c["id"],
                   "export": str(Path(corpus_dir) / rec["file"]) if rec.get("file") else None,
                   "submit": submit, "path": c.get("path", "lane"),
                   "account": c.get("account", "a"),
                   "kernel_request": c.get("kernel_request"), "fuzz": c.get("fuzz"),
                   "world": c.get("world") or e.get("world"), "load": c.get("load"),
                   "source": c.get("source"), "expect": c["expect"]}
        if request["kernel_request"]:
            request["kernel_request"] = {
                **request["kernel_request"],
                "registry_module_exports": [str(Path(corpus_dir) / index["cases"][m]["file"])
                                            for m in request["kernel_request"].get("registry_modules", [])
                                            if index["cases"].get(m, {}).get("file")]}
        res = safe_run(backend, command_of(c), request)
        results[c["id"]] = res
        write({"kind": "corpus", "case": c["id"], "class": c["class"], "role": c["role"],
               "ran": True, "path": request["path"], "result": res})
    return results


def run_cohort(backend, prepared, cohort, prepared_dir, args, write):
    """Each drawn pair: its challenge modules (each once, as registry modules with their statement
    entries), then its solution, in the lane and on the batch path."""
    registry, locks = {}, {}
    lock = threading.Lock()

    def module(mod, file):
        with lock:
            mine = locks.setdefault(mod, threading.Lock())
        with mine:
            if mod in registry:
                return registry[mod]
            req = {"schema": "qed.gate-check-request/v1", "case": f"cohort-module/{mod}",
                   "export": str(Path(prepared_dir) / file), "path": "lane",
                   "submit": {"module": mod, "environment": args.environment, "statements": "all",
                              "namespace": args.namespace, "visibility": "private"}}
            res = safe_run(backend, "check", req)
            registry[mod] = res
        write({"kind": "cohort-module", "module": mod, "result": res})
        return res

    def one(pair, path):
        rec = prepared["pairs"].get(pair["proof"])
        if not rec:
            return {"kind": "cohort", "proof": pair["proof"], "path": path, "ran": False,
                    "why_not": ["not prepared"], "baseline": pair["baseline"]}
        bad = {m: v["error"] for m, v in rec["modules"].items() if "error" in v}
        if bad:
            return {"kind": "cohort", "proof": pair["proof"], "path": path, "ran": True,
                    "result": {"outcome": None, "error": "the client's build failed: "
                               + json.dumps(bad)[:600]}, "baseline": pair["baseline"]}
        imports = {}
        for m in pair["challenge"]:
            r = module(m, rec["modules"][m]["file"])
            if r.get("outcome") != "pass" or not r.get("registry_module"):
                return {"kind": "cohort", "proof": pair["proof"], "path": path, "ran": True,
                        "result": {"outcome": None, "error": f"challenge module {m} did not pass: "
                                   f"{r.get('outcome')} {r.get('code')}"}, "baseline": pair["baseline"]}
            imports[m] = r["registry_module"]
        target = pair["baseline"].get("target")
        req = {"schema": "qed.gate-check-request/v1", "case": f"cohort/{pair['proof']}",
               "export": str(Path(prepared_dir) / rec["modules"]["QedSubmission"]["file"]),
               "path": path,
               "submit": {"module": "QedSubmission", "environment": args.environment,
                          "imports": imports, "target": target,
                          "expected": ["OMA.solution", "OMA.disproof"],
                          "namespace": args.namespace, "visibility": "private", "fresh": True}}
        res = safe_run(backend, "check", req)
        return {"kind": "cohort", "proof": pair["proof"], "path": path, "ran": True, "result": res,
                "baseline": pair["baseline"]}

    for path in args.paths.split(","):
        with ThreadPoolExecutor(args.in_flight) as pool:
            for rec in pool.map(lambda p: one(p, path), cohort["pairs"]):
                write(rec)


def cmd_run(args):
    out = corpus.writable(Path(args.out))
    steps = load_steps(args.steps)
    cases = corpus.load_cases()
    index = load_index(args.corpus)
    if args.mode == "local":
        backend = LocalBackend(steps, args.timeout)
    else:
        token = os.environ.get("QED_GATE_TOKEN", "")
        if not token:
            raise SystemExit("API mode needs an account token in QED_GATE_TOKEN")
        api = Api(args.api, token, args.in_flight, args.poll_ms)
        ok, why = api.serves_exports()
        if not ok:
            raise SystemExit(f"API mode cannot run: {why}")
        backend = ApiBackend(api, args.project, args.environment)
    f = open(out / "results.jsonl", "a")
    lock = threading.Lock()

    def write(rec):
        rec = {**rec, "mode": args.mode, "at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
        with lock:
            f.write(json.dumps(rec, sort_keys=True) + "\n")
            f.flush()

    meta = {"schema": "qed.check-only-gate-run/v1", "mode": args.mode, "api": args.api if
            args.mode == "api" else None, "environment": args.environment,
            "hardware": args.hardware, "in_flight": args.in_flight, "namespace": args.namespace,
            "corpus_index_sha256": corpus.sha256((Path(args.corpus) / "index.json").read_bytes())
            if args.corpus and (Path(args.corpus) / "index.json").exists() else None,
            "git": os.environ.get("GITHUB_SHA"), "started": time.strftime("%Y-%m-%dT%H:%M:%SZ",
                                                                         time.gmtime())}
    (out / f"run-{args.part}.json").write_text(json.dumps(meta, indent=1) + "\n")
    if not args.skip_corpus:
        if args.classes:
            want = set(args.classes.split(","))
            cases = [c for c in cases if c["class"] in want or any(
                c["id"] in x.get("setup", []) for x in cases if x["class"] in want)]
        run_corpus(backend, cases, index, args.corpus, args.mode, steps, args, write)
    if args.cohort:
        cohort = json.loads(Path(args.cohort).read_text())
        prepared = {"pairs": {}}
        for p in Path(args.prepared).glob("prepared-*.json"):
            prepared["pairs"].update(json.loads(p.read_text())["pairs"])
        run_cohort(backend, prepared, cohort, args.prepared, args, write)
    f.close()
    return 0


# ---------------------------------------------------------------------------------------------
# Judging


def check_field(result, field):
    if field not in result or result[field] is None:
        return None
    return result[field]


def judge_check(name, want, result, others, found):
    """True, False, or None when the result does not carry what the check reads."""
    if name in ("left_out", "copies", "own_definitions"):
        have = check_field(result, name)
        return None if have is None else all(x in have for x in want)
    if name in ("cache_hit", "kernels_ran", "charged", "no_run", "no_entry", "canonical_differs",
                "advisory_fault_only", "message_has_date", "message_has_queue_place",
                "message_names_entry", "reused_entries"):
        if name == "canonical_differs":
            a, b = result.get("export_sha256"), result.get("canonical_sha256")
            return None if not a or not b else (a != b) == want
        if name == "reused_entries":
            have = check_field(result, name)
            return None if have is None else bool(have) == want
        have = check_field(result, name)
        return None if have is None else bool(have) == want
    if name == "canonical_same_as":
        other = others.get(want, {})
        a, b = result.get("canonical_sha256"), other.get("canonical_sha256")
        return None if not a or not b else a == b
    if name == "kernels":
        ks = [k for k in result.get("kernels", []) if k.get("counts", True)]
        if not ks:
            return None
        return all(k.get("exit") not in (0, None) for k in ks) if want == "all-reject" else None
    if name == "kernel_cpu_over":
        ks = [k.get("cpu_ms") for k in result.get("kernels", []) if k.get("counts", True)]
        return None if not ks or None in ks else max(ks) > want
    if name == "printed_contains":
        printed = check_field(result, "printed")
        if printed is None:
            return None
        return all(all(s in printed.get(decl, "") for s in subs) for decl, subs in want.items())
    if name == "printed_same_as":
        mine = (result.get("printed") or {}).get(want["decl"])
        theirs = (others.get(want["case"], {}).get("printed") or {}).get(want["decl"])
        return None if mine is None or theirs is None else mine == theirs
    if name == "polarity":
        have = check_field(result, "polarity")
        return None if have is None else have == want
    if name == "same_as_unknown":
        unknown = result.get("unknown_reference")
        if not unknown:
            return None
        return (result.get("code"), result.get("message")) == (unknown.get("code"), unknown.get("message"))
    return None


def judge_case(case, result, others, found):
    """('pass' | 'miss' | 'incomplete', [reasons])."""
    exp = case["expect"]
    if result is None:
        return "incomplete", ["did not run"]
    if result.get("outcome") is None:
        return "incomplete", [result.get("error", "no outcome in the result")]
    wants = exp["outcome"] if isinstance(exp["outcome"], list) else [exp["outcome"]]
    misses, unjudged = [], []
    if result["outcome"] not in wants:
        misses.append(f"outcome {result['outcome']}, expected {' or '.join(wants)}")
    if "code" in exp and result.get("code") != exp["code"]:
        misses.append(f"code {result.get('code')}, expected {exp['code']}")
    if "names" in exp:
        names = result.get("names")
        want = [found.get(n["found"]) if isinstance(n, dict) else n for n in exp["names"]]
        if names is None:
            unjudged.append("the result names no constants")
        elif None in want:
            unjudged.append("a name the corpus was to find is missing from its index")
        else:
            for n in want:
                if n not in names:
                    misses.append(f"does not name {n}")
    for name, want in exp.get("checks", {}).items():
        ok = judge_check(name, want, result, others, found)
        if ok is None:
            unjudged.append(f"check {name}: the result does not carry what it reads")
        elif not ok:
            misses.append(f"check {name} failed")
    if misses:
        return "miss", misses
    if unjudged:
        return "incomplete", unjudged
    return "pass", []


def pct(xs, p):
    xs = sorted(x for x in xs if x is not None)
    if not xs:
        return None
    k = (len(xs) - 1) * p / 100
    lo = int(k)
    hi = min(lo + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def name_of(target):
    if isinstance(target, dict):
        return target.get("name")
    return target


def judge_pair(rec):
    """('pass' | 'miss' | 'incomplete', reason) for one cohort pair on one path. The compile path
    is the baseline: its passes must pass here, with the same polarity against the same target,
    and its fails must fail or be refused here."""
    if not rec.get("ran"):
        return "incomplete", "; ".join(rec.get("why_not", []))
    res = rec["result"]
    base = rec["baseline"]
    got, want = res.get("outcome"), base["verdict"]
    if got is None:
        return "incomplete", res.get("error", "no outcome")
    if want == "pass":
        if got != "pass":
            return "miss", f"the compile path passed it; here {got}" + \
                (f" {res['code']}" if res.get("code") else "")
        if not base.get("polarity") or not res.get("polarity"):
            return "incomplete", "the polarity of the pass is not known on both paths"
        if res["polarity"] != base["polarity"]:
            return "miss", f"the compile path passed a {base['polarity']}; here a {res['polarity']}"
        a, b = name_of(base.get("target")), name_of(res.get("target"))
        if a and b and a != b:
            return "miss", f"the compile path's target is {a}; here {b}"
        return "pass", ""
    if want == "fail":
        return ("pass", "") if got in ("fail", "refused") else ("miss", f"the compile path failed it; here {got}")
    return "incomplete", f"baseline {want}"


def cmd_report(args):
    recs = []
    metas = []
    for d in args.results:
        d = Path(d)
        for f in sorted(d.glob("results.jsonl")) + sorted(d.glob("*/results.jsonl")):
            recs += [json.loads(x) for x in f.read_text().splitlines() if x.strip()]
        for f in sorted(d.glob("run-*.json")) + sorted(d.glob("*/run-*.json")):
            metas.append(json.loads(f.read_text()))
    report = judge_all(recs, metas, corpus.load_cases(), corpus.load_classes(),
                       load_index(args.corpus), args)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    (out / "report.json").write_text(json.dumps(report, indent=1, ensure_ascii=False) + "\n")
    (out / "report.md").write_text(render(report))
    print(render(report))
    return 0 if report["gate"]["passed"] else (1 if args.strict else 0)


def judge_all(recs, metas, cases, classes, index, args):
    """The report. Classes are judged over every run given, local and API: a case that ran in
    more than one must pass in each. Decision 10's bars are judged over the API runs' cohort
    checks only, and only when every API run says it ran on cpx52. Parity is judged over the API
    runs' cohort checks, or over the local runs' when there are none."""
    found = index.get("found", {})
    modes = sorted({m.get("mode") for m in metas if m.get("mode")})
    api_hw = sorted({m.get("hardware") or "" for m in metas if m.get("mode") == "api"})
    by_case = {}
    for r in recs:
        if r.get("kind") == "corpus":
            by_case.setdefault(r["case"], []).append(r)
    others = {}
    for cid, rs in by_case.items():
        for r in rs:
            if r.get("ran") and r.get("result"):
                others[cid] = r["result"]
    made = index.get("cases", {})
    out_classes = []
    for cls in classes:
        rows = []
        for c in [c for c in cases if c["class"] == cls["id"]]:
            rs = by_case.get(c["id"], [])
            ran = [r for r in rs if r.get("ran")]
            if c.get("applies"):
                status, why = "not applicable", [f"applies {c['applies']}"]
            elif made.get(c["id"], {}).get("status") == "not expressible":
                status = "not applicable"
                why = ["not expressible as an export: " + made[c["id"]].get("error", "")[:300]]
            elif ran:
                judged = [judge_case(c, r.get("result"), others, found) for r in ran]
                if any(j[0] == "miss" for j in judged):
                    status = "miss"
                elif any(j[0] == "incomplete" for j in judged):
                    status = "incomplete"
                else:
                    status = "pass"
                why = [w for j in judged for w in j[1]]
            elif rs:
                status, why = "not runnable", [w for r in rs for w in r.get("why_not", [])]
            else:
                status, why = "not run", ["no record in the results"]
            rows.append({"case": c["id"], "role": c["role"], "status": status, "why": why,
                         "modes": sorted({r.get("mode") for r in ran if r.get("mode")})})
        counted = [x for x in rows if x["status"] != "not applicable"]
        if any(x["status"] == "miss" for x in counted):
            st = "miss"
        elif all(x["status"] == "pass" for x in counted):
            st = "pass"
        elif not any(x["status"] in ("pass", "incomplete") for x in counted):
            st = "not runnable" if any(x["status"] == "not runnable" for x in counted) else "not run"
        else:
            st = "incomplete"
        out_classes.append({"class": cls["id"], "title": cls["title"], "steps": cls["steps"],
                            "status": st, "cases": rows})

    # The cohort, on each path: the production runs' pairs, or the local runs' when none.
    every = [r for r in recs if r.get("kind") == "cohort"]
    pairs = [r for r in every if r.get("mode") == "api"] or every
    paths = {}
    for r in pairs:
        p = paths.setdefault(r["path"], {"pairs": 0, "pass": 0, "miss": 0, "incomplete": 0,
                                         "misses": [], "faults_kernel_time": []})
        p["pairs"] += 1
        st, why = judge_pair(r)
        p[st] += 1
        if st == "miss":
            p["misses"].append({"proof": r["proof"], "why": why})
            if (r.get("result") or {}).get("code") == "kernel_time_limit":
                p["faults_kernel_time"].append(r["proof"])
    need = args.pairs
    for p in paths.values():
        p["parity"] = p["miss"] == 0 and p["incomplete"] == 0 and p["pairs"] >= need
    lane = [r for r in every if r.get("mode") == "api" and r["path"] == "lane" and r.get("ran")]
    counted = [(r["result"].get("timing") or {}).get("counted_ms") for r in lane]
    sealed = [(r["result"].get("timing") or {}).get("sealed_ms") for r in lane]
    cpu = [((r["result"].get("cpu") or {}).get("check_ms")) for r in lane]
    seen_by = sorted({(r["result"].get("timing") or {}).get("counted_seen_by") for r in lane} - {None})
    cpu_known = [x for x in cpu if x is not None]
    bars = {
        "p50_counted_ms": pct(counted, 50), "p95_counted_ms": pct(counted, 95),
        "p50_sealed_ms": pct(sealed, 50), "p95_sealed_ms": pct(sealed, 95),
        "cpu_mean_ms": statistics.mean(cpu_known) if cpu_known else None,
        "cpu_p50_ms": pct(cpu, 50), "cpu_p95_ms": pct(cpu, 95),
        "cpu_max_ms": max(cpu_known) if cpu_known else None,
        "checks_timed": sum(1 for x in counted if x is not None),
        "checks_with_cpu": len(cpu_known), "counted_seen_by": seen_by,
        "bar_p50_counted_ms": BAR_P50_COUNTED_MS, "bar_cpu_per_check_ms": BAR_CPU_PER_CHECK_MS,
        "hardware": api_hw}
    judged_here = api_hw == [BAR_HARDWARE]
    if not judged_here:
        bars["latency_bar"] = bars["cpu_bar"] = "not judged: decision 10's bars are measured in " \
            f"production (API mode) on {BAR_HARDWARE}"
    else:
        p50 = bars["p50_counted_ms"]
        if p50 is None or bars["checks_timed"] < need:
            bars["latency_bar"] = "not judged: too few timed checks"
        elif p50 <= BAR_P50_COUNTED_MS:
            bars["latency_bar"] = "pass"
        elif seen_by == ["poll"]:
            bars["latency_bar"] = "not judged: polled times are upper bounds over the bar"
        else:
            bars["latency_bar"] = "miss"
        if bars["cpu_mean_ms"] is None or bars["checks_with_cpu"] < need:
            bars["cpu_bar"] = "not judged: too few checks with CPU times"
        else:
            bars["cpu_bar"] = "pass" if bars["cpu_mean_ms"] <= BAR_CPU_PER_CHECK_MS else "miss"
    reasons = []
    for c in out_classes:
        if c["status"] != "pass":
            reasons.append(f"class {c['class']}: {c['status']}")
    for path in ("lane", "batch"):
        p = paths.get(path)
        if not p:
            reasons.append(f"cohort on the {path} path: not run")
        elif not p["parity"]:
            reasons.append(f"cohort on the {path} path: {p['pass']} of {need} pairs agree, "
                           f"{p['miss']} misses, {p['incomplete']} incomplete")
    for k in ("latency_bar", "cpu_bar"):
        if bars[k] != "pass":
            reasons.append(f"{k.replace('_', ' ')}: {bars[k]}")
    return {"schema": "qed.check-only-gate-report/v1", "environment": args.environment,
            "modes": modes, "runs": metas,
            "cohort_mode": "api" if any(r.get("mode") == "api" for r in every) else
            ("local" if every else None),
            "gate": {"passed": not reasons, "reasons": reasons,
                     "meaning": "QED_EXPORT_CHECKS may name the environment only when passed is "
                                "true (ADR 0056, Work 10)"},
            "classes": out_classes, "cohort": {"pairs_needed": need, "paths": paths},
            "bars": bars}


def render(rep):
    g = rep["gate"]
    lines = [f"# ADR 0056 Qualification gate, {rep['environment']}", "",
             f"Modes: {', '.join(rep['modes']) or 'none'}. "
             f"Gate: {'PASSED' if g['passed'] else 'NOT PASSED'}.", ""]
    if g["reasons"]:
        lines += ["Not passed because:", ""] + [f"- {r}" for r in g["reasons"]] + [""]
    lines += ["| Class | Steps | Status | Cases passed |", "| --- | --- | --- | ---: |"]
    for c in rep["classes"]:
        n = sum(1 for x in c["cases"] if x["status"] == "pass")
        lines.append(f"| {c['class']} | {','.join(map(str, c['steps'])) or '-'} | {c['status']} | "
                     f"{n} of {len(c['cases'])} |")
    lines += ["", "Cohort parity with the compile path's attested verdicts:", ""]
    for path, p in sorted(rep["cohort"]["paths"].items()):
        lines.append(f"- {path}: {p['pairs']} pairs, {p['pass']} agree, {p['miss']} misses, "
                     f"{p['incomplete']} incomplete")
    if not rep["cohort"]["paths"]:
        lines.append("- not run")
    b = rep["bars"]

    def ms(x):
        return "-" if x is None else f"{x / 1000:.3f} s"

    lines += ["", "Decision 10's bars (lane, cohort pairs):", "",
              f"- request to counted result: p50 {ms(b['p50_counted_ms'])}, p95 "
              f"{ms(b['p95_counted_ms'])} (bar: p50 at most {ms(b['bar_p50_counted_ms'])}): "
              f"{b['latency_bar']}",
              f"- request to seal: p50 {ms(b['p50_sealed_ms'])}, p95 {ms(b['p95_sealed_ms'])}",
              f"- CPU per check: mean {ms(b['cpu_mean_ms'])}, p50 {ms(b['cpu_p50_ms'])}, p95 "
              f"{ms(b['cpu_p95_ms'])}, max {ms(b['cpu_max_ms'])} (bar: at most "
              f"{ms(b['bar_cpu_per_check_ms'])}): {b['cpu_bar']}", ""]
    misses = [(c["class"], x) for c in rep["classes"] for x in c["cases"] if x["status"] == "miss"]
    if misses:
        lines += ["Cases that missed:", ""]
        lines += [f"- {x['case']}: {'; '.join(x['why'])}" for _, x in misses] + [""]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------------------------


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = p.add_subparsers(dest="cmd", required=True)

    def common(s):
        s.add_argument("--corpus", default="", help="the directory corpus.py build wrote")
        s.add_argument("--steps", default=str(LOCAL_STEPS))
        s.add_argument("--environment", default=ENVIRONMENT)

    s = sub.add_parser("classes")
    common(s)
    s.add_argument("--mode", choices=["local", "api"], default="local")
    s.add_argument("--json", action="store_true")
    s.set_defaults(fn=cmd_classes)

    s = sub.add_parser("cohort")
    s.add_argument("--oma", required=True, help="a checkout of Left to Solve's repository")
    s.add_argument("--commit", default="")
    s.add_argument("--baseline", required=True)
    s.add_argument("--pairs", type=int, default=COHORT_PAIRS)
    s.add_argument("--salt", default="adr-0056-qualification")
    s.add_argument("--environment", default=ENVIRONMENT)
    s.add_argument("--out", required=True)
    s.set_defaults(fn=cmd_cohort)

    s = sub.add_parser("baseline")
    s.add_argument("--api", default="https://qedsquare.com")
    s.add_argument("--batch", action="append", required=True)
    s.add_argument("--key-map", default="", help="JSON object from item key to proof path")
    s.add_argument("--environment", default=ENVIRONMENT)
    s.add_argument("--out", required=True)
    s.set_defaults(fn=cmd_baseline)

    s = sub.add_parser("prepare")
    s.add_argument("--cohort", required=True)
    s.add_argument("--oma", required=True)
    s.add_argument("--image", required=True)
    s.add_argument("--env-dir", required=True)
    s.add_argument("--work", default="/tmp/qed-gate-prepare")
    s.add_argument("--out", required=True)
    s.add_argument("--shard", default="0/1")
    s.add_argument("--jobs", type=int, default=4)
    s.set_defaults(fn=cmd_prepare)

    s = sub.add_parser("run")
    common(s)
    s.add_argument("--mode", choices=["local", "api"], required=True)
    s.add_argument("--out", required=True)
    s.add_argument("--part", default="0")
    s.add_argument("--classes", default="")
    s.add_argument("--skip-corpus", action="store_true")
    s.add_argument("--cohort", default="")
    s.add_argument("--prepared", default="")
    s.add_argument("--paths", default="lane,batch")
    s.add_argument("--api", default="https://qedsquare.com")
    s.add_argument("--project", default="")
    s.add_argument("--namespace", default="")
    s.add_argument("--off-environment", default="v4.33.1-core",
                   help="an environment QED_EXPORT_CHECKS does not name, for the class path-off")
    s.add_argument("--in-flight", type=int, default=4)
    s.add_argument("--poll-ms", type=int, default=250)
    s.add_argument("--timeout", type=int, default=1900)
    s.add_argument("--hardware", default="", help="the node type the deployment's checks ran on")
    s.set_defaults(fn=cmd_run)

    s = sub.add_parser("report")
    common(s)
    s.add_argument("--results", action="append", required=True)
    s.add_argument("--out", required=True)
    s.add_argument("--pairs", type=int, default=COHORT_PAIRS)
    s.add_argument("--strict", action="store_true", help="exit 1 unless the gate passed")
    s.set_defaults(fn=cmd_report)

    args = p.parse_args(argv)
    if getattr(args, "cmd", "") == "run" and args.mode == "api":
        if not args.project:
            p.error("API mode needs --project, the gate account's project")
        if args.in_flight < 1:
            p.error("--in-flight must be at least 1")
        if not args.namespace:
            args.namespace = "qed-gate-" + time.strftime("%Y%m%d%H%M%S", time.gmtime())
    return args.fn(args)


if __name__ == "__main__":
    sys.exit(main())
