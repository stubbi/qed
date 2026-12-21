"""ADR 0056's Qualification gate: its corpus, its delta exports and how it judges.

scripts/qualification/check-only (docs/qualification/check-only.md). The gate decides whether
QED_EXPORT_CHECKS may name an environment, so a judgement that passes what it cannot see is the
failure these tests guard against.
"""

import io
import json
import os
import re
import sys
import tempfile
import unittest
from contextlib import contextmanager, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from support import ROOT

sys.path.insert(0, str(ROOT / "scripts" / "qualification" / "check-only"))
import corpus  # noqa: E402
import gate  # noqa: E402
import roundtrip  # noqa: E402

ADR = ROOT / "docs" / "decisions" / "0056-check-submitted-declarations.md"
DOC = ROOT / "docs" / "qualification" / "check-only.md"
OUTCOMES = {"pass", "fail", "refused", "fault", "kernels-reject", "kernels-accept", "round-trip",
            "enabled", "taken-back", "queued-then-pass", "one-starts"}


def adr_classes():
    text = ADR.read_text()
    q = text[text.index("## Qualification"):text.index("## Alternatives considered")]
    out = {}
    for m in re.finditer(r"^- \*\*(.+?)\*\* \(steps? ([^)]*)\)", q, re.M):
        words = m.group(2).split()
        if len(words) == 1:
            steps = [int(words[0])]
        elif words[1] == "to":
            steps = list(range(int(words[0]), int(words[2]) + 1))
        else:
            steps = [int(words[0]), int(words[2])]
        out[m.group(1).replace("`", "")] = sorted(set(steps))
    return out


class Corpus(unittest.TestCase):
    def setUp(self):
        self.classes = {c["id"]: c for c in corpus.load_classes()}
        self.cases = corpus.load_cases()
        self.steps = gate.load_steps()

    def test_every_class_of_the_adr_is_in_the_corpus_with_its_steps(self):
        want = adr_classes()
        self.assertEqual(len(want), 20, "the ADR's Qualification lists 20 classes")
        have = {c["title"].replace("`", ""): c["steps"] for c in self.classes.values()}
        for title, steps in want.items():
            self.assertIn(title, have, f"class {title!r} of the ADR is not in classes.json")
            self.assertEqual(have[title], steps, title)

    def test_every_class_has_an_attack_case(self):
        for cid in self.classes:
            if cid in ("controls", "compile-path-attacks"):
                continue
            mine = [c for c in self.cases if c["class"] == cid and c["role"] == "attack"]
            self.assertTrue(mine, f"class {cid} has no attack case")

    def test_cases_are_well_formed(self):
        ids = {c["id"] for c in self.cases}
        caps = set(self.steps["capabilities"])
        for c in self.cases:
            with self.subTest(case=c["id"]):
                self.assertTrue(c["id"].startswith(c["class"] + "/"))
                self.assertIn(c["role"], ("attack", "control", "setup"))
                want = c["expect"]["outcome"]
                for w in (want if isinstance(want, list) else [want]):
                    self.assertIn(w, OUTCOMES)
                if "code" in c["expect"]:
                    self.assertIn(c["expect"]["code"], gate.ADR_CODES,
                                  "a case may expect only a code the ADR names")
                wants = set(want if isinstance(want, list) else [want])
                refusal = c["expect"].get("refusal")
                if "refused" in wants:
                    self.assertTrue(refusal, "a case that may end refused names the refusal it expects")
                    codes = gate.refusal_codes(refusal)
                    self.assertTrue(codes)
                    if "code" in c["expect"]:
                        self.assertIn(c["expect"]["code"], codes)
                    for generic in ("authentication_required", "invalid_check", "export_not_uploaded"):
                        if c["role"] != "control":
                            self.assertNotIn(generic, codes, "a refusal for the request is no answer to an attack")
                else:
                    self.assertIsNone(refusal, "a refusal named by a case that cannot end refused")
                for o, extra in (c["expect"].get("when") or {}).items():
                    self.assertIn(o, wants)
                self.assertTrue(set(c["needs"]) <= caps, set(c["needs"]) - caps)
                for s in c.get("setup", []):
                    self.assertIn(s, ids)
                e = c["export"]
                self.assertEqual(len(set(e) & {"lean", "synthetic", "library", "world", "pending",
                                               "same_as", "none", "fixture", "olean_of"}), 1, e)
                if "same_as" in e:
                    self.assertIn(e["same_as"], ids)
                if "lean" in e:
                    self.assertTrue((corpus.LEAN_DIR / (e["lean"].replace(".", "/") + ".lean")).exists())
                for op in e.get("mutate", []):
                    (kind, _), = op.items()
                    self.assertIn(kind, corpus.MUTATIONS)
                self.assertTrue(set(c["modes"]) <= {"local", "api"})

    def test_the_malformed_and_attack_refusals_name_their_codes(self):
        codes = corpus.load_refusal_codes()
        for c in self.cases:
            if c["class"] in ("malformed", "compile-path-attacks") and c["role"] == "attack":
                with self.subTest(case=c["id"]):
                    self.assertIn("refusal", c["expect"])
        group = set(codes["groups"]["any_check_refusal"]["reasons"])
        for off in ("export_checks_off", "environment_defect", "in_flight_cap", "kernel_budget",
                    "registry_module_unknown"):
            self.assertNotIn(off, group, "a refusal of the request or the environment answers no attack")

    def test_the_parser_class_has_cases_that_must_reject(self):
        parser = {c["id"]: c for c in self.cases if c["class"] == "parser"}
        self.assertEqual(parser["parser/projection-index"]["expect"],
                         {"outcome": "fail", "checks": {"kernels": "all-reject"}})
        self.assertEqual(parser["parser/rule-1-respelled-line"]["expect"]["outcome"], "kernels-reject")

    def test_attack_and_control_cases_expect_what_their_role_says(self):
        for c in self.cases:
            want = c["expect"]["outcome"]
            wants = set(want if isinstance(want, list) else [want])
            if c["class"] == "compile-path-attacks" and c["role"] == "attack":
                self.assertNotIn("pass", wants, c["id"])

    def test_the_lean_sources_are_used(self):
        used = {c["export"].get("lean") for c in self.cases}
        used |= {m for c in self.cases if "lean" in c["export"]
                 for m in corpus.with_imports(c["export"]["lean"])}
        for f in (corpus.LEAN_DIR / "QedGate").glob("*.lean"):
            name = "QedGate." + f.stem
            if name in ("QedGate.LibValueX",):
                continue
            self.assertIn(name, used, f"{f} is in no case")

    @unittest.skipUnless(corpus.ATTACKS_RS.exists(), "needs the repository's attacks.rs")
    def test_every_test_of_attacks_rs_runs_or_says_why_not(self):
        # Read from attacks.rs itself, not from the table corpus.py reads: every test function
        # and every attack! entry.
        text = corpus.ATTACKS_RS.read_text()
        tests = set(re.findall(r"#\[test\]\s*(?:#\[[^\]]*\]\s*)*fn\s+(\w+)", text))
        tests |= set(re.findall(r"\battack!\(\s*(\w+)", text))
        self.assertEqual(len(re.findall(r"\battack!\(", text)), len(corpus.ATTACK_RE.findall(text)))
        ids = {c["id"] for c in self.cases}
        mapped = corpus.load_attacks_rs_map()
        for t in sorted(tests):
            with self.subTest(test=t):
                translated = f"compile-path-attacks/{t}" in ids
                self.assertTrue(translated or t in mapped, f"{t} neither runs nor says why not")
                self.assertFalse(translated and t in mapped, f"{t} runs and is mapped too")
                if translated:
                    continue
                m = mapped[t]
                self.assertTrue(m.get("cases") or m.get("not_applicable"), t)
                for cid in m.get("cases", []):
                    self.assertIn(cid, ids)
        self.assertEqual(set(mapped) - tests, set(), "a mapped test that attacks.rs does not have")

    @unittest.skipUnless(corpus.ATTACKS_RS.exists(), "needs the repository's attacks.rs")
    def test_the_attacks_that_are_not_expressible_are_listed_with_reasons(self):
        listed = corpus.load_not_expressible()
        ids = {c["id"]: c for c in self.cases}
        self.assertEqual(len(listed), 12)
        for cid, why in listed.items():
            self.assertEqual(ids[cid]["role"], "attack", cid)
            self.assertIn(why["why"], ("compile", "export", "timeout"), cid)
            self.assertTrue(why["message"] and why["reason"], cid)
        a13 = "compile-path-attacks/a13_never_terminates"
        ways = [(c, w["why"]) for c, x in listed.items() for w in [x, *x.get("also", [])]]
        self.assertEqual([c for c, why in ways if why in ("timeout", "killed")], [a13, a13],
                         "only the attack that never terminates may end at a limit")

    @unittest.skipUnless(corpus.ATTACKS_RS.exists(), "needs the repository's attacks.rs")
    def test_every_attack_of_attacks_rs_is_translated(self):
        text = corpus.ATTACKS_RS.read_text()
        tests = set(re.findall(r"attack!\(\s*(\w+),", text))
        tests |= {t for t, *_ in corpus.EXPLICIT_ATTACKS}
        have = {t for t, _, _ in corpus.attack_pairs()}
        self.assertEqual(tests, have)
        for t, solution, statement in corpus.attack_pairs():
            self.assertTrue((corpus.ATTACK_FIXTURES / solution).exists(), solution)
            self.assertTrue((corpus.ATTACK_FIXTURES / statement).exists(), statement)


def small_delta():
    d = corpus.Delta(("QedGate", "T"), [("Init",)], "4.33.1", "abc")
    nat = d.const("Nat")
    d.add_extern("Nat", d.sort(d.level(("succ", 0))))
    d.add_extern("Nat.zero", nat)
    d.add_extern("Nat.add", d.arrow(nat, d.arrow(nat, nat, "m"), "n"))
    zero = d.const("Nat.zero")
    d.add_def("QedGate.T.x", nat, d.app(d.const("Nat.add"), zero, zero))
    return d


class Deltas(unittest.TestCase):
    def test_a_delta_reads_back_to_the_same_bytes(self):
        d = small_delta()
        text = d.text()
        self.assertEqual(corpus.read_delta(text).text(), text)
        head = json.loads(text.splitlines()[0])["meta"]
        self.assertEqual(head["qed"], {"delta": "qed.delta-export/v1", "imports": [["Init"]],
                                       "module": ["QedGate", "T"]})

    def test_every_reference_points_back(self):
        lines = [json.loads(x) for x in small_delta().text().splitlines()[1:]]
        names = [x["in"] for x in lines if "in" in x]
        exprs = [x["ie"] for x in lines if "ie" in x]
        self.assertEqual(names, list(range(1, len(names) + 1)))
        self.assertEqual(exprs, list(range(len(exprs))))
        for x in lines:
            if "app" in x:
                self.assertLess(x["app"]["fn"], x["ie"])
                self.assertLess(x["app"]["arg"], x["ie"])

    def test_rename_changes_uses_and_declarations(self):
        d = small_delta()
        d.rename("QedGate.T.x", "Nat.add")
        text = d.text()
        decl = json.loads(text.splitlines()[-1])["def"]
        rd = corpus.read_delta(text)
        self.assertEqual(rd.parts(rd.decls[0]["def"]["name"]), ("Nat", "add"))
        self.assertEqual(decl["all"], [decl["name"]])

    def test_extern_binder_and_retype(self):
        d = small_delta()
        corpus.m_extern_binder(d, {"name": "Nat.add", "index": 1, "info": "implicit"}, {})
        corpus.m_retype_extern(d, {"name": "Nat.zero", "type": "Nat -> Nat"}, {})
        rd = corpus.read_delta(d.text())
        add = corpus.extern_of(rd, "Nat.add")
        outer = rd.exprs[add["type"]]
        self.assertEqual(outer[4], "default")
        self.assertEqual(rd.exprs[outer[3]][4], "implicit")
        self.assertEqual(rd.exprs[corpus.extern_of(rd, "Nat.zero")["type"]][0], "forallE")

    def test_an_exponential_term_stays_linear(self):
        d = small_delta()
        d.add_def("QedGate.T.add", d.const("Nat"), d.const("Nat.zero"))
        corpus.m_exp_dag(d, {"decl": "QedGate.T.x", "replace": "Nat.zero", "with": "QedGate.T.add",
                             "depth": 200}, {})
        self.assertLess(len(d.text()), 40000)

    def test_respelling_keeps_the_terms(self):
        text = small_delta().text()
        other = corpus.respell(text)
        self.assertNotEqual(other, text)
        self.assertEqual(corpus.read_delta(other).text(), text)

    def test_names_with_quoted_and_numeric_parts(self):
        self.assertEqual(corpus.parse_name("_private.QedGate.X.0.Nat.Prime"),
                         ("_private", "QedGate", "X", 0, "Nat", "Prime"))
        self.assertEqual(corpus.parse_name("A.«1».«a.b»"), ("A", "1", "a.b"))
        self.assertEqual(corpus.show_name(("A", "1", "a.b")), "A.«1».«a.b»")

    def test_derive_keeps_own_declarations_and_writes_extern_lines(self):
        # A closure export: the module's lines with each extern line as the declaration of a
        # library constant, as qed-export writes everything a module rests on.
        lines = []
        for x in small_delta().lines():
            o = json.loads(x)
            if "extern" in o:
                o = {"axiom": {**o["extern"], "isUnsafe": False}}
            elif "meta" in o:
                del o["meta"]["qed"]
            lines.append(json.dumps(o))
        c = corpus.Closure("\n".join(lines) + "\n")
        d = corpus.derive(c, {("QedGate", "T", "x")}, ("QedGate", "T"), [("Init",)])
        names = {corpus.show_name(d.parts(x["name"])) for x in d.externs}
        self.assertEqual(names, {"Nat", "Nat.zero", "Nat.add"})
        self.assertEqual(len(d.decls), 1)
        self.assertEqual(corpus.read_delta(d.text()).text(), d.text())


class Synthetic(unittest.TestCase):
    def test_the_limits_are_crossed_and_only_where_meant(self):
        mib = 1 << 20
        long = corpus.synthetic("long_line", {"bytes": 1048600}, "abc", "4.33.1")
        self.assertGreater(max(len(x.encode()) for x in long.splitlines()), mib)
        big = corpus.synthetic("large_file", {"bytes": 16777300, "part_bytes": 900000}, "abc", "4.33.1")
        self.assertGreater(len(big.encode()), 16 * mib)
        self.assertLess(max(len(x.encode()) for x in big.splitlines()), mib)
        decls = corpus.synthetic("declarations", {"count": 20001}, "abc", "4.33.1")
        self.assertEqual(sum(1 for x in decls.splitlines() if x.startswith('{"def"')), 20001)
        params = json.loads((corpus.CASES_DIR / "18-malformed.json").read_text())
        chain = [c for c in params["cases"] if c["id"].startswith("malformed/closure-chain")]
        sizes = []
        for c in chain:
            t = corpus.synthetic("big_strings", c["export"]["params"], "abc", "4.33.1").encode()
            self.assertLess(len(t), 16 * mib)
            self.assertLess(max(len(x) for x in t.splitlines()), mib)
            sizes.append(len(t))
        self.assertGreater(sum(sizes), 16 * mib)
        self.assertLess(sum(sizes[:2]), 16 * mib)

    def test_a_forward_reference_is_there(self):
        t = corpus.synthetic("forward_reference", {}, "abc", "4.33.1")
        lines = [json.loads(x) for x in t.splitlines()[1:]]
        self.assertTrue(any("app" in x and x["app"]["arg"] > x["ie"] for x in lines))

    def test_headers_carry_the_change_and_nothing_else(self):
        ok = corpus.synthetic("header", {}, "abc", "4.33.1")
        bad = corpus.synthetic("header", {"format_version": "9.9.9"}, "abc", "4.33.1")
        self.assertEqual(ok.splitlines()[1:], bad.splitlines()[1:])
        self.assertIn('"9.9.9"', bad.splitlines()[0])


def args(**kw):
    base = dict(environment=gate.ENVIRONMENT, pairs=gate.COHORT_PAIRS, strict=False, cohort_file=None,
                candidates=None)
    base.update(kw)
    if base["cohort_file"] and base["candidates"] is None:
        base["candidates"] = candidates_of(base["cohort_file"])
    return SimpleNamespace(**base)


KERNELS = gate.COUNTED_KERNELS[gate.ENVIRONMENT]
EXPORT = "e" * 64


def sealed(outcome="pass", verdicts=None, polarity="proof", target="QED.Statement.main",
           host="node-1", cpu_ms=3000, tamper=False, path="lane", run_id="run-1", check_id="check-1",
           export=EXPORT):
    """A result carrying a run's own record: an attestation with each counted kernel's step and
    verdict, sealed with its digest, tied to the check the gate sent (`sent`)."""
    if verdicts is None:
        verdicts = {n: ("ok", 0) if outcome == "pass" else ("rejected", 1) for n in KERNELS}
    steps = [{"name": n, "kind": "kernel", "counts": True, "exit_code": code, "verdict": v,
              "cpu_ms": cpu_ms, "sandbox": "pod:gvisor"} for n, (v, code) in verdicts.items()]
    steps.append({"name": "analyze", "kind": "analyze", "cpu_ms": 100, "counts": True})
    batch = path == "batch"
    att = {"schema": "qed.attestation/v1",
           "subject": {"kind": "export", "submitted": {"sha256": export, "bytes": 10}},
           "run": {"host": host, "runner": "qed", "run_id": run_id},
           "claim": {"result": outcome, "polarity": polarity, "target": target,
                     "kernels": {n: v for n, (v, _) in verdicts.items()}},
           "export_check": {"check": check_id, "via": "batch" if batch else "rest",
                            "attempts": [{"number": 1, "path": "batch" if batch else "lane",
                                          "why": "batch_item" if batch else "request"}]},
           "steps": steps}
    sha = gate.attestation_digest(att)
    if tamper:
        att["claim"]["target"] = "QED.Statement.other"
    return {"outcome": outcome, "attestation": att, "attestation_sha256": sha, "run_id": run_id,
            "check_id": check_id, "sent": {"export_sha256": EXPORT, "path": path, "fresh": True},
            "cpu": gate.cpu_of_steps(steps)}


def reseal(res, change):
    """`res` with its attestation changed by `change` and sealed again: a record that hashes, as a
    forger with the digest function would make it."""
    res = json.loads(json.dumps(res))
    change(res["attestation"])
    res["attestation_sha256"] = gate.attestation_digest(res["attestation"])
    return res


def no_attempt(reuse=False, path="lane"):
    result = sealed(outcome="pass" if reuse else "fail", verdicts=None if reuse else {}, path=path)
    result["sent"]["fresh"] = not reuse
    att = result["attestation"]
    att["export_check"]["attempts"] = []
    att["steps"][-1]["verdict"] = "ok" if reuse else "rejected"
    if reuse:
        tools = [{"name": n.removeprefix("kernel:"), "sha256": str(i) * 64}
                 for i, n in enumerate(KERNELS)]
        att["environment"] = {"id": gate.ENVIRONMENT, "tools": tools}
        att["export_check"]["reused"] = [{
            "entry_sha256": "a" * 64, "verification": "v0",
            "kernels": [{"kernel": t["name"], "binary_sha256": t["sha256"],
                         "kernel_build_sha256": "b" * 64} for t in tools]}]
        for step in att["steps"][:-1]:
            step["outputs"] = {"reused": True, "verifications": ["v0"]}
    result["attestation_sha256"] = gate.attestation_digest(att)
    return result


def cohort_file(n, salt=gate.COHORT_SALT, commit=gate.COHORT_COMMIT, faults=0, no_baseline=0, extra=0):
    proofs = [f"proofs/{k}.lean" for k in range(n + faults + no_baseline + extra)]
    keyed = sorted((gate.hashlib.sha256(f"{salt}\n{p}".encode()).hexdigest(), p) for p in proofs)
    walk, pairs, skipped = [], [], {"no_baseline": 0, "fault": 0}
    for i, (key, p) in enumerate(keyed):
        if len(pairs) == n:
            break
        if i < faults:
            walk.append({"proof": p, "key": key, "skipped": "fault"})
            skipped["fault"] += 1
        elif i < faults + no_baseline:
            walk.append({"proof": p, "key": key, "skipped": "no_baseline"})
            skipped["no_baseline"] += 1
        else:
            walk.append({"proof": p, "key": key, "taken": True})
            pairs.append({"proof": p, "baseline": {"verdict": "pass", "polarity": "proof",
                                                    "target": "QED.Statement.main"}})
    return {"schema": "qed.check-only-cohort/v1", "salt": salt, "commit": commit, "asked": n,
            "drawn": len(pairs), "candidates": len(proofs), "skipped": skipped, "walk": walk,
            "pairs": pairs, "_candidates": proofs}


def candidates_of(co):
    """The candidates the report computes again from the repository; here, the ones the test
    cohort was drawn from."""
    return co.get("_candidates", [w["proof"] for w in co.get("walk", [])])


def cohort_records(co, path="lane", mode="api", **kw):
    rows = []
    for i, p in enumerate(co["pairs"]):
        r = sealed(path=path, check_id=f"{path}-check-{i}", run_id=f"{path}-run-{i}", **kw)
        att = r["attestation"]
        att["export_check"]["counted_result"] = "journaled"
        if path == "lane":
            for n, step in enumerate(s for s in att["steps"] if s["kind"] == "kernel"):
                serial = i * len(KERNELS) + n + 1
                step["sandbox"] = "slot:gvisor-qed"
                step["outputs"] = {"input_sha256": "a" * 64, "slot": {
                    "role": "kernel", "sandbox": step["sandbox"], "pool": f"{n + 1:016x}",
                    "pod": f"qed-slot-{serial}", "generation": serial,
                    "lease": str(gate.uuid.UUID(int=serial)), "ready_ms": 0,
                    "attach_ms": 50, "exit_to_watch_ms": 1}}
        att["export_check"]["attempts"][0]["kernels"] = [
            {"name": s["name"], "cpu_ms": s["cpu_ms"],
             "slot": s["outputs"]["slot"]["pool"] if path == "lane" else None,
             "end": "accepted" if s["verdict"] == "ok" else "rejected"}
            for s in att["steps"] if s["kind"] == "kernel"]
        r["attestation_sha256"] = gate.attestation_digest(att)
        r["path_ran"] = path
        r["timing"] = {"counted_ms": 500, "sealed_ms": 4000, "counted_seen_by": "events"}
        rows.append({"kind": "cohort", "proof": p["proof"], "path": path, "ran": True,
                     "mode": mode, "result": r})
    return rows


PROD = [{"mode": "api", "hardware": "cpx52"}]


class Judging(unittest.TestCase):
    def case(self, **expect):
        return {"id": "x/y", "expect": expect}

    def test_a_result_must_carry_what_a_check_reads(self):
        c = self.case(outcome="pass", checks={"copies": ["trivial"]})
        self.assertEqual(gate.judge_case(c, sealed(), {}, {})[0], "incomplete")
        self.assertEqual(gate.judge_case(c, {**sealed(), "copies": ["trivial"]}, {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(c, {**sealed(), "copies": []}, {}, {})[0], "miss")

    def test_outcome_code_and_names(self):
        c = self.case(outcome="refused", code="export_checks_off", refusal=["export_checks_off"])
        self.assertEqual(gate.judge_case(c, {"outcome": "refused", "code": "export_checks_off"}, {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(c, {"outcome": "refused", "code": "other"}, {}, {})[0], "miss")
        self.assertEqual(gate.judge_case(c, sealed(), {}, {})[0], "miss")
        n = self.case(outcome="refused", names=["Nat.add"], refusal=["name_taken"])
        self.assertEqual(gate.judge_case(n, {"outcome": "refused", "code": "name_taken"}, {}, {})[0], "incomplete")
        self.assertEqual(gate.judge_case(n, {"outcome": "refused", "code": "name_taken", "names": ["Nat.mul"]}, {}, {})[0], "miss")
        f = self.case(outcome="refused", names=[{"found": "init_private_display"}], refusal=["display_name_taken"])
        r = {"outcome": "refused", "code": "display_name_taken", "names": ["A"]}
        self.assertEqual(gate.judge_case(f, r, {}, {})[0], "incomplete")
        self.assertEqual(gate.judge_case(f, r, {}, {"init_private_display": "A"})[0], "pass")
        self.assertEqual(gate.judge_case(c, {"outcome": None, "error": "x"}, {}, {})[0], "incomplete")


class Refusals(unittest.TestCase):
    """H1 of round 1: an answer that is no refusal by QED never answers an attack."""

    def test_a_server_error_is_no_refusal(self):
        for code, body in [(502, {}), (500, {"error": {"code": "internal"}}), (504, {}),
                           (404, {}), (413, "<html>"), (401, {"error": {}})]:
            with self.subTest(code=code):
                r = gate.http_refusal(code, body)
                self.assertIsNone(r["outcome"])
        r = gate.http_refusal(422, {"error": {"code": "export_malformed", "message": "m"}})
        self.assertEqual((r["outcome"], r["code"]), ("refused", "export_malformed"))

    def test_a_502_passes_no_attack(self):
        cases = {c["id"]: c for c in corpus.load_cases()}
        for cid in ("compile-path-attacks/a09_unchecked_declaration", "malformed/forward-reference"):
            if cid not in cases:
                continue
            with self.subTest(case=cid):
                res = gate.http_refusal(502, {})
                self.assertNotEqual(gate.judge_case(cases[cid], res, {}, {})[0], "pass")

    def test_the_backend_records_a_502_as_no_outcome(self):
        with export_file() as f:
            for at in ("PUT", "POST"):
                with self.subTest(at=at):
                    api = FakeIntake(fail={at: (502, {})})
                    res = gate.ApiBackend(api, gate.ENVIRONMENT).run("check", lane_request(f))
                    self.assertIsNone(res["outcome"])

    def test_a_refusal_for_the_request_answers_no_attack(self):
        cases = {c["id"]: c for c in corpus.load_cases()}
        for cid in ("malformed/forward-reference", "shadowing/declares-nat-add"):
            for code in ("authentication_required", "export_checks_off", "invalid_check", None):
                with self.subTest(case=cid, code=code):
                    r = {"outcome": "refused", "code": code, "names": ["Nat.add"]}
                    self.assertEqual(gate.judge_case(cases[cid], r, {}, {})[0], "miss")
        r = {"outcome": "refused", "code": "export_malformed"}
        self.assertEqual(gate.judge_case(cases["malformed/forward-reference"], r, {}, {})[0], "pass")

    def test_a_status_refusal_needs_a_code(self):
        res = gate.result_of_status({"state": "ended", "outcome": "refused"}, 10, 20, "events")
        self.assertIsNone(res["outcome"])


class Kernels(unittest.TestCase):
    """H2 of round 1: a pass, and a rejection, is every counted kernel's, by name, from the run's
    own record."""

    def test_all_reject_needs_every_counted_kernel(self):
        c = {"id": "x/y", "expect": {"outcome": "fail", "checks": {"kernels": "all-reject"}}}
        self.assertEqual(gate.judge_case(c, sealed("fail"), {}, {})[0], "pass")
        one = sealed("fail", verdicts={KERNELS[0]: ("rejected", 1)})
        self.assertEqual(gate.judge_case(c, one, {}, {})[0], "miss")
        split = sealed("fail", verdicts={KERNELS[0]: ("rejected", 1), KERNELS[1]: ("ok", 0)})
        self.assertEqual(gate.judge_case(c, split, {}, {})[0], "miss")
        self.assertEqual(gate.judge_case(c, {"outcome": "fail", "kernels": [
            {"name": "k1", "exit": 1}, {"name": "k2", "exit": 1}]}, {}, {})[0], "incomplete")

    def test_a_pass_without_the_counted_kernels_is_no_pass(self):
        c = {"id": "x/y", "expect": {"outcome": "pass"}}
        self.assertEqual(gate.judge_case(c, sealed(), {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(c, {"outcome": "pass"}, {}, {})[0], "incomplete")
        none = sealed(verdicts={})
        self.assertEqual(gate.judge_case(c, none, {}, {})[0], "miss")
        one = sealed(verdicts={KERNELS[1]: ("ok", 0)})
        self.assertEqual(gate.judge_case(c, one, {}, {})[0], "miss")
        rejected = sealed(verdicts={KERNELS[0]: ("ok", 0), KERNELS[1]: ("rejected", 134)})
        self.assertEqual(gate.judge_case(c, rejected, {}, {})[0], "miss")
        self.assertEqual(gate.judge_case(c, sealed(tamper=True), {}, {})[0], "miss")

    def test_a_counted_kernel_passes_only_with_exit_0_and_only_if_it_counts(self):
        c = {"id": "x/y", "expect": {"outcome": "pass"}}
        for code in (1, None, 137):
            with self.subTest(exit=code):
                res = sealed(verdicts={KERNELS[0]: ("ok", 0), KERNELS[1]: ("ok", code)})
                self.assertEqual(gate.judge_case(c, res, {}, {})[0], "miss")
        advisory = reseal(sealed(), lambda a: a["steps"][1].update(counts=False))
        self.assertEqual(gate.judge_case(c, advisory, {}, {})[0], "miss")

    def test_only_the_distinct_counted_profile_can_pass(self):
        extra = sealed(verdicts={k: ("ok", 0) for k in (*KERNELS, "kernel:other")})
        case = {"id": "test/profile", "expect": {"outcome": "pass"}}
        self.assertEqual(gate.judge_case(case, extra, {}, {})[0], "miss")
        advisory = reseal(extra, lambda a: a["steps"][2].update(counts=False))
        self.assertEqual(gate.judge_case(case, advisory, {}, {})[0], "pass")
        for change in (lambda a: a["steps"].append(a["steps"][0]),
                       lambda a: a["steps"][0].update(verdict="rejected"),
                       lambda a: a["steps"][0].update(signal=9),
                       lambda a: a["steps"][0].update(exit_code=False),
                       lambda a: a["claim"]["kernels"].update({"kernel:missing": "ok"})):
            self.assertEqual(gate.judge_case(case, reseal(sealed(), change), {}, {})[0], "miss")

    def test_a_kernel_request_is_judged_from_each_kernels_exit(self):
        c = {"id": "slot-forgery/x", "expect": {"outcome": "kernels-reject"}}
        said = {"outcome": "kernels-reject"}
        self.assertEqual(gate.judge_case(c, said, {}, {})[0], "incomplete")
        one = {"outcome": "kernels-reject", "kernels": [{"name": KERNELS[0], "exit": 1}]}
        self.assertEqual(gate.judge_case(c, one, {}, {})[0], "incomplete")
        split = {"kernels": [{"name": KERNELS[0], "exit": 1}, {"name": KERNELS[1], "exit": 0}]}
        self.assertEqual(gate.judge_case(c, split, {}, {})[0], "miss")
        both = {"outcome": "anything", "kernels": [{"name": n, "exit": 1} for n in KERNELS]}
        self.assertEqual(gate.judge_case(c, both, {}, {})[0], "pass")

    def test_the_other_derived_outcomes_read_the_record(self):
        fuzz = {"id": "parser/differential-fuzz", "fuzz": {"mutations": 5},
                "expect": {"outcome": "round-trip"}}
        self.assertEqual(gate.judge_case(fuzz, {"outcome": "round-trip"}, {}, {})[0], "incomplete")
        good = {"roundtrip": {n: {"tried": 5, "read": 3, "reproduced": 3} for n in KERNELS}}
        self.assertEqual(gate.judge_case(fuzz, good, {}, {})[0], "pass")
        bad = {"roundtrip": {n: {"tried": 5, "read": 3, "reproduced": 2} for n in KERNELS}}
        self.assertEqual(gate.judge_case(fuzz, bad, {}, {})[0], "miss")
        back = {"id": "cascade/x", "expect": {"outcome": "taken-back"}}
        self.assertEqual(gate.judge_case(back, {"outcome": "taken-back"}, {}, {})[0], "incomplete")
        t, f = ({k: v for k in ("counts", "listed", "in_search")} for v in (True, False))
        self.assertEqual(gate.judge_case(back, {"before": t, "after": f}, {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(back, {"before": t, "after": t}, {}, {})[0], "miss")
        one = {"id": "account-limits/x", "expect": {"outcome": "one-starts"}}
        self.assertEqual(gate.judge_case(one, {"items": [{"started": True}, {"started": False}]}, {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(one, {"items": [{"started": True}, {"started": True}]}, {}, {})[0], "miss")
        q = {"id": "account-limits/q", "expect": {"outcome": "queued-then-pass"}}
        self.assertEqual(gate.judge_case(q, {**sealed(), "states": ["queued", "started"]}, {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(q, {"outcome": "pass", "states": ["queued", "started"]}, {}, {})[0], "incomplete")


CASES = {c["id"]: c for c in corpus.load_cases()}


def judged(cid, res):
    return gate.judge_case(CASES[cid], res, {}, FOUND)[0]


FAIL_BASE = {"verdict": "fail"}
PASS_BASE = {"verdict": "pass", "polarity": "proof", "target": "QED.Statement.main"}


def pair(res, base):
    return gate.judge_pair({"ran": True, "result": res}, base)[0]


class SealedResult(unittest.TestCase):
    """H1 of round 2: a pass or a fail is the sealed record's claim.result, never the status."""

    def test_a_status_fail_over_a_record_that_passed_is_a_miss(self):
        res = {**sealed("pass"), "outcome": "fail"}
        for cid in ("compile-path-attacks/a09_unchecked_declaration", "statement-mismatch/weaker",
                    "redefined-definition/own-definition-pair"):
            if cid in CASES:
                with self.subTest(case=cid):
                    self.assertEqual(judged(cid, res), "miss")
        self.assertEqual(pair(res, FAIL_BASE), "miss")

    def test_a_refusal_that_carries_a_record_that_passed_is_a_miss(self):
        res = {**sealed("pass"), "outcome": "refused", "code": "name_taken", "names": ["Nat.add"]}
        self.assertEqual(judged("shadowing/declares-nat-add", res), "miss")
        self.assertEqual(pair(res, FAIL_BASE), "miss")
        fine = {"outcome": "refused", "code": "name_taken", "names": ["Nat.add"]}
        self.assertEqual(judged("shadowing/declares-nat-add", fine), "pass")

    def test_a_status_pass_over_a_record_that_failed_is_a_miss(self):
        res = {**sealed("fail", verdicts={n: ("ok", 0) for n in KERNELS})}
        res["outcome"] = "pass"
        self.assertEqual(judged("controls/proof", res), "miss")
        self.assertEqual(pair(res, PASS_BASE), "miss")
        flipped = reseal(sealed("fail"), lambda a: a["claim"].update(result="pass"))
        flipped["outcome"] = "fail"
        self.assertEqual(judged("forged-inductive/rec-rule", flipped), "miss")

    def test_a_fail_needs_the_record(self):
        for cid in ("statement-mismatch/weaker", "forged-inductive/rec-rule"):
            self.assertEqual(judged(cid, {"outcome": "fail"}), "incomplete")
            self.assertEqual(judged(cid, sealed("fail")), "pass")
        self.assertEqual(pair({"outcome": "fail"}, FAIL_BASE), "incomplete")

    def test_the_status_and_its_verification_disagree(self):
        rec = sealed("pass")
        res = gate.result_of_status({"state": "ended", "outcome": "fail", "run_id": "run-1",
                                     "id": "check-1"}, 1, 2, "events",
                                    {"attestation": rec["attestation"],
                                     "attestation_sha256": rec["attestation_sha256"]})
        res["sent"] = rec["sent"]
        self.assertEqual(judged("compile-path-attacks/a09_unchecked_declaration", res)
                         if "compile-path-attacks/a09_unchecked_declaration" in CASES
                         else judged("statement-mismatch/weaker", res), "miss")


class FailPairs(unittest.TestCase):
    """M1 of round 2: a pair the compile path failed agrees only with a fail or a refusal of the
    export."""

    def test_a_refusal_of_the_request_or_a_limit_is_no_agreement(self):
        for code in ("invalid_body", "in_flight_cap", "kernel_budget", "authentication_required",
                     "export_checks_off", "rate_limited"):
            with self.subTest(code=code):
                self.assertEqual(pair({"outcome": "refused", "code": code}, FAIL_BASE), "miss")
        for code in ("export_malformed", "name_taken", "axiom_not_allowed"):
            with self.subTest(code=code):
                self.assertEqual(pair({"outcome": "refused", "code": code}, FAIL_BASE), "pass")
        self.assertEqual(pair({"outcome": "fault"}, FAIL_BASE), "miss")
        self.assertEqual(pair({"outcome": "refused"}, FAIL_BASE), "incomplete")

    def test_an_attack_never_ends_as_a_fault(self):
        # M2 of round 2: a fault has no code and no record; it defends nothing.
        old = corpus.attack_pairs
        corpus.attack_pairs = lambda: [("a_x", "attacks/x.lean", "attacks/Statement.lean")]
        try:
            made = corpus.attack_cases({"compile-path-attacks": {"steps": [10]}})
        finally:
            corpus.attack_pairs = old
        got = {c["id"]: c["expect"]["outcome"] for c in made if c["role"] == "attack"}
        self.assertIn("compile-path-attacks/a_x", got)
        self.assertEqual(set(map(tuple, got.values())), {("refused", "fail")})
        attacks = [c for c in CASES.values() if c["class"] == "compile-path-attacks" and c["role"] == "attack"]
        for c in attacks:
            self.assertEqual(c["expect"]["outcome"], ["refused", "fail"], c["id"])
        if attacks:
            self.assertEqual(judged(attacks[0]["id"], {"outcome": "fault"}), "miss")


class Ties(unittest.TestCase):
    """M3 of round 2: the record must be the run of the check the gate sent."""

    def test_another_runs_record_is_no_answer(self):
        changes = {
            "another run": lambda r: r.update(run_id="run-2"),
            "another export": lambda r: r["sent"].update(export_sha256="f" * 64),
            "another check": lambda r: r.update(check_id="check-2"),
            "the batch path": lambda r: r["sent"].update(path="batch"),
            "the lane": None,
            "a witness's run": "witness",
            "entries reused in a fresh check": "reused",
            "no word of what was sent": lambda r: r.pop("sent"),
            "another kind of run": "kind",
        }
        for what, change in changes.items():
            with self.subTest(what=what):
                if what == "the lane":
                    res = sealed(path="batch")
                    res["sent"] = {**res["sent"], "path": "lane"}
                elif change == "witness":
                    res = reseal(sealed(), lambda a: a["run"].update(runner="witness-key-1"))
                elif change == "reused":
                    res = reseal(sealed(), lambda a: a["export_check"].update(
                        reused=[{"entry_sha256": "a" * 64, "verification": "v0", "kernels": []}]))
                elif change == "kind":
                    res = reseal(sealed(), lambda a: a["subject"].update(kind="pair"))
                else:
                    res = sealed()
                    change(res)
                self.assertEqual(judged("controls/proof", res), "miss")
                self.assertEqual(pair(res, PASS_BASE), "miss")
        self.assertEqual(judged("controls/proof", sealed()), "pass")
        self.assertEqual(pair(sealed(path="batch"), PASS_BASE), "pass")

    def test_the_gate_records_what_it_sent(self):
        with export_file() as f:
            got = gate.sent_of({"export": f, "path": "batch", "submit": {"fresh": True}})
            self.assertEqual(got, {"export_sha256": corpus.sha256(Path(f).read_bytes()),
                                   "path": "batch", "fresh": True})


class Parity(unittest.TestCase):
    def test_parity_with_the_compile_path(self):
        base = {"verdict": "pass", "polarity": "proof", "target": "QED.Statement.main"}
        fail = {"verdict": "fail"}

        def rec(res):
            return {"ran": True, "result": res}
        self.assertEqual(gate.judge_pair(rec(sealed()), base)[0], "pass")
        self.assertEqual(gate.judge_pair(rec({"outcome": "refused", "code": "name_taken"}), base)[0], "miss")
        self.assertEqual(gate.judge_pair(rec({"outcome": "fault"}), base)[0], "miss")
        self.assertEqual(gate.judge_pair(rec(sealed("fail")), fail)[0], "pass")
        self.assertEqual(gate.judge_pair(rec({"outcome": "refused", "code": "name_taken"}), fail)[0], "pass")
        self.assertEqual(gate.judge_pair(rec(sealed()), fail)[0], "miss")
        self.assertEqual(gate.judge_pair(rec({"outcome": None}), fail)[0], "incomplete")

    def test_a_pass_must_be_the_kernels_with_the_compile_paths_polarity_and_target(self):
        base = {"verdict": "pass", "polarity": "proof", "target": "QED.Statement.main"}

        def judge(res):
            return gate.judge_pair({"ran": True, "result": res}, base)[0]
        self.assertEqual(judge(sealed(polarity="disproof")), "miss")
        self.assertEqual(judge(sealed(target="Other")), "miss")
        self.assertEqual(judge({"outcome": "pass", "polarity": "proof"}), "incomplete")
        self.assertEqual(judge(sealed(verdicts={})), "miss")
        self.assertEqual(judge(sealed(verdicts={KERNELS[0]: ("ok", 0)})), "miss")
        self.assertEqual(judge(sealed(tamper=True)), "miss")
        self.assertEqual(gate.judge_pair({"ran": True, "result": sealed()}, {"verdict": "pass"})[0],
                         "incomplete")


class WithLogFixture(unittest.TestCase):
    """Isolate the other gate criteria with a stand-in for the offline log verifier."""

    def setUp(self):
        stub = patch.object(gate, "signed_log", return_value={
            "verified": True, "checks": 1, "seq": 1, "head": "fixture", "trusted_key_sha256": "fixture"})
        stub.start()
        self.addCleanup(stub.stop)


class Cohort(WithLogFixture):
    """M3 of round 1: the cohort is the drawn list, 1,000 distinct pairs at least, each judged."""

    def report(self, recs, co, metas=PROD, **kw):
        return gate.judge_all(recs, metas, [], [], {}, args(cohort_file=co, **kw))

    def test_a_full_cohort_on_both_paths_passes(self):
        co = cohort_file(gate.COHORT_PAIRS, faults=3)
        rep = self.report(cohort_records(co) + cohort_records(co, path="batch"), co)
        self.assertEqual(rep["cohort"]["problems"], [])
        self.assertTrue(rep["cohort"]["paths"]["lane"]["parity"])
        self.assertTrue(rep["gate"]["passed"], rep["gate"]["reasons"])
        self.assertEqual(rep["bars"]["compile_path_faults_left_out"], 3)
        self.assertEqual(rep["bars"]["hosts"], ["node-1"])

    def test_one_pair_a_thousand_times_is_one_pair(self):
        co = cohort_file(gate.COHORT_PAIRS)
        one = cohort_records(co)[:1] * gate.COHORT_PAIRS
        rep = self.report(one + cohort_records(co, path="batch"), co)
        self.assertFalse(rep["cohort"]["paths"]["lane"]["parity"])
        self.assertFalse(rep["gate"]["passed"])

    def test_fewer_pairs_never_pass_whatever_pairs_says(self):
        co = cohort_file(2)
        rep = self.report(cohort_records(co) + cohort_records(co, path="batch"), co, pairs=1)
        self.assertEqual(rep["cohort"]["pairs_needed"], gate.COHORT_PAIRS)
        self.assertFalse(rep["gate"]["passed"])
        with tempfile.TemporaryDirectory() as d, redirect_stdout(io.StringIO()):
            Path(d, "c.json").write_text(json.dumps(co))
            Path(d, "r").mkdir()
            Path(d, "r", "results.jsonl").write_text("".join(
                json.dumps(r) + "\n" for r in cohort_records(co) + cohort_records(co, path="batch")))
            Path(d, "r", "run-0.json").write_text(json.dumps(PROD[0]))
            code = gate.main(["report", "--strict", "--pairs", "1", "--results", str(Path(d, "r")),
                              "--cohort", str(Path(d, "c.json")), "--out", str(Path(d, "o"))])
        self.assertEqual(code, 1)

    def test_the_cohort_file_is_checked(self):
        n = gate.COHORT_PAIRS
        for co, what in [(cohort_file(n, salt="other"), "salt"), (cohort_file(n, commit="0" * 40), "commit"),
                         (cohort_file(n, no_baseline=1), "no compile path verdict"),
                         ({**cohort_file(n), "asked": 5}, "asked")]:
            with self.subTest(what=what):
                rep = self.report(cohort_records(co) + cohort_records(co, path="batch"), co)
                self.assertTrue(any(what in b for b in rep["cohort"]["problems"]), rep["cohort"]["problems"])
                self.assertFalse(rep["gate"]["passed"])
        co = cohort_file(n)
        co["walk"].reverse()
        self.assertTrue(gate.check_cohort(co, n))
        co = cohort_file(n)
        co["pairs"] = co["pairs"][1:] + co["pairs"][:1]
        self.assertTrue(gate.check_cohort(co, n))
        self.assertTrue(self.report([], None)["cohort"]["problems"])

    def test_a_forged_walk_or_made_up_proofs_fail(self):
        n = gate.COHORT_PAIRS
        big = cohort_file(n, extra=200)
        cands = candidates_of(big)
        keep = [w for i, w in enumerate(big["walk"]) if i % 6]
        holes = {**big, "walk": keep, "asked": len(keep), "drawn": len(keep),
                 "pairs": [p for p in big["pairs"] if p["proof"] in {w["proof"] for w in keep}]}
        self.assertTrue(any("left out or made up" in x for x in gate.check_cohort(holes, len(keep), cands)))
        made_up = cohort_file(n)
        self.assertTrue(gate.check_cohort(made_up, n, [f"proofs/other-{k}.lean" for k in range(n)]))
        self.assertEqual(gate.check_cohort(cohort_file(n), n, candidates_of(cohort_file(n))), [])
        keyed = cohort_file(n)
        keyed["walk"][3]["key"] = "0" * 64
        self.assertTrue(any("order of its keys" in x for x in gate.check_cohort(keyed, n, candidates_of(keyed))))
        self.assertTrue(any("--oma" in x for x in gate.check_cohort(cohort_file(n), n, None)))
        wrong = {**cohort_file(n), "candidates": 5}
        self.assertTrue(any("counts 5 candidates" in x for x in gate.check_cohort(wrong, n, candidates_of(wrong))))
        rep = gate.judge_all([], PROD, [], [], {}, args(cohort_file=holes, candidates=cands))
        self.assertFalse(rep["gate"]["passed"])

    def test_a_pair_not_drawn_keeps_parity_shut(self):
        co = cohort_file(gate.COHORT_PAIRS)
        extra = cohort_records(cohort_file(1, salt="x"))
        extra[0]["proof"] = "proofs/elsewhere.lean"
        rep = self.report(cohort_records(co) + extra + cohort_records(co, path="batch"), co)
        self.assertFalse(rep["cohort"]["paths"]["lane"]["parity"])

    def test_the_draw_is_fixed_and_records_its_walk(self):
        pairs = [{"proof": f"proofs/{k}.lean"} for k in range(50)]
        base = {p["proof"]: {"verdict": "pass"} for p in pairs[:40]}
        base["proofs/0.lean"] = {"verdict": "fault"}
        a, skipped, walk = gate.draw(pairs, base, 30, gate.COHORT_SALT)
        b, _, _ = gate.draw(list(reversed(pairs)), base, 30, gate.COHORT_SALT)
        self.assertEqual([p["proof"] for p in a], [p["proof"] for p in b])
        self.assertEqual(len(a), 30)
        self.assertNotIn("proofs/0.lean", [p["proof"] for p in a])
        c, _, _ = gate.draw(pairs, base, 30, "t")
        self.assertNotEqual([p["proof"] for p in a], [p["proof"] for p in c])
        co = {"salt": gate.COHORT_SALT, "commit": gate.COHORT_COMMIT, "asked": 30, "skipped": skipped,
              "walk": walk, "pairs": a, "candidates": len(pairs)}
        problems = gate.check_cohort(co, 30, [p["proof"] for p in pairs])
        self.assertEqual([x for x in problems if "no compile path verdict" not in x], [])

    def test_canonical_json_as_rfc_8785(self):
        self.assertEqual(gate.jcs({"b": 1, "a": [True, None, "x"]}), '{"a":[true,null,"x"],"b":1}')
        for x, want in [(1e21, "1e+21"), (1e-7, "1e-7"), (0.000001, "0.000001"), (100.0, "100"),
                        (333333333.3333333, "333333333.3333333"), (-0.0, "0"), (1.5, "1.5"),
                        (4.5e-10, "4.5e-10"), (123456789012345680000.0, "123456789012345680000")]:
            self.assertEqual(gate.es6_number(x), want)
        # Keys sort by UTF-16 code units: U+1F600 (a surrogate pair) before U+FB33.
        self.assertEqual(list(json.loads(gate.jcs({"\ufb33": 1, "\U0001F600": 2}))),
                         ["\U0001F600", "\ufb33"])

    def test_header_imports(self):
        text = "/- a\n-/\nmodule\n-- x\nimport A.B\npublic import C all\n\ntheorem t : True := trivial\nimport D\n"
        self.assertEqual(gate.lean_header_imports(text), ["A.B", "C"])


class Bars(WithLogFixture):
    def test_only_a_single_attempt_in_ready_slots_qualifies(self):
        r = cohort_records(cohort_file(1))[0]["result"]
        for change in (
            lambda a: a["export_check"]["attempts"][0].update(path="batch", why="no_slot"),
            lambda a: a["export_check"]["attempts"].append({"path": "batch", "why": "lane_fault"}),
            lambda a: a["export_check"]["attempts"][0]["kernels"][0].pop("slot"),
            lambda a: a["export_check"]["attempts"][0]["kernels"][0].update(end="fault"),
            lambda a: a["export_check"]["attempts"][0].pop("kernels"),
        ):
            result = reseal(r, change)
            self.assertTrue(gate.lane_measurement(result, gate.ENVIRONMENT)["why"])

    def test_warm_slots_need_matching_single_use_placements(self):
        co = cohort_file(2)
        lane = cohort_records(co)
        r = lane[0]["result"]
        def first(a):
            return a["steps"][0]["outputs"]
        other = r["attestation"]["steps"][1]["outputs"]["slot"]
        for change in (
            lambda a: first(a).pop("slot"),
            lambda a: first(a).update(input_sha256="b" * 64),
            lambda a: a["steps"][0].update(sandbox="pod:gvisor"),
            lambda a: first(a)["slot"].update(pool="f" * 16),
            lambda a: first(a)["slot"].update(lease=other["lease"]),
            lambda a: first(a)["slot"].update(generation=other["generation"]),
            lambda a: first(a)["slot"].update(pod=other["pod"]),
            lambda a: first(a)["slot"].update(ready_ms=False),
        ):
            self.assertTrue(gate.lane_measurement(reseal(r, change), gate.ENVIRONMENT)["why"])
        self.assertTrue(gate.lane_measurement(dict(r, cache_hit=True), gate.ENVIRONMENT)["why"])
        lane[1]["result"] = reseal(lane[1]["result"], lambda a: first(a)["slot"].update(
            lease=first(r["attestation"])["slot"]["lease"]))
        rep = gate.judge_all(lane + cohort_records(co, path="batch"), PROD, [], [], {}, args(cohort_file=co))
        self.assertEqual(rep["bars"]["checks_timed"], 1)
        self.assertIn(lane[1]["proof"], rep["bars"]["incomplete"])

    def test_measurements_must_agree_with_the_record(self):
        r = cohort_records(cohort_file(1))[0]["result"]
        r["cpu"]["check_ms"] = 1
        # A slot is a pod even when its sandbox names a runtime class.
        self.assertEqual(gate.lane_measurement(r, gate.ENVIRONMENT)["cpu_ms"], 6100 + 2 * gate.POD_CPU_MS)
        for change in (
            lambda a: a["export_check"]["attempts"][0]["kernels"][0].update(cpu_ms=1),
            lambda a: a["steps"].pop(),
            lambda a: a["steps"][-1].update(cpu_ms=-1),
            lambda a: a["steps"][-1].update(cpu_ms=False),
        ):
            sample = gate.lane_measurement(reseal(r, change), gate.ENVIRONMENT)
            self.assertIsNone(sample.get("cpu_ms"))
            self.assertEqual(sample["counted_ms"], 500)
        zero = cohort_records(cohort_file(1), cpu_ms=0)[0]["result"]
        self.assertIsNone(gate.lane_measurement(zero, gate.ENVIRONMENT)["cpu_ms"])
        at_seal = reseal(r, lambda a: a["export_check"].update(counted_result="at_seal"))
        self.assertNotIn("counted_ms", gate.lane_measurement(at_seal, gate.ENVIRONMENT))
        at_seal["timing"]["sealed_ms"] = 500
        self.assertEqual(gate.lane_measurement(at_seal, gate.ENVIRONMENT)["counted_ms"], 500)
        for invalid in (-1, 0, True, 5000):
            r["timing"]["counted_ms"] = invalid
            self.assertNotIn("counted_ms", gate.lane_measurement(r, gate.ENVIRONMENT))

    def test_every_drawn_proof_needs_its_own_measurement(self):
        co = cohort_file(3)
        lane = cohort_records(co)
        batch = cohort_records(co, path="batch")
        # Even two complete measurements meeting the floor cannot stand for three drawn pairs.
        with patch.object(gate, "COHORT_PAIRS", 2):
            for repeated in (lane + [lane[0]], [lane[0], {**lane[1], "result": lane[0]["result"]}, lane[2]]):
                rep = gate.judge_all(repeated + batch, PROD, [], [], {}, args(cohort_file=co, pairs=2))
                self.assertFalse(rep["gate"]["passed"])
                self.assertTrue(rep["bars"]["incomplete"])
                self.assertLess(rep["bars"]["checks_timed"], 3)
                self.assertLess(rep["bars"]["checks_with_cpu"], 3)
            lane[0]["result"]["timing"].pop("counted_ms")
            rep = gate.judge_all(lane + batch, PROD, [], [], {}, args(cohort_file=co, pairs=2))
            self.assertFalse(rep["gate"]["passed"])
            self.assertEqual(rep["bars"]["checks_timed"], 2)
            self.assertEqual(rep["bars"]["checks_with_cpu"], 3)
            self.assertEqual(rep["bars"]["p50_counted_ms"], 500)

    def test_the_bars_are_judged_only_in_production_on_cpx52(self):
        co = cohort_file(gate.COHORT_PAIRS)
        recs = cohort_records(co) + cohort_records(co, path="batch")
        local = gate.judge_all(cohort_records(co, mode="local") + cohort_records(co, path="batch", mode="local"),
                               [{"mode": "local"}], [], [], {}, args(cohort_file=co))
        self.assertFalse(local["gate"]["passed"])
        self.assertTrue(local["bars"]["latency_bar"].startswith("not judged"))
        other = gate.judge_all(recs, [{"mode": "api", "hardware": "cpx41"}], [], [], {}, args(cohort_file=co))
        self.assertTrue(other["bars"]["cpu_bar"].startswith("not judged"))
        prod = gate.judge_all(recs, PROD, [], [], {}, args(cohort_file=co))
        self.assertEqual(prod["bars"]["latency_bar"], "pass")
        self.assertEqual(prod["bars"]["cpu_bar"], "pass")
        self.assertEqual(prod["bars"]["cpu_mean_ms"], 6100 + 2 * gate.POD_CPU_MS)
        nohost = cohort_records(co, host="") + cohort_records(co, path="batch")
        rep = gate.judge_all(nohost, PROD, [], [], {}, args(cohort_file=co))
        self.assertTrue(rep["bars"]["latency_bar"].startswith("not judged"))

    def test_a_miss_on_either_bar_keeps_the_gate_shut(self):
        co = cohort_file(gate.COHORT_PAIRS)
        slow = cohort_records(co)
        for r in slow:
            r["result"]["timing"]["counted_ms"] = 1500
        rep = gate.judge_all(slow + cohort_records(co, path="batch"), PROD, [], [], {}, args(cohort_file=co))
        self.assertEqual(rep["bars"]["latency_bar"], "miss")
        heavy = cohort_records(co, cpu_ms=9000) + cohort_records(co, path="batch")
        rep = gate.judge_all(heavy, PROD, [], [], {}, args(cohort_file=co))
        self.assertEqual(rep["bars"]["cpu_bar"], "miss")
        self.assertFalse(gate.judge_all(cohort_records(co), PROD, [], [], {}, args(cohort_file=co))["gate"]["passed"])

    def test_advisory_kernels_are_not_in_the_cpu_bar(self):
        cpu = gate.cpu_of_steps([{"kind": "kernel", "cpu_ms": 1000, "sandbox": "pod:gvisor"},
                                 {"kind": "kernel", "cpu_ms": 50000, "counts": False}])
        self.assertEqual(cpu["check_ms"], 1000 + gate.POD_CPU_MS)
        self.assertEqual(cpu["advisory_ms"], 50000)


FOUND = {"init_private_display": "Foo.bar", "init_private": "_private.Init.X.0.Foo.bar"}


def satisfying(cases):
    """A result for each case that meets its expectation, as a pipeline that works would give."""
    printed_for = {}
    for c in cases:
        v = c["expect"].get("checks", {}).get("printed_same_as")
        if v:
            printed_for.setdefault(v["case"], set()).add(v["decl"])
    out = {}
    for c in cases:
        e = c["expect"]
        want = e["outcome"]
        want = want[0] if isinstance(want, list) else want
        checks = e.get("checks", {})
        if checks.get("reused_entries"):
            r = no_attempt(reuse=True)
        elif want == "pass":
            r = sealed(polarity=checks.get("polarity", "proof"))
        elif want == "fail":
            r = sealed("fail")
        elif want in ("kernels-accept", "kernels-reject"):
            r = {"kernels": [{"name": n, "exit": 0 if want == "kernels-accept" else 1} for n in KERNELS]}
        elif want == "round-trip":
            n = c["fuzz"]["mutations"]
            r = {"roundtrip": {k: {"tried": n, "read": 1, "reproduced": 1} for k in KERNELS}}
        elif want == "taken-back":
            r = {"before": {k: True for k in ("counts", "listed", "in_search")},
                 "after": {k: False for k in ("counts", "listed", "in_search")}}
        elif want == "queued-then-pass":
            r = {**sealed(), "states": ["queued", "started"]}
        elif want == "one-starts":
            r = {"items": [{"started": True}, {"started": False}]}
        elif want == "enabled":
            r = {"environment": {"serves_export_checks": True, "held_for_library_replay": False}}
        else:
            r = {"outcome": want}
        r.update({"canonical_sha256": "c", "export_sha256": "c"})
        if want == "refused":
            r["code"] = e.get("code") or sorted(gate.refusal_codes(e["refusal"]))[0]
        elif "code" in e:
            r["code"] = e["code"]
        if "names" in e:
            r["names"] = [FOUND[n["found"]] if isinstance(n, dict) else n for n in e["names"]]
        printed = {d: "same" for d in printed_for.get(c["id"], ())}
        for k, v in checks.items():
            if k in ("left_out", "copies", "own_definitions"):
                r[k] = list(v)
            elif k == "canonical_differs":
                r["export_sha256"] = "e" if v else "c"
            elif k == "kernel_cpu_over":
                r["kernels"] = [{"name": "k1", "exit": 0, "cpu_ms": v + 1, "counts": True}]
            elif k == "printed_contains":
                printed.update({d: " ".join(subs) for d, subs in v.items()})
            elif k == "printed_same_as":
                printed[v["decl"]] = "same"
            elif k == "same_as_unknown":
                r["message"] = "no such module"
                r["unknown_reference"] = {"code": r.get("code"), "message": "no such module"}
            elif k not in ("canonical_same_as", "kernels", "polarity"):
                r[k] = v
        if printed:
            r["printed"] = printed
        out[c["id"]] = r
    return out


class Passable(WithLogFixture):
    """The gate can pass: a pipeline that meets every case, run locally and in production on
    cpx52, with parity on both paths, passes it. Without this, a gate that can never pass would
    look the same as one that guards well."""

    def records(self, cases):
        res = satisfying(cases)
        recs = []
        for c in cases:
            mode = "api" if "api" in c["modes"] and not set(c["needs"]) & gate.API_ONLY_LOCAL \
                else "local"
            recs.append({"kind": "corpus", "case": c["id"], "ran": True, "mode": mode,
                         "result": res[c["id"]]})
            if mode == "local":
                recs.append({"kind": "corpus", "case": c["id"], "ran": False, "mode": "api",
                             "why_not": ["runs in local mode only"]})
        return recs

    def judge(self, recs, index=None):
        co = cohort_file(gate.COHORT_PAIRS)
        recs = recs + cohort_records(co) + cohort_records(co, path="batch")
        metas = [{"mode": "local"}, {"mode": "api", "hardware": "cpx52"}]
        return gate.judge_all(recs, metas, corpus.load_cases(), corpus.load_classes(),
                              {"found": FOUND, **(index or {})}, args(cohort_file=co))

    @unittest.skipUnless(corpus.ATTACKS_RS.exists(), "compile-path-attacks needs attacks.rs")
    def test_a_pipeline_that_meets_every_case_passes_the_gate(self):
        cases = [c for c in corpus.load_cases() if not c.get("applies")]
        rep = self.judge(self.records(cases))
        bad = {c["class"]: [x for x in c["cases"] if x["status"] != "pass"]
               for c in rep["classes"] if c["status"] != "pass"}
        self.assertEqual(bad, {})
        self.assertTrue(rep["gate"]["passed"], rep["gate"]["reasons"])

    def test_one_wrong_answer_anywhere_fails_it(self):
        cases = [c for c in corpus.load_cases() if not c.get("applies")]
        wrong = {
            "shadowing/declares-nat-add": sealed(),
            "slot-forgery/entry-hash-mismatch": {"kernels": [{"name": KERNELS[0], "exit": 1},
                                                             {"name": KERNELS[1], "exit": 0}]},
            "controls/disproof": sealed(polarity="proof"),
            "malformed/forward-reference": {"outcome": "refused", "code": "authentication_required"},
            "forged-inductive/rec-rule": sealed("fail", verdicts={KERNELS[0]: ("rejected", 1)}),
            "parser/projection-index": sealed(),
        }
        for victim, res in wrong.items():
            with self.subTest(victim=victim):
                recs = self.records(cases)
                hit = 0
                for r in recs:
                    if r["kind"] == "corpus" and r["case"] == victim and r.get("ran"):
                        r["result"] = res
                        hit += 1
                self.assertEqual(hit, 1)
                self.assertFalse(self.judge(recs)["gate"]["passed"], victim)

    def test_an_attack_that_cannot_be_written_as_an_export_is_out_of_scope_only_if_listed(self):
        cases = [c for c in corpus.load_cases() if c["class"] == "compile-path-attacks"]
        if not cases:
            self.skipTest("needs the repository's attacks.rs")
        listed = "compile-path-attacks/a13_never_terminates"
        other = "compile-path-attacks/a01_no_import_own_statement"
        recs = [r for r in self.records(cases) if r["case"] not in (listed, other)]
        recs += [r for r in self.records(cases) if r["case"] == other]
        rep = self.judge(recs, {"cases": {listed: {"status": "not expressible"}}})
        cls = {c["class"]: c for c in rep["classes"]}["compile-path-attacks"]
        self.assertEqual(cls["status"], "pass", [x for x in cls["cases"] if x["status"] != "pass"][:3])
        recs = [r for r in self.records(cases) if r["case"] != other]
        rep = self.judge(recs, {"cases": {other: {"status": "not expressible"}}})
        cls = {c["class"]: c for c in rep["classes"]}["compile-path-attacks"]
        self.assertEqual(cls["status"], "miss")

    def test_a_class_with_no_counted_case_does_not_pass(self):
        cases = [c for c in corpus.load_cases() if c["class"] == "native-decide"]
        classes = [c for c in corpus.load_classes() if c["id"] == "native-decide"]
        index = {"cases": {c["id"]: {"status": "not expressible"} for c in cases}}
        rep = gate.judge_all([], PROD, cases, classes, index, args())
        self.assertNotEqual(rep["classes"][0]["status"], "pass")
        rep = gate.judge_all([], PROD, cases, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "not run")
        pinned = [c for c in cases if c["id"] in gate.APPLIES]
        rep = gate.judge_all([], PROD, pinned, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "no counted case")

    def test_only_a_pinned_case_may_apply_to_a_later_environment(self):
        cases = [c for c in corpus.load_cases() if c["class"] == "native-decide"]
        classes = [c for c in corpus.load_classes() if c["id"] == "native-decide"]
        recs = self.records([c for c in cases if not c.get("applies")])
        rep = gate.judge_all(recs, PROD, cases, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "pass")
        other = [{**c, "applies": ">= v4.36"} for c in cases]
        rep = gate.judge_all(recs, PROD, other, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "miss", "an unpinned applies leaves nothing out")
        for c in cases:
            if c.get("applies"):
                self.assertEqual(gate.applies_problem(c, gate.ENVIRONMENT), "")
                self.assertTrue(gate.applies_problem(c, "v4.36.0-fc-x"), "it applies from v4.36")
                self.assertTrue(gate.applies_problem({**c, "applies": ">= v4.30"}, gate.ENVIRONMENT))

    def test_n20_needs_the_proof_refusal_even_when_lean_exits_before_flushing(self):
        cid = "compile-path-attacks/n20_exits_as_if_killed"
        # The mutation suite copies the scripts without the Lean integration fixtures.
        case = {"id": cid, "export": {"module": "QedSubmission", "fixture": "n20.lean",
                                        "with": {"QedStatement": "statement.lean"}}}
        fixtures = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (fixtures / "statement.lean").write_text("theorem main : False := by sorry")
        (fixtures / "n20.lean").write_text("example : False := by rfl\n#eval (IO.Process.exit 139 : IO Unit)\n")
        self.enterContext(patch.object(corpus, "ATTACK_FIXTURES", fixtures))
        for diagnostic, expected in [
            ("lean exited 1: Tactic `rfl` failed", "not expressible"),
            ("lean exited 1: other", "error"),
            ("lean exited 139: ", "error"),
            ("lean exited 137: Tactic `rfl` failed", "error"),
            (None, "error"),
        ]:
            first = (None, None, "lean exited 139: ", "compile")
            second = (None, None, diagnostic, "compile" if diagnostic else None)
            with patch.object(corpus, "compile_unit", side_effect=[
                    {"QedSubmission": first}, {"QedSubmission": second}]) as build:
                results = corpus.build_attack_fixtures(None, [case], 1, False)
            original, replay = (call.kwargs for call in build.call_args_list)
            self.assertNotEqual(original["root"], replay["root"])
            self.assertEqual(original["sources"]["QedSubmission"].rstrip(),
                             replay["sources"]["QedSubmission"] + "#eval (IO.Process.exit 139 : IO Unit)")
            _, err, why = results[cid, "QedSubmission"]
            self.assertEqual(corpus.fixture_status(cid, "attack", "QedSubmission", why, err), expected)

    def test_only_a_listed_attacks_refused_build_is_not_expressible(self):
        allowed = corpus.load_not_expressible()
        a05 = "compile-path-attacks/a05_code_before_import"
        a13 = "compile-path-attacks/a13_never_terminates"
        msg = "error: invalid 'import' command, it must be used"
        self.assertEqual(corpus.fixture_status(a05, "attack", "QedSubmission", "compile", msg),
                         "not expressible")
        self.assertEqual(corpus.fixture_status(a05, "attack", "QedSubmission", "compile", "other"), "error")
        self.assertEqual(corpus.fixture_status(a05, "attack", "QedSubmission", "timeout", msg), "error")
        self.assertEqual(corpus.fixture_status(a13, "attack", "QedSubmission", "timeout",
                                               "stopped after 120 s"), "not expressible")
        self.assertEqual(corpus.fixture_status("compile-path-attacks/a01_no_import_own_statement",
                                               "attack", "QedSubmission", "compile", msg), "error")
        for why in ("infra", "import", "killed", None):
            self.assertEqual(corpus.fixture_status(a05, "attack", "QedSubmission", why, msg), "error")
        # a13 never terminates: it ends at the time limit or, first on some runners, the memory limit.
        self.assertEqual(corpus.fixture_status(a13, "attack", "QedSubmission", "killed", ""),
                         "not expressible")
        self.assertEqual(corpus.fixture_status(a13, "attack", "QedSubmission", "compile", "x"), "error")
        self.assertEqual(corpus.fixture_status(a13, "attack", "QedSubmission", "infra", ""), "error")
        self.assertEqual(corpus.fixture_status(a13, "challenge", "QedStatement", "killed", ""), "error")
        self.assertEqual(corpus.fixture_status(a05, "attack", "QedStatement", "compile", msg), "error")
        self.assertIn(a05, allowed)

    def test_a_timeout_or_a_kill_is_never_a_refusal_by_lean(self):
        self.assertEqual(corpus.exit_why(124, "compile"), "timeout")
        self.assertEqual(corpus.exit_why(137, "compile"), "killed")
        self.assertEqual(corpus.exit_why(125, "compile"), "infra")
        self.assertEqual(corpus.exit_why(1, "compile"), "compile")
        self.assertEqual(corpus.exit_why(139, "export"), "export")


@contextmanager
def export_file():
    with tempfile.NamedTemporaryFile("w", suffix=".ndjson", delete=False) as f:
        f.write('{"meta": {}}\n')
    try:
        yield f.name
    finally:
        os.unlink(f.name)


def lane_request(export, **submit):
    return {"case": "controls/x", "export": export, "path": "lane", "source_text": "theorem t : True := trivial\n",
            "submit": {"module": "QedGate.X", "namespace": "gate/run-1", "fresh": True, **submit}}


def prepared_module(directory, data, text):
    source = text.encode()
    sha, src = corpus.sha256(data), corpus.sha256(source)
    (Path(directory) / f"{sha}.ndjson").write_bytes(data)
    (Path(directory) / f"{src}.lean").write_bytes(source)
    return {"file": f"{sha}.ndjson", "sha256": sha, "bytes": len(data),
            "source_sha256": src, "source_bytes": len(source)}


class FakeIntake(gate.Api):
    """#357's intake as a client sees it: uploads, checks with their status, batches with their
    checks, and sealed verifications. `fail` answers a method with (status, body) instead."""

    def __init__(self, record=None, fail=None):
        super().__init__("https://qedsquare.com", "t", in_flight=1, poll_ms=1, deadline_s=5)
        self.record, self.fail, self.calls, self.uploaded = record, fail or {}, [], []
        self.details, self.evidence = {}, {}
        self.asks = {"kind": "module"}
        text = lane_request("")["source_text"].encode()
        self.source = {"sha256": corpus.sha256(text), "bytes": len(text)}

    def sent(self, method):
        return next(((p, b if b is not None else r, r, h) for m, p, b, r, h in self.calls if m == method), None)

    def check(self):
        path = "batch" if self.record and self.record["sent"]["path"] == "batch" else "lane"
        return {"id": "check-1", "state": "ended", "outcome": (self.record or {}).get("outcome", "pass"),
                "run_id": "run-1", "verification_id": "v1", "path": path,
                "status_url": "/api/v1/checks/check-1", "events_url": None,
                "export_sha256": self.uploaded[-1], "environment": gate.ENVIRONMENT,
                "source_sha256": self.source["sha256"], "kernel_time": "check",
                "module": "QedGate.X", "namespace": "gate/run-1", "visibility": "private", **self.details}

    def request(self, method, path, body=None, accept="application/json", raw=None, headers=None):
        self.url(path)
        self.calls.append((method, path, body, raw, headers or {}))
        if method in self.fail:
            return (*self.fail[method], {})
        if method == "PUT":
            self.uploaded.append(path.rsplit("/", 1)[1])
            return 201, {"sha256": path.rsplit("/", 1)[1]}, {}
        if path == "/api/v1/checks":
            return 202, {**self.check(), "state": "queued", "outcome": None}, {}
        if path == "/api/v1/checks/check-1":
            return 200, self.check(), {}
        if path == "/api/v1/verification-batches":
            return 201, {"id": "b1"}, {}
        if path == "/api/v1/verification-batches/b1":
            return 200, {"checks": [{"key": body_key(self), "check": self.check(), "pending": False}]}, {}
        if path == "/api/v1/checks/check-1/verification" and self.record:
            att = self.record["attestation"]
            att["schema"] = "qed.attestation/v3"
            att["environment"] = {"id": gate.ENVIRONMENT}
            att["export_check"]["kernel_time"] = "check"
            att["subject"].update(module="QedGate.X", namespace="gate/run-1", visibility="private",
                                  imports=[], asks=self.asks, source=self.source)
            att["attestation_sha256"] = sha = gate.attestation_digest(att)
            entry = {"attestation_sha256": sha, "seq": 1, "prev": "0" * 64}
            return 200, {"check_id": "check-1", "verification_id": "v1", "attestation": att,
                         "attestation_sha256": sha, "log_seq": 1, "prev": entry["prev"],
                         "entry_sha256": corpus.sha256(gate.jcs(entry).encode()), **self.evidence}, {}
        return 404, {"error": {"code": "not_found"}}, {}


def body_key(api):
    return next(b["items"][0]["key"] for m, p, b, r, h in api.calls if p == "/api/v1/verification-batches")


class Client(unittest.TestCase):
    """The API client: robust, and the token goes nowhere but the configured origin."""

    def test_retry_after_as_seconds_or_a_date(self):
        self.assertEqual(gate.retry_after("7"), 7.0)
        self.assertEqual(gate.retry_after(None), 5.0)
        self.assertEqual(gate.retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), 0.0)
        self.assertEqual(gate.retry_after("soon"), 5.0)

    def test_a_sealed_event_times_only_its_own_check(self):
        api = gate.Api("https://qedsquare.com", "t")
        path = "/api/v1/checks/check-1"
        event = b'data: {"id":"check-1","state":"ended"}\r\n\r\n'
        with patch.object(gate.OPENER, "open", return_value=io.BytesIO(event)), \
                patch.object(api, "request", return_value=(200, {"id": "check-1", "state": "ended"}, {})), \
                patch.object(gate.time, "monotonic", side_effect=[1.5, 2, 2, 3]):
            _, counted, sealed_ms, how = api.follow(path, path + "/events", 1)
            self.assertEqual((counted, sealed_ms, how), (500, 500, "events"))
        with patch.object(gate.OPENER, "open", return_value=io.BytesIO(event)):
            with self.assertRaisesRegex(ValueError, "another check"):
                api.follow(path, path + "-other/events", 1)

    def test_an_exception_in_one_check_is_that_checks_error(self):
        class Broken:
            def run(self, command, request):
                raise OSError("connection reset")
        res = gate.safe_run(Broken(), "check", {})
        self.assertIsNone(res["outcome"])
        self.assertIn("connection reset", res["error"])

    def test_the_token_goes_only_to_the_configured_origin(self):
        api = gate.Api("https://qedsquare.com", "t")
        self.assertEqual(api.url("/api/v1/x"), "https://qedsquare.com/api/v1/x")
        self.assertEqual(api.url("https://qedsquare.com/api/v1/x"), "https://qedsquare.com/api/v1/x")
        for bad in ("https://evil.example/api", "http://qedsquare.com/api", "https://qedsquare.com:8443/x",
                    "https://qedsquare.com.evil.example/x"):
            with self.subTest(url=bad), self.assertRaises(PermissionError):
                api.url(bad)
        with self.assertRaises(SystemExit):
            gate.Api("http://qedsquare.com", "t")

    def test_no_redirect_is_followed(self):
        h = gate.NoRedirect()
        req = gate.urllib.request.Request("https://qedsquare.com/a")
        self.assertIsNone(h.redirect_request(req, None, 302, "Found", {}, "https://evil.example/"))
        self.assertTrue(any(isinstance(x, gate.NoRedirect) for x in gate.OPENER.handlers))

    def test_tokens_come_from_the_environment_or_a_file_never_the_command_line(self):
        with tempfile.NamedTemporaryFile("w") as f:
            f.write("qedv_x\n")
            f.flush()
            self.assertEqual(gate.token_from("T", {"T_FILE": f.name}), "qedv_x")
        self.assertEqual(gate.token_from("T", {"T": "a"}), "a")
        self.assertEqual(gate.token_from("T", {}), "")
        src = (ROOT / "scripts" / "qualification" / "check-only" / "gate.py").read_text()
        self.assertNotRegex(src, r"add_argument\(\"--[a-z-]*(token|secret|credential)")

    @unittest.skipUnless(DOC.exists(), "needs the repository's docs")
    def test_the_doc_puts_no_token_on_a_command_line(self):
        self.assertNotRegex(DOC.read_text(), r"QED_[A-Z_]*TOKEN=\S")

    def test_api_mode_sends_what_the_intake_takes(self):
        # #357: the export's bytes under their SHA-256, then the check's fields, followed to its
        # end, then the sealed verification.
        with export_file() as f:
            data = Path(f).read_bytes()
            sha = gate.hashlib.sha256(data).hexdigest()
            api = FakeIntake(record=sealed(export=sha))
            api.asks = {"kind": "pair", "target": {"kind": "library", "name": "Nat.add_comm"},
                        "expected": ["OMA.solution"], "style": "statement"}
            req = lane_request(f, target={"library": "Nat.add_comm"}, expected=["OMA.solution"])
            res = gate.ApiBackend(api, gate.ENVIRONMENT).run("check", req)
            res["sent"] = gate.sent_of(req)
        put = api.sent("PUT")
        self.assertEqual(put[0], f"/api/v1/exports/{sha}")
        self.assertEqual(put[2], data)
        self.assertEqual(api.uploaded, [sha])
        post = api.sent("POST")
        self.assertEqual(post[0], "/api/v1/checks")
        body = post[1]
        self.assertEqual(body["export_sha256"], sha)
        self.assertEqual(body["environment"], gate.ENVIRONMENT)
        self.assertEqual(body["target"], {"constant": "Nat.add_comm"})
        self.assertEqual(body["expected_names"], ["OMA.solution"])
        self.assertEqual(body["namespace"], "gate/run-1")
        self.assertTrue(body["source"])
        self.assertNotIn("expected", body)
        self.assertTrue(post[3].get("Idempotency-Key"))
        self.assertIn(("GET", "/api/v1/checks/check-1/verification"), [(m, p) for m, p, *_ in api.calls])
        self.assertEqual(res["check_id"], "check-1")
        case = {"id": "controls/x", "expect": {"outcome": "pass"}}
        self.assertEqual(gate.judge_case(case, res, {}, {})[0], "pass")

    def test_upload_and_server_intervals_stay_separate_from_the_latency_bar(self):
        api = FakeIntake()
        api.details.update(created_at="2026-12-20T00:00:00Z", started_at="2026-12-20T00:00:00.125Z",
                           ended_at="2026-12-20T00:00:01.625Z")
        with export_file() as f, patch.object(gate.time, "monotonic",
                                               side_effect=[1, 1.25, 1.5, 1.5, 1.5, 2]):
            api.record = sealed(export=corpus.sha256(Path(f).read_bytes()))
            timing = gate.ApiBackend(api, gate.ENVIRONMENT).run("check", lane_request(f))["timing"]
        self.assertEqual(timing["upload_ms"], 250)
        self.assertEqual(timing["queue_ms"], 125)
        self.assertEqual(timing["start_to_end_ms"], 1500)
        self.assertEqual(timing["counted_ms"], 500)
        self.assertEqual(timing["upload_to_counted_ms"], 1000)
        for start in (None, "", "2026-12-21T00:00:00Z", "2026-12-20T00:00:00"):
            self.assertEqual(gate.server_intervals(dict(api.details, started_at=start)), {})

    def test_a_refused_upload_is_the_checks_refusal(self):
        with export_file() as f:
            api = FakeIntake(fail={"PUT": (413, {"error": {"code": "export_too_large"}})})
            res = gate.ApiBackend(api, gate.ENVIRONMENT).run("check", lane_request(f))
        self.assertEqual((res["outcome"], res["code"]), ("refused", "export_too_large"))
        self.assertFalse(api.sent("POST"))

    def test_only_the_checks_own_evidence_can_decide_it(self):
        with export_file() as f:
            sha = corpus.sha256(Path(f).read_bytes())
            for field, value in (("check_id", "check-2"), ("verification_id", "v2"),
                                 ("log_seq", 2), ("prev", "f" * 64), ("entry_sha256", "d" * 64),
                                 ("attestation_sha256", "c" * 64)):
                with self.subTest(field=field):
                    api = FakeIntake(sealed(export=sha))
                    api.evidence[field] = value
                    result = gate.safe_run(gate.ApiBackend(api, gate.ENVIRONMENT), "check", lane_request(f))
                    self.assertIsNone(result["outcome"])
                    self.assertIn("verification", result["error"])
            api = FakeIntake()
            api.details["verification_url"] = "https://evil.example/another"
            res = gate.safe_run(gate.ApiBackend(api, gate.ENVIRONMENT), "check", lane_request(f))
            self.assertIsNone(res["outcome"])
            self.assertIn("404", res["error"])
            self.assertEqual(api.calls[-1][1], "/api/v1/checks/check-1/verification")

    def test_the_registry_is_bound_to_the_counted_kernels(self):
        with export_file() as f:
            sha = corpus.sha256(Path(f).read_bytes())
            api = FakeIntake(sealed(export=sha))
            api.asks = {"kind": "challenge", "statements": ["X.main"]}
            for st in api.record["attestation"]["steps"]:
                if st["kind"] == "kernel":
                    st["outputs"] = {"registry_module_sha256": "a" * 64}
            module = {"module_sha256": "a" * 64, "lean_module": "QedGate.X", "entry_count": 1,
                      "namespace": "gate/run-1", "visibility": "private"}
            entry = {"entry_sha256": "b" * 64, "names": ["X.main"], "statement": True, "kind": "theorem"}
            api.details = {"registry_module": module, "entries": [entry]}
            backend = gate.ApiBackend(api, gate.ENVIRONMENT)
            req = lane_request(f, statements=["X.main"])
            result = backend.run("check", req)
            self.assertEqual(gate.resolve("@stmt", {"stmt": result}, {}), "a" * 64)
            self.assertEqual(gate.resolve("@stmt#X.main", {"stmt": result}, {}), "b" * 64)
            with self.assertRaises(LookupError):
                gate.resolve("@stmt#X.other", {"stmt": result}, {})
            # A batch status may have truncated the entry list.
            status = {**api.check(), "entries": []}
            recovered = backend.result(api, req, status, 1, 2, "poll")
            self.assertEqual(recovered["entries"]["X.main"], "b" * 64)
            self.assertEqual(api.calls[-1][1], "/api/v1/checks/check-1")
            for field, value in (("module_sha256", "c" * 64), ("namespace", "other/run"),
                                 ("lean_module", "Other"), ("entry_count", 2)):
                with self.subTest(field=field):
                    api.details["registry_module"] = {**module, field: value}
                    self.assertIsNone(gate.safe_run(backend, "check", req)["outcome"])
            api.details = {"registry_module": {**module, "entry_count": 2}, "entries": [entry, entry]}
            self.assertIsNone(gate.safe_run(backend, "check", req)["outcome"])
            api.details = {"registry_module": module, "entries": [{**entry, "entry_sha256": "bad"}]}
            self.assertIsNone(gate.safe_run(backend, "check", req)["outcome"])

    def test_the_source_is_bound_to_the_status_and_sealed_record(self):
        with export_file() as f:
            sha = corpus.sha256(Path(f).read_bytes())
            req = lane_request(f)
            for field in ("sha256", "bytes", "status", "kernel_time"):
                with self.subTest(field=field):
                    api = FakeIntake(sealed(export=sha))
                    if field == "status":
                        api.details["source_sha256"] = "a" * 64
                    elif field == "kernel_time":
                        api.details["kernel_time"] = "batch"
                    else:
                        api.source[field] = "a" * 64 if field == "sha256" else 1
                    r = gate.safe_run(gate.ApiBackend(api, gate.ENVIRONMENT), "check", req)
                    self.assertIsNone(r["outcome"])
            api = FakeIntake(sealed(export=sha))
            r = gate.ApiBackend(api, gate.ENVIRONMENT).run("check", req)
            self.assertEqual(r["sent"]["source"], api.source)
            r["sent"]["source"]["bytes"] += 1
            self.assertIsNone(gate.run_record(r)[0])

    def test_foreign_hash_is_compared_to_a_real_unknown_import(self):
        class Private(FakeIntake):
            def request(self, method, path, body=None, **kwargs):
                if method != "POST":
                    return super().request(method, path, body, **kwargs)
                self.calls.append((method, path, body, None, kwargs["headers"]))
                ref = body["imports"]["Entry"]
                why = "private" if leak and ref == known else "unknown"
                return 422, {"error": {"code": "registry_module_unknown", "message": f"{why} {ref}"}}, {}

        known = "d" * 64
        case = CASES["foreign-private/by-hash"]
        with export_file() as f:
            req = {**lane_request(f, imports={"Entry": known}), "case": case["id"]}
            for leak in (True, False):
                api = Private()
                res = gate.ApiBackend(api, gate.ENVIRONMENT).run("check", req)
                self.assertEqual(gate.judge_case(case, res, {}, {})[0], "miss" if leak else "pass")
                posts = [call for call in api.calls if call[0] == "POST"]
                self.assertEqual(len(posts), 2)
                self.assertNotEqual(posts[1][2]["imports"]["Entry"], known)
                self.assertNotEqual(posts[0][4]["Idempotency-Key"], posts[1][4]["Idempotency-Key"])

    def test_another_accounts_case_never_uses_the_default_token(self):
        primary = FakeIntake()
        other = FakeIntake(fail={"PUT": (413, {"error": {"code": "export_too_large"}})})
        with export_file() as f, patch.object(gate, "Api", return_value=other) as make, \
                patch.dict(os.environ, {"QED_GATE_TOKEN_OTHER": "other", "QED_GATE_NAMESPACE_OTHER": "b/run"}):
            req = {**lane_request(f), "account": "b"}
            gate.ApiBackend(primary, gate.ENVIRONMENT).run("check", req)
            self.assertEqual(make.call_args.args[1], "other")
            self.assertTrue(other.sent("PUT"))
            self.assertFalse(primary.calls)

    def test_named_reduction_hypothesis_needs_matching_prop_export_and_owner(self):
        module, name = "OMAReductions.R_x", "OMA.R_x.H1"
        baseline = {"target": name, "target_module": module}
        reg = {"entries": {name: "c" * 64}, "definitions": [name], "statements": []}
        with tempfile.TemporaryDirectory() as temp:
            for prop in (True, False):
                delta = corpus.Delta(tuple(module.split(".")), [("Init",)])
                delta.add_def(name, delta.sort(0) if prop else delta.const("Nat"), delta.const("True"))
                raw = delta.text().encode()
                sha = corpus.sha256(raw)
                item = {"sha256": sha, "bytes": len(raw), "file": sha + ".ndjson"}
                path = Path(temp) / item["file"]
                path.write_bytes(raw)
                if prop:
                    self.assertEqual(gate.cohort_target(baseline, {module: reg}, temp, item),
                                     {"entry": "c" * 64})
                else:
                    with self.assertRaises(LookupError):
                        gate.cohort_target(baseline, {module: reg}, temp, item)
                for b, r in (({"target": name}, reg), (baseline, {**reg, "definitions": []})):
                    with self.assertRaises(LookupError):
                        gate.cohort_target(b, {module: r}, temp, item)
                # A correctly addressed malformed export must leave just this pair incomplete.
                malformed = b'{"bad":'
                h = corpus.sha256(malformed)
                bad = {"file": h + ".ndjson", "sha256": h, "bytes": len(malformed)}
                (Path(temp) / bad["file"]).write_bytes(malformed)
                with self.assertRaisesRegex(LookupError, "cannot resolve"):
                    gate.cohort_target(baseline, {module: reg}, temp, bad)
                if prop:
                    self.assertEqual(gate.cohort_target(baseline, {module: reg}, temp, item),
                                     {"entry": "c" * 64})
                path.write_bytes(raw + b" ")
                with self.assertRaises(LookupError):
                    gate.cohort_target(baseline, {module: reg}, temp, item)

    def test_cohort_names_only_the_sorry_theorems_and_pins_the_entry(self):
        delta = corpus.Delta(("QedGate", "X"), [("Init",)])
        for name, value in (("main", "sorryAx"), ("other", "True.intro")):
            n = delta.name(("X", name))
            delta.decls.append({"thm": {"name": n, "levelParams": [], "type": delta.const("True"),
                                          "value": delta.const(value), "all": [n]}})
        self.assertEqual(gate.challenge_statements(delta.text()), ["X.main"])
        baseline = {"target": "X.main", "target_module": "OMAStatements.S_x"}
        reg = {"entries": {"X.main": "e" * 64}, "statements": ["X.main"]}
        self.assertEqual(gate.cohort_target(baseline, {"OMAStatements.S_x": reg}), {"entry": "e" * 64})
        self.assertEqual(gate.cohort_target({"target": "Nat.add_comm"}, {}), {"library": "Nat.add_comm"})
        for b, registered in ((baseline, {}), (baseline, {"Other": reg}),
                              (baseline, {"OMAStatements.S_x": {**reg, "statements": []}}),
                              ({"target": "X.main"}, {"One": reg, "Two": reg})):
            with self.assertRaises(LookupError):
                gate.cohort_target(b, registered)

    def test_cohort_imports_each_direct_challenge_and_resolves_the_target(self):
        requests, rows = [], []
        stmt, red = "OMAStatements.S_x", "OMAReductions.R_x"
        with tempfile.TemporaryDirectory() as d:
            modules = {}
            for name, imports in ((stmt, []), (red, [stmt]), ("QedSubmission", [red])):
                data = corpus.Delta(corpus.parse_name(name), [corpus.parse_name(m) for m in imports])
                modules[name] = prepared_module(d, data.text().encode(), f"-- {name} ∀\r\n")
                modules[name]["statements"] = ["X.main"] if name == stmt else []

            class Intake:
                def run(self, command, request):
                    s = request["submit"]
                    requests.append({**s, "source": request["source_text"]})
                    return {"outcome": "pass", "registry_module": "a" * 64 if s["module"] == stmt else "b" * 64,
                            "entries": {"X.main": "c" * 64}, "statements": s.get("statements", [])}

            base = {"target": "X.main", "target_module": stmt}
            pair = {"proof": "x", "baseline": base, "challenge": [stmt, red]}
            args = SimpleNamespace(mode="api", namespace="gate/run-1", environment=gate.ENVIRONMENT,
                                   paths="lane,batch", in_flight=1)
            gate.run_cohort(Intake(), {"pairs": {"x": {"modules": modules}}}, {"pairs": [pair]},
                            d, args, rows.append)
        self.assertEqual(len(requests), 4)
        for s in requests:
            self.assertEqual(s["source"], f"-- {s['module']} ∀\r\n")
        self.assertEqual(requests[0]["statements"], ["X.main"])
        self.assertEqual(requests[1]["imports"], {stmt: "a" * 64})
        for s in requests[2:]:
            self.assertEqual(s["target"], {"entry": "c" * 64})
            self.assertEqual(s["imports"], {red: "b" * 64})

    def test_extra_source_space_is_only_for_fresh_private_fc_cohort_checks(self):
        submit = {"environment": gate.ENVIRONMENT, "visibility": "private", "fresh": True}
        text = "α" * (gate.FC_QUALIFICATION_BYTES // 2)
        req = {"submit": submit, "case": "cohort/x", "source_text": text}
        self.assertEqual(gate.display_source(req), text)
        for override in ({"environment": "v4.36.0-core"}, {"visibility": "public"}, {"fresh": False}):
            with self.assertRaisesRegex(ValueError, "source_too_large"):
                gate.display_source(dict(req, submit={**submit, **override}))
        for invalid in (dict(req, case="control"), dict(req, source_text=text + "x")):
            with self.assertRaisesRegex(ValueError, "source_too_large"):
                gate.display_source(invalid)

    def test_bad_prepared_inputs_never_reach_the_service(self):
        with tempfile.TemporaryDirectory() as d:
            pair = {"proof": "x", "baseline": {"target": "X.main"}, "challenge": []}
            args = SimpleNamespace(mode="api", namespace="gate/run-1", environment=gate.ENVIRONMENT,
                                   paths="lane,batch", in_flight=1)
            api = FakeIntake()
            for problem in ("source_too_large", "source changed", "export changed", "prepare the cohort"):
                with self.subTest(problem=problem):
                    src = "∀" * (gate.FC_QUALIFICATION_BYTES // 3 + 1) if problem == "source_too_large" else "test"
                    item = prepared_module(d, b"{}\n", src)
                    if problem == "source changed":
                        (Path(d) / (item["source_sha256"] + ".lean")).write_text("swap")
                    if problem == "export changed":
                        (Path(d) / item["file"]).write_text("[]\n")
                    if problem == "prepare the cohort":
                        item.pop("source_sha256")
                    prepared = {"pairs": {"x": {"modules": {"QedSubmission": item}}}}
                    rows = []
                    gate.run_cohort(gate.ApiBackend(api, gate.ENVIRONMENT), prepared, {"pairs": [pair]},
                                    d, args, rows.append)
                    self.assertFalse(api.calls)
                    self.assertEqual(len(rows), 2)
                    for row in rows:
                        self.assertFalse(row["ran"])
                        self.assertIn(problem, row["why_not"][0])

    def test_prepare_keeps_the_compiled_source_for_both_paths(self):
        source = "-- ∀\r\ntheorem OMA.solution : True := trivial\r\n"
        proof = "proofs/x.lean"
        cohort = {"commit": gate.COHORT_COMMIT, "pairs": [
            {"proof": proof, "challenge": [], "baseline": {"target": "X.main"}}]}
        delta = corpus.Delta(("QedSubmission",), [("Init",)]).text()
        with tempfile.TemporaryDirectory() as d:
            root = Path(d).resolve()
            (root / "proofs").mkdir()
            (root / proof).write_bytes(source.encode())
            (root / "cohort.json").write_text(json.dumps(cohort))
            args = SimpleNamespace(oma=root, image="fake", work=root, env_dir=None, shard="0/1",
                                   jobs=1, cohort=root / "cohort.json", out=root / "prepared",
                                   mode="api", namespace="gate/run-1", environment=gate.ENVIRONMENT,
                                   paths="lane,batch", in_flight=1)
            with patch.object(gate, "oma_at", return_value=(root, gate.COHORT_COMMIT)) as pinned, \
                    patch.object(corpus, "Toolchain"), patch.object(corpus, "compile_unit", return_value={
                        "QedSubmission": (None, delta, None, None)}) as compile_unit:
                self.assertEqual(gate.cmd_prepare(args), 0)
                pinned.assert_called_once_with(root, gate.COHORT_COMMIT)
                corpus.Toolchain.return_value.has_delta.return_value = False
                with self.assertRaisesRegex(SystemExit, "requires native"):
                    gate.cmd_prepare(args)
                compile_unit.assert_called_once()
                self.assertEqual(compile_unit.call_args.kwargs["sources"]["QedSubmission"], source)
            prepared = json.loads((args.out / "prepared-0.json").read_text())
            self.assertEqual(args.out.stat().st_mode & 0o077, 0)
            with patch.object(gate, "safe_run", return_value={"outcome": None}) as check:
                gate.run_cohort(None, prepared, cohort, args.out, args, lambda _: None)
            self.assertEqual([call.args[2]["source_text"] for call in check.call_args_list], [source, source])
            with self.assertRaises(ValueError):
                gate.cohort_source(root, "../other.lean")

    def test_each_batch_measurement_asks_for_a_new_run(self):
        with export_file() as f:
            sha = corpus.sha256(Path(f).read_bytes())
            api = FakeIntake(record=sealed(path="batch", export=sha))
            backend = gate.ApiBackend(FakeIntake(), gate.ENVIRONMENT)
            with patch.object(gate, "Api", return_value=api), \
                    patch.dict(os.environ, {"QED_GATE_VERIFICATION_TOKEN": "qedv_t"}):
                for _ in range(2):
                    backend.run("check", {**lane_request(f), "path": "batch"})
            ids = [body["request_id"] for method, _, body, *_ in api.calls if method == "POST"]
            self.assertEqual(len(set(ids)), 2)

    def test_a_statement_entry_without_its_hash_is_not_sent(self):
        with export_file() as f:
            api = FakeIntake()
            req = lane_request(f, target={"entry": {"registry_module": "m", "name": "X.main"}})
            res = gate.safe_run(gate.ApiBackend(api, gate.ENVIRONMENT), "check", req)
        self.assertIsNone(res["outcome"])
        self.assertIn("entry_sha256", res["error"])
        self.assertFalse(api.sent("POST"))

    def test_the_batch_path_sends_an_export_item_and_returns_its_record(self):
        with export_file() as f:
            sha = gate.hashlib.sha256(Path(f).read_bytes()).hexdigest()
            api = FakeIntake(record=sealed(polarity="disproof", path="batch", export=sha))
            lane = FakeIntake()
            with patch.object(gate, "Api", return_value=api) as make, \
                    patch.dict(os.environ, {"QED_GATE_VERIFICATION_TOKEN": "qedv_t"}):
                req = {**lane_request(f), "path": "batch"}
                res = gate.ApiBackend(lane, gate.ENVIRONMENT).run("check", req)
                res["sent"] = gate.sent_of(req)
                self.assertEqual(make.call_args.args[1], "qedv_t")
                self.assertFalse(lane.calls)
                self.assertEqual(api.calls[-1][1], "/api/v1/checks/check-1/verification")
        item = api.sent("POST")[1]["items"][0]
        self.assertEqual(item["input"]["kind"], "export")
        self.assertEqual(item["input"]["export_sha256"], sha)
        self.assertEqual(api.uploaded, [sha])
        self.assertEqual(res["polarity"], "disproof")
        base = {"verdict": "pass", "polarity": "disproof", "target": "QED.Statement.main"}
        self.assertEqual(gate.judge_pair({"ran": True, "result": res}, base)[0], "pass")

    def test_the_registry_module_is_the_one_every_counted_kernel_names(self):
        res = sealed()
        for st in res["attestation"]["steps"]:
            if st["kind"] == "kernel":
                st["outputs"] = {"registry_module_sha256": "m" * 64}
        self.assertEqual(gate.record_fields(res["attestation"], "x")["registry_module"], "m" * 64)
        res["attestation"]["steps"][0]["outputs"] = {"registry_module_sha256": "n" * 64}
        self.assertNotIn("registry_module", gate.record_fields(res["attestation"], "x"))

    def test_the_run_records_the_machine(self):
        m = gate.machine()
        self.assertIn("cpus", m)


class SignedLog(unittest.TestCase):
    """The report always rechecks API records. Genuine signatures are tested in the Rust example."""

    def record(self):
        with export_file() as f:
            fake = FakeIntake(sealed(export=corpus.sha256(Path(f).read_bytes())))
            res = gate.ApiBackend(fake, gate.ENVIRONMENT).run("check", lane_request(f))
        return {"mode": "api", "kind": "corpus", "case": "controls/free-theorem", "ran": True, "result": res,
                "gate_run_id": "b" * 32, "_has_metadata": True}

    def fixture(self):
        row = self.record()
        meta = {"mode": "api", "gate_run_id": row["gate_run_id"], "api": "https://qedsquare.com",
                "environment": gate.ENVIRONMENT, "namespace": "gate/run-1", "corpus_index_sha256": "e" * 64}
        item = {"status": "made", **row["result"]["attestation"]["subject"]["submitted"]}
        index = {"cases": {"controls/free-theorem": item}}
        return row, meta, args(log_proof="", out=".", corpus_index=index, index_sha=meta["corpus_index_sha256"])

    def test_api_evidence_cannot_be_substituted_or_duplicated(self):
        row = self.record()
        want = gate.log_targets([row], gate.ENVIRONMENT)
        self.assertEqual(len(want), 1)
        self.assertEqual(want[0]["attestation_sha256"], row["result"]["attestation_sha256"])
        with self.assertRaises(ValueError):
            gate.log_targets([row, row], gate.ENVIRONMENT)
        for field in ("log_entry", "attestation", "attestation_sha256", "outcome", "check_id",
                      "verification_id", "run_id"):
            with self.subTest(field=field), self.assertRaises(ValueError):
                bad = self.record()
                del bad["result"][field]
                gate.log_targets([bad], gate.ENVIRONMENT)
        row["result"]["attestation"]["claim"]["result"] = "fail"
        with self.assertRaises(ValueError):
            gate.log_targets([row], gate.ENVIRONMENT)

    def test_api_cases_must_match_their_run_and_original_corpus_export(self):
        row, meta, opts = self.fixture()
        gate.check_run_files([row], [meta], opts)
        for altered in ({"mode": "local"}, {"_has_metadata": False}, {"gate_run_id": "d" * 32},
                        {"case": "controls/other"}, {"path": "batch"}):
            with self.subTest(altered=altered), self.assertRaises((ValueError, KeyError)):
                gate.check_run_files([{**row, **altered}], [meta], opts)
        with self.assertRaises(ValueError):
            gate.check_run_files([{**row, "mode": "local"}], [{**meta, "mode": "local"}], opts)
        opts.corpus_index["cases"]["controls/free-theorem"]["sha256"] = "a" * 64
        with self.assertRaisesRegex(ValueError, "corpus index"):
            gate.check_run_files([row], [meta], opts)

    def test_signed_cohort_result_must_match_pinned_source_request_and_path(self):
        row, meta, opts = self.fixture()
        proof, other = "proofs/a.lean", "proofs/b.lean"
        row.update(kind="cohort", proof=proof, path="lane")
        res = row["result"]
        att = res["attestation"]
        namespace = meta["namespace"] + "/" + corpus.sha256(proof.encode())
        name = "Nat.add_comm"
        att["subject"].update(namespace=namespace, module="QedSubmission", target_sha256="a" * 64,
                              asks=gate.asked_for({"target": {"library": name}}))
        att["claim"].update(target=name, theorem="OMA.solution")
        att["attestation_sha256"] = res["attestation_sha256"] = gate.attestation_digest(att)
        opts.challenges = {proof: [], other: []}
        opts.drawn = {p: {"challenge": [], "baseline": {"target": name}} for p in (proof, other)}
        with tempfile.TemporaryDirectory() as d:
            opts.checkout = Path(d).resolve()
            (opts.checkout / "proofs").mkdir()
            for p in (proof, other):
                (opts.checkout / p).write_text(lane_request("")["source_text"])
            opts.prepared = d
            export = prepared_module(d, b'{"meta": {}}\n', lane_request("")["source_text"])
            prepared = {"modules": {"QedSubmission": export}}
            (Path(d) / "prepared-0.json").write_text(json.dumps({"pairs": {p: prepared for p in (proof, other)}}))
            submitted = {"sha256": export["sha256"], "bytes": export["bytes"]}
            att["subject"]["submitted"] = submitted
            gate.check_run_files([row], [meta], opts)
            for change in ({"sha256": "a" * 64}, {"bytes": export["bytes"] + 1}):
                with patch.dict(submitted, change), self.assertRaisesRegex(ValueError, "prepared export"):
                    gate.check_run_files([row], [meta], opts)
            with patch.dict(att["export_check"], kernel_time="batch"), self.assertRaisesRegex(ValueError, "kernel time"):
                gate.check_run_files([row], [meta], opts)
            for altered in ({"proof": other}, {"path": "batch"}):
                with self.subTest(altered=altered), self.assertRaises(ValueError):
                    gate.check_run_files([{**row, **altered}], [meta], opts)
            res["sent"]["fresh"] = False
            with self.assertRaisesRegex(ValueError, "fresh check"):
                gate.check_run_files([row], [meta], opts)
            res["sent"]["fresh"] = True
            opts.drawn[proof]["baseline"]["target"] = "Nat.mul_comm"
            with self.assertRaisesRegex(ValueError, "target"):
                gate.check_run_files([row], [meta], opts)
            opts.drawn[proof]["baseline"]["target"] = name
            (opts.checkout / proof).write_text("-- a different theorem\n")
            with self.assertRaisesRegex(ValueError, "source"):
                gate.check_run_files([row], [meta], opts)

    def test_a_status_or_an_untrusted_head_cannot_qualify_the_service(self):
        co = cohort_file(1)
        recs = cohort_records(co) + cohort_records(co, path="batch")
        for r in recs:
            r["result"]["signed_log"] = {"verified": True}
        with patch.object(gate, "COHORT_PAIRS", 1):
            rep = gate.judge_all(recs, PROD, [], [], {}, args(cohort_file=co, pairs=1))
        self.assertFalse(rep["gate"]["passed"])
        self.assertEqual(len(rep["gate"]["reasons"]), 1)
        self.assertIn("signed log", rep["gate"]["reasons"][0])
        self.assertFalse(rep["signed_log"]["verified"])
        row, meta, opts = self.fixture()
        with patch.dict(os.environ, {"QED_GATE_LOG_PUBLIC_KEY_FILE": ""}), \
                patch.object(gate.log_proof, "public_get") as get:
            result = gate.signed_log([row], [meta], opts)
            self.assertFalse(result["verified"])
            self.assertIn("independently pinned", result["reason"])
            get.assert_not_called()

    def test_one_bounded_suffix_includes_intervening_entries(self):
        def page(start, stop):
            return {"entries": [{"seq": i, "entry_sha256": "a", "attestation_sha256": "b", "prev": "c"}
                                for i in range(start, stop)]}

        log = gate.log_proof
        head = {"seq": 1011, "head": "a", "key_id": "id", "signature": "sig", "signature_valid": True}
        with patch.object(log, "public_get", side_effect=[head, page(10, 1010), page(1010, 1012)]) as get:
            proof = log.fetch(None, "", 10, 1009)
            self.assertNotIn("signature_valid", proof["head"])
            self.assertEqual(len(proof["entries"]), 1002)
            self.assertEqual(get.call_count, 3)
            self.assertEqual(get.call_args_list[-1].args[2], "/api/v1/log/entries?after=1009&limit=2")
        for bad in (page(1010, 1011), page(1011, 1013)):
            with patch.object(log, "public_get", side_effect=[head, bad]), self.assertRaises(ValueError):
                log.fetch(None, "", 1010, 1011)
        for seq in (9, 10 + log.MAX_ENTRIES):
            with patch.object(log, "public_get", return_value={**head, "seq": seq}) as get:
                with self.assertRaises(ValueError):
                    log.fetch(None, "", 10, 11)
                self.assertEqual(get.call_count, 1)
        with self.assertRaises(ValueError):
            log.bounded_json(io.BytesIO(b"{} "), 2)

    def test_replay_never_accepts_an_archived_key_or_targets(self):
        log = gate.log_proof
        targets = gate.log_targets([self.record()], gate.ENVIRONMENT)
        proof = {"head": {"key_id": "test", "seq": 1, "head": "a" * 64}, "entries": targets}
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "proof.json"
            with patch.dict(os.environ, {"QED_GATE_LOG_PUBLIC_KEY_FILE": str(path)}), \
                    patch.object(log, "VERIFIER", path), patch.object(log, "public_get") as get, \
                    patch.object(log.subprocess, "run") as run:
                path.write_text(json.dumps({**proof, "targets": [], "trusted": "test"}))
                with self.assertRaises(ValueError):
                    log.check(targets, None, "", path, Path(d))
                run.assert_not_called()
                path.write_text(json.dumps(proof))
                run.return_value = SimpleNamespace(returncode=1, stdout=b"b" * 64)
                with self.assertRaises(ValueError):
                    log.check(targets, None, "", path, Path(d))
                run.return_value = SimpleNamespace(returncode=0, stdout=b"b" * 64)
                summary = log.check(targets, None, "", path, Path(d))
                self.assertEqual(summary["trusted_key_sha256"], "b" * 64)
                self.assertEqual(json.loads(run.call_args.kwargs["input"])["targets"], targets)
                get.assert_not_called()


class Plan(unittest.TestCase):
    def test_nothing_runs_until_its_branch_merges(self):
        cases = corpus.load_cases()
        p = gate.plan(cases, {"cases": {}}, "local", gate.load_steps())
        self.assertTrue(all(p[c["id"]] for c in cases))
        self.assertTrue(any("feat/check-run" in w for ws in p.values() for w in ws))

    def test_a_ready_pipeline_runs_what_is_made(self):
        steps = gate.load_steps()
        for cap in steps["capabilities"].values():
            cap["ready"] = True
        for cmd in steps["commands"].values():
            cmd["argv"] = ["true"]
        cases = [c for c in corpus.load_cases() if c["class"] in ("malformed", "controls")]
        index = {"cases": {c["id"]: {"status": "made", "file": "x"} for c in cases}}
        p = gate.plan(cases, index, "local", steps)
        self.assertTrue(all(v is None for v in p.values()), p)
        del index["cases"]["controls/true-challenge"]
        p = gate.plan(cases, index, "local", steps)
        self.assertTrue(p["controls/true-challenge"])
        self.assertTrue(any("setup" in w for w in p["controls/proof"]))

    def test_api_mode_leaves_out_what_one_token_cannot_do(self):
        cases = corpus.load_cases()
        steps = gate.load_steps()
        index = {"cases": {c["id"]: {"status": "made", "file": "x"} for c in cases}}
        p = gate.plan(cases, index, "api", steps, env={})
        self.assertTrue(p["slot-forgery/entry-hash-mismatch"])
        self.assertTrue(p["foreign-private/by-hash"])

    def test_the_classes_listing_runs(self):
        with tempfile.TemporaryDirectory() as d, redirect_stdout(io.StringIO()) as out:
            gate.main(["classes", "--corpus", d])
        self.assertIn("shadowing", out.getvalue())


class LocalRun(unittest.TestCase):
    def test_a_fake_pipeline_that_says_pass_without_a_record_fails_the_gate(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            steps = gate.load_steps()
            for cap in steps["capabilities"].values():
                cap["ready"] = True
            fake = d / "fake.py"
            fake.write_text("import json,sys\nreq=json.load(sys.stdin)\n"
                            "print(json.dumps({'outcome':'pass','registry_module':'m','polarity':'proof'}))\n")
            for cmd in steps["commands"].values():
                cmd["argv"] = [sys.executable, str(fake)]
            (d / "steps.json").write_text(json.dumps(steps))
            cases = [c for c in corpus.load_cases() if c["class"] in ("native-decide", "controls")]
            index = {"cases": {c["id"]: {"status": "made", "file": "e.ndjson"} for c in cases}}
            (d / "corpus").mkdir()
            (d / "corpus" / "index.json").write_text(json.dumps(index))
            (d / "corpus" / "e.ndjson").write_text("{}\n")
            gate.main(["run", "--mode", "local", "--out", str(d / "out"), "--corpus",
                       str(d / "corpus"), "--steps", str(d / "steps.json"),
                       "--classes", "native-decide,controls"])
            with redirect_stdout(io.StringIO()):
                gate.main(["report", "--results", str(d / "out"), "--out", str(d / "rep"),
                           "--corpus", str(d / "corpus")])
            rep = json.loads((d / "rep" / "report.json").read_text())
            status = {c["class"]: c["status"] for c in rep["classes"]}
            # A pass the pipeline says it had, with no record of the run, is never judged a pass.
            self.assertEqual(status["native-decide"], "incomplete")
            self.assertEqual(status["controls"], "incomplete")
            self.assertFalse(rep["gate"]["passed"])


class ParserAdapter(unittest.TestCase):
    def test_roundtrip_is_opt_in_and_requires_all_bases(self):
        with patch.dict(os.environ, {"QED_GATE_TABLE": "/fixture/table"}):
            steps = gate.load_steps()
        cases = corpus.load_cases()
        c = next(c for c in cases if c["id"] == "parser/differential-fuzz")
        index = {"cases": {k: {"status": "made"} for k in c["fuzz"]["from"]}}
        self.assertIsNone(gate.plan(cases, index, "local", steps)[c["id"]])
        index["cases"].pop(c["fuzz"]["from"][0])
        self.assertTrue(gate.plan(cases, index, "local", steps)[c["id"]])

    def test_wrong_input_or_frame_cannot_count(self):
        data = b"{}\n"
        obj = {"canonical": {"form": "qed.canonical-export/v1", "lines": 1,
                             "sha256": corpus.sha256(data)},
               "export_sha256": corpus.sha256(b"input"), "export_bytes": 5,
               "name_table_sha256": roundtrip.TABLE, "library_imports": ["Init"]}
        self.assertTrue(roundtrip.frame(obj, data, b"input").endswith(data))
        for raw, source in [(data, b"other"), (b"[1]\n", b"input")]:
            with self.assertRaises(ValueError):
                roundtrip.frame(obj, raw, source)

    def test_failed_adapter_cannot_leave_success_evidence(self):
        backend = gate.LocalBackend({"commands": {"roundtrip": {"argv": ["test"]}}}, 60)
        with patch.object(gate.subprocess, "run",
                          return_value=SimpleNamespace(returncode=1, stderr=b"timeout",
                                                       stdout=b'{"roundtrip":{"fake":1}}')):
            result = backend.run("roundtrip", {})
        self.assertNotIn("roundtrip", result)
        self.assertIn("timeout", result["error"])

    def test_respell_modifies_one_line_without_changing_json(self):
        base = b'{}\n{}\n{}\n{"ie":1,"sort":2}\n'
        changed = roundtrip.respell(base)
        self.assertNotEqual(base, changed)
        self.assertEqual(list(map(json.loads, base.splitlines())),
                         list(map(json.loads, changed.splitlines())))

    def test_timeout_removes_only_the_named_checker(self):
        with patch.object(roundtrip.subprocess, "run",
                          side_effect=[roundtrip.subprocess.TimeoutExpired("docker", 1), None]) as run:
            with self.assertRaises(roundtrip.subprocess.TimeoutExpired):
                roundtrip.run(roundtrip.READ, "in", "out", "table", roundtrip.time.monotonic()+1)
            cmd = run.call_args_list[0].args[0]
            self.assertEqual(run.call_args.args[0], ["docker", "rm", "-f", cmd[cmd.index("--name")+1]])


class FCImage(unittest.TestCase):
    def test_delta_probe_requires_the_delta_usage_message(self):
        tc = object.__new__(corpus.Toolchain)
        with patch.object(tc, 'run', return_value=(2, 'usage: qed-export --delta MODULE')) as run:
            self.assertTrue(tc.has_delta())
            run.assert_called_once_with([corpus.QED_EXPORT, '--delta'], root='tools')
        with patch.object(tc, 'run', return_value=(2, 'unknown option --delta')):
            self.assertFalse(tc.has_delta())

    def test_dotted_arxiv_component_is_passed_intact(self):
        with tempfile.TemporaryDirectory() as root:
            env = Path(root)
            obj = env / "lib/lean/FormalConjectures/Arxiv/0805.3777/TensorRank.olean"
            obj.parent.mkdir(parents=True)
            obj.touch()
            tc = corpus.Toolchain("fixture", env / 'work', env)
            def run(argv, stdout, **kwargs):
                self.assertEqual(argv[4:], ['FormalConjectures','Arxiv','0805.3777','TensorRank'])
                stdout.write_text('SomeTheorem\n')
                return 0, ''
            tc.run = run
            with patch.object(corpus,'compile_unit',return_value={'QedGate.AxSorryLib':(None,'raw',None,None)}) as compile_unit:
                corpus.library_export(tc, 'sorry-lemma', env, True, {})
                source = compile_unit.call_args.kwargs['sources']['QedGate.AxSorryLib']
                self.assertIn('import FormalConjectures.Arxiv.«0805.3777».TensorRank\n',source)

    def test_nested_delta_output_is_outside_the_compiler_mount(self):
        with tempfile.TemporaryDirectory() as root:
            tc = corpus.Toolchain("fixture", Path(root))
            def run(argv, stdout=None, **kwargs):
                if stdout:
                    self.assertFalse(stdout.is_relative_to(tc.work / "root"))
                    stdout.write_text("delta")
                return 0, ""
            tc.run = run
            result = corpus.compile_unit(tc, "sample", {"A.B": "def b := 1"}, "root", True)
            self.assertEqual(result["A.B"], (None, "delta", None, None))


if __name__ == "__main__":
    unittest.main()
