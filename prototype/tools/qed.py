#!/usr/bin/env python3
"""qed: command line for the QED proof registry.

  qed lint FILE.lean                              static pre-filter (policy/qed-strict-1.json)
  qed hash FILE.lean                              content address of a proof or statement
  qed ingest-l2s --repo DIR --feed solved.json --out site/data
  qed verify --env DIR --statement S.lean --proof P.lean [--out attestation.json]
  qed verify-l2s --env DIR --repo DIR --id PROBLEM_ID [--out DIR] [--log LOG.jsonl]
  qed plan-l2s --repo DIR --id PROBLEM_ID         what verify-l2s would compile (no Lean needed)
  qed log-append LOG.jsonl attestation.json       append to the hash-chained attestation log
  qed log-verify LOG.jsonl                        re-check the chain

Exit status of verify and verify-l2s: 0 every run passed, 1 a proof was rejected (fail), 3 a run did not reach
a verdict (fault) and none failed.

verify and verify-l2s isolate every Lean process (namespaces, unprivileged user, read-only file system). That
needs root; without it they stop with a fault unless --no-sandbox is given.

Run with `python3 -I tools/qed.py ...` when the inputs are untrusted: the script adds only its own
package directory to the import path.
"""
import argparse, json, os, sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from qedlib import hashing, lint as lintmod  # noqa: E402


def main(argv=None):
    ap = argparse.ArgumentParser(prog="qed", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("lint"); p.add_argument("file")
    p = sub.add_parser("hash"); p.add_argument("file"); p.add_argument("--statement", action="store_true")
    p = sub.add_parser("ingest-l2s"); p.add_argument("--repo", required=True); p.add_argument("--feed", required=True); p.add_argument("--out", required=True)
    p.add_argument("--jobs", type=int, default=0, help="worker processes for scanning proofs (default: one per core, at most 8)")
    p.add_argument("--allow-unparsed-reductions", action="store_true", help="import reductions the parser cannot read as never closed, instead of stopping")
    p = sub.add_parser("verify")
    p.add_argument("--env", required=True); p.add_argument("--statement", required=True); p.add_argument("--proof", required=True)
    p.add_argument("--statement-module", default=None); p.add_argument("--target", default=None); p.add_argument("--theorem", default=None)
    p.add_argument("--out", default=None); p.add_argument("--timeout", type=int, default=1800)
    p.add_argument("--no-sandbox", action="store_true", help="no isolation at all; only on a disposable machine")
    p.add_argument("--no-replay", action="store_true", help="skip leanchecker; the audit re-checks the module in the kernel and a pass is level A2")
    p.add_argument("--target-module", default=None, help="module that declares the target (default: the statement module)")
    p.add_argument("--statement-origin", default="submitted", choices=["registry", "imported", "submitted"],
                   help="where the statement comes from: only the registry's own statements skip the statement lint")
    p = sub.add_parser("verify-l2s")
    p.add_argument("--env", required=True); p.add_argument("--repo", required=True); p.add_argument("--id", action="append", default=[])
    p.add_argument("--ids-file", default=None, help="one problem id per line"); p.add_argument("--log", default=None, help="append each attestation to this hash-chained log")
    p.add_argument("--out", default=None); p.add_argument("--timeout", type=int, default=1800)
    p.add_argument("--no-sandbox", action="store_true", help="no isolation at all; only on a disposable machine")
    p.add_argument("--no-replay", action="store_true", help="skip leanchecker; the audit re-checks the module in the kernel and a pass is level A2")
    p = sub.add_parser("plan-l2s"); p.add_argument("--repo", required=True); p.add_argument("--id", action="append", default=[], required=True)
    p = sub.add_parser("log-append"); p.add_argument("log"); p.add_argument("attestation", nargs="+")
    p = sub.add_parser("log-verify"); p.add_argument("log")
    a = ap.parse_args(argv)

    if a.cmd == "lint":
        with open(a.file, encoding="utf-8", errors="replace") as f:
            r = lintmod.lint(f.read())
        print(json.dumps(r, indent=1, ensure_ascii=False)); return 0 if r["ok"] else 1
    if a.cmd == "hash":
        with open(a.file, "rb") as f:
            b = f.read()
        d = hashing.sha256_bytes(b)
        print(json.dumps({"sha256": d, "key": hashing.statement_key(d) if a.statement else hashing.proof_key(d), "bytes": len(b)})); return 0
    if a.cmd == "ingest-l2s":
        from qedlib import ingest_l2s
        counts = ingest_l2s.run(a.repo, a.feed, a.out, jobs=a.jobs, allow_unparsed=a.allow_unparsed_reductions,
                                log=lambda msg: print(msg, file=sys.stderr, flush=True))
        print(json.dumps(counts, indent=1, ensure_ascii=False)); return 0
    if a.cmd == "verify":
        from qedlib import verify
        att = verify.verify(a.env, a.statement, a.proof, statement_module=a.statement_module, target=a.target, theorem=a.theorem,
                            timeout=a.timeout, sandbox=not a.no_sandbox, replay=not a.no_replay, target_module=a.target_module,
                            statement_origin=a.statement_origin)
        s = json.dumps(att, indent=1, ensure_ascii=False)
        if a.out:
            with open(a.out, "w", encoding="utf-8") as f:
                f.write(s + "\n")
        print(s); return {"pass": 0, "fail": 1}.get(att["claim"]["result"], 3)
    if a.cmd == "verify-l2s":
        from qedlib import attest, verify
        rc = 0
        ids = list(a.id)
        if a.ids_file:
            with open(a.ids_file, encoding="utf-8") as f:
                ids += [x.strip() for x in f if x.strip()]
        for pid in ids:
            att = verify.verify_l2s(a.env, a.repo, pid, timeout=a.timeout, sandbox=not a.no_sandbox, replay=not a.no_replay)
            if a.out:
                os.makedirs(a.out, exist_ok=True)
                with open(os.path.join(a.out, att["subject"]["entry"] + ".json"), "w", encoding="utf-8") as f:
                    json.dump(att, f, indent=1, ensure_ascii=False)
            if a.log and att["claim"]["result"] != "skipped":
                attest.append(a.log, att)
            print("%s %s %s  %s  %.1fs" % (att["claim"]["result"].upper(), att["claim"]["level"], att["subject"]["entry"], pid, att["run"]["wall_s"]))
            if att["claim"]["result"] != "pass":
                print("   " + att["claim"].get("reason", ""))
                if att["claim"]["result"] == "fail":
                    rc = 1
                elif att["claim"]["result"] == "fault" and rc == 0:
                    rc = 3
            sys.stdout.flush()
        return rc
    if a.cmd == "plan-l2s":
        from qedlib import verify
        for pid in a.id:
            p = verify.l2s_plan(a.repo, pid)
            print(json.dumps({"id": pid, "target": p["target"], "target_module": p["target_module"], "modules": [m for m, _ in p["modules"]],
                              "unsupported": p["unsupported"], "verifiable_here": not p["unsupported"] and bool(p["modules"])}, ensure_ascii=False))
        return 0
    if a.cmd == "log-append":
        from qedlib import attest
        for p in a.attestation:
            with open(p, encoding="utf-8") as f:
                rec = attest.append(a.log, json.load(f))
            print(rec["seq"], rec["entry_sha256"])
        return 0
    if a.cmd == "log-verify":
        from qedlib import attest
        ok, n, head = attest.verify_log(a.log)
        print(json.dumps({"ok": ok, "records": n, "head": head})); return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
