#!/usr/bin/env python3
"""What QED's check-only path (ADR 0056) will face: Work step 1's measurement.

Bench only, on a disposable GitHub-hosted runner (.github/workflows/bench-check-only.yaml);
docs/measurements/check-only-work1.md has the method and the results. It reads Left to Solve's
public repository and QED's public API, and changes nothing.

  bench.py discover --out DIR
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import urllib.error
import urllib.request

API = "https://qedsquare.com/api/v1"
OMA_URL = "https://github.com/lefttosolve2/open-math-agents"
UA = "qed-bench-check-only (GitHub Actions; stubbi/qed)"


def log(*a):
    print(*a, flush=True)


def get(path, *, tries=6):
    """GET a path of QED's public API as JSON, waiting out the read limit (600 a minute)."""
    url = path if path.startswith("http") else API + path
    for attempt in range(tries):
        req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                left = r.headers.get("ratelimit-remaining")
                if left is not None and int(left) < 20:
                    time.sleep(int(r.headers.get("ratelimit-reset") or 5) + 1)
                return json.loads(r.read())
        except urllib.error.HTTPError as e:
            if e.code == 429 or e.code >= 500:
                time.sleep(int(e.headers.get("retry-after") or 10) + 1)
                continue
            if e.code == 404:
                return None
            raise
        except (urllib.error.URLError, TimeoutError) as e:
            log(f"GET {url}: {e}; retry {attempt}")
            time.sleep(10)
    raise RuntimeError(f"GET {url} failed {tries} times")


def git(repo, *a, timeout=900):
    return subprocess.run(["git", "-C", str(repo), *a], capture_output=True, text=True, check=True,
                          timeout=timeout, env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}).stdout


def shape(v, depth=0):
    """The keys of a JSON value, nested, with list lengths: what a record holds."""
    if isinstance(v, dict):
        return {k: shape(x, depth + 1) for k, x in v.items()} if depth < 3 else "{...}"
    if isinstance(v, list):
        return [f"len={len(v)}", shape(v[0], depth + 1)] if v else []
    if isinstance(v, str):
        return v[:80]
    return v


def discover(args):
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    st = get("/status")
    log("status keys:", sorted(st))
    log("status (no library_replays):", json.dumps({k: v for k, v in st.items()
                                                   if k != "library_replays"})[:3000])
    head = get("/log/head")
    log("log head seq:", head and head.get("seq"))
    after, entries = 0, []
    while True:
        page = get(f"/log/entries?after={after}&limit=1000")
        entries += page["entries"]
        if not page.get("next_after"):
            break
        after = page["next_after"]
    log("log entries:", len(entries))
    tally = {}
    for e in entries:
        k = (e.get("seals"), e.get("result"), e.get("verification_id") is not None,
             bool(e.get("fixture")))
        tally[k] = tally.get(k, 0) + 1
    for k, n in sorted(tally.items(), key=lambda x: -x[1]):
        log("  seals, result, public id, fixture:", k, n)
    (out / "entries.json").write_text(json.dumps(entries))
    pubs = [e for e in entries if e.get("seals") == "publication" and e.get("verification_id")]
    others = [e for e in entries if e.get("seals") != "publication" and e.get("verification_id")]
    log("publication entries with an id:", len(pubs), "first", pubs[:1], "last", pubs[-1:])
    for e in pubs[:2] + pubs[-1:] + others[-2:]:
        v = get(f"/verifications/{e['verification_id']}")
        if not v:
            log("no verification", e)
            continue
        log("== verification", v["id"], v.get("result"), json.dumps(v.get("subject")),
            json.dumps(v.get("environment"))[:600])
        log("   steps:", json.dumps([(s["key"], s["name"], s.get("seconds"), s.get("status"))
                                     for s in v.get("steps", [])]))
        att = v.get("attestation") or {}
        log("   attestation shape:", json.dumps(shape(att))[:4000])
        log("   attestation steps:", json.dumps(att.get("steps", [])[:12])[:5000])
        log("   files:", json.dumps(v.get("files")))
        log("   publication:", json.dumps(v.get("publication"))[:1500])
        log("   kernels:", json.dumps(v.get("kernels"))[:1500])
    acct = get("/accounts/lefttosolve2")
    log("account lefttosolve2:", json.dumps(acct)[:2000] if acct else None)
    repo = out / "oma"
    repo.mkdir(exist_ok=True)
    git(repo, "init", "-q")
    git(repo, "remote", "add", "origin", OMA_URL)
    git(repo, "fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", args.commit,
        timeout=600)
    for d in ("", "data/", "tools/"):
        names = git(repo, "ls-tree", "--name-only", "FETCH_HEAD", *( [d] if d else [])).split()
        log(f"tree {d or '/'}: {len(names)}:", names[:60])
    for d in ("proofs/", "statements/", "reductions/"):
        names = git(repo, "ls-tree", "--name-only", "FETCH_HEAD", d).split()
        log(f"{d}: {len(names)} entries, {sum(n.endswith('.lean') for n in names)} .lean;",
            names[:5])


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("discover")
    p.add_argument("--out", required=True)
    p.add_argument("--commit", required=True)
    args = ap.parse_args()
    {"discover": discover}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
