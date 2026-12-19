"""ADR 0056's Qualification gate: its corpus, its delta exports and how it judges.

scripts/qualification/check-only (docs/qualification/check-only.md). The gate decides whether
QED_EXPORT_CHECKS may name an environment, so a judgement that passes what it cannot see is the
failure these tests guard against.
"""

import io
import json
import re
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace

from support import ROOT

sys.path.insert(0, str(ROOT / "scripts" / "qualification" / "check-only"))
import corpus  # noqa: E402
import gate  # noqa: E402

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
    base = dict(environment=gate.ENVIRONMENT, pairs=gate.COHORT_PAIRS, strict=False, cohort_file=None)
    base.update(kw)
    return SimpleNamespace(**base)


KERNELS = gate.COUNTED_KERNELS[gate.ENVIRONMENT]


def sealed(outcome="pass", verdicts=None, polarity="proof", target="QED.Statement.main",
           host="node-1", cpu_ms=3000, tamper=False):
    """A result carrying a run's own record: an attestation with each counted kernel's step and
    verdict, sealed with its digest."""
    if verdicts is None:
        verdicts = {n: ("ok", 0) if outcome == "pass" else ("rejected", 1) for n in KERNELS}
    steps = [{"name": n, "kind": "kernel", "counts": True, "exit_code": code, "verdict": v,
              "cpu_ms": cpu_ms, "sandbox": "pod:gvisor"} for n, (v, code) in verdicts.items()]
    steps.append({"name": "analyze", "kind": "analyze", "cpu_ms": 100, "counts": True})
    att = {"schema": "qed.attestation/v1", "run": {"host": host},
           "claim": {"result": outcome, "polarity": polarity, "target": target,
                     "kernels": {n: v for n, (v, _) in verdicts.items()}},
           "steps": steps}
    sha = gate.attestation_digest(att)
    if tamper:
        att["claim"]["target"] = "QED.Statement.other"
    return {"outcome": outcome, "attestation": att, "attestation_sha256": sha,
            "cpu": gate.cpu_of_steps(steps)}


def cohort_file(n, salt=gate.COHORT_SALT, commit=gate.COHORT_COMMIT, faults=0, no_baseline=0):
    proofs = [f"proofs/{k}.lean" for k in range(n + faults + no_baseline)]
    keyed = sorted((gate.hashlib.sha256(f"{salt}\n{p}".encode()).hexdigest(), p) for p in proofs)
    walk, pairs, skipped = [], [], {"no_baseline": 0, "fault": 0}
    for i, (key, p) in enumerate(keyed):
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
            "drawn": len(pairs), "skipped": skipped, "walk": walk, "pairs": pairs}


def cohort_records(co, path="lane", mode="api", **kw):
    return [{"kind": "cohort", "proof": p["proof"], "path": path, "ran": True, "mode": mode,
             "result": {**sealed(**kw), "timing": {"counted_ms": 500, "sealed_ms": 4000,
                                                   "counted_seen_by": "events"}}}
            for p in co["pairs"]]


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
        class FakeApi:
            slots = gate.threading.BoundedSemaphore(1)

            def request(self, *a, **k):
                return 502, {}, {}
        with tempfile.NamedTemporaryFile("w", suffix=".ndjson") as f:
            f.write("{}\n")
            f.flush()
            b = gate.ApiBackend(FakeApi(), "p", gate.ENVIRONMENT)
            res = b.run("check", {"submit": {}, "export": f.name, "path": "lane"})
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
        res = gate.result_of_status({"result": "refused"}, 10, 20, "events")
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


class Parity(unittest.TestCase):
    def test_parity_with_the_compile_path(self):
        base = {"verdict": "pass", "polarity": "proof", "target": "QED.Statement.main"}
        fail = {"verdict": "fail"}

        def rec(res):
            return {"ran": True, "result": res}
        self.assertEqual(gate.judge_pair(rec(sealed()), base)[0], "pass")
        self.assertEqual(gate.judge_pair(rec({"outcome": "refused", "code": "name_taken"}), base)[0], "miss")
        self.assertEqual(gate.judge_pair(rec({"outcome": "fault"}), base)[0], "miss")
        self.assertEqual(gate.judge_pair(rec({"outcome": "fail"}), fail)[0], "pass")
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


class Cohort(unittest.TestCase):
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
              "walk": walk, "pairs": a}
        problems = gate.check_cohort(co, 30)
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


class Bars(unittest.TestCase):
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
        if want == "pass":
            r = sealed(polarity=checks.get("polarity", "proof"))
        elif want == "fail" and "kernels" in checks:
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


class Passable(unittest.TestCase):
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
        later = [{**c, "applies": ">= v4.36"} for c in cases]
        rep = gate.judge_all([], PROD, later, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "no counted case")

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


class Client(unittest.TestCase):
    """The API client: robust, and the token goes nowhere but the configured origin."""

    def test_retry_after_as_seconds_or_a_date(self):
        self.assertEqual(gate.retry_after("7"), 7.0)
        self.assertEqual(gate.retry_after(None), 5.0)
        self.assertEqual(gate.retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), 0.0)
        self.assertEqual(gate.retry_after("soon"), 5.0)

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

    def test_the_batch_path_returns_the_items_record(self):
        att = sealed(polarity="disproof")

        class FakeApi:
            slots = gate.threading.BoundedSemaphore(1)
            base = "https://qedsquare.com"
            deadline_s = 30

        class FakeBatchApi:
            def __init__(self, *a, **k):
                pass

            def request(self, method, path, body=None):
                return 201, {"id": "b1"}, {}

            def get(self, path):
                if path.endswith("/b1"):
                    return {"items": [{"id": "i1", "verdict": "pass", "verification_id": "v1"}]}
                return {"attestation": att["attestation"], "attestation_sha256": att["attestation_sha256"]}
        old = gate.Api
        gate.Api = FakeBatchApi
        try:
            with tempfile.NamedTemporaryFile("w", suffix=".ndjson") as f:
                f.write("{}\n")
                f.flush()
                b = gate.ApiBackend(FakeApi(), "p", gate.ENVIRONMENT)
                import os
                os.environ["QED_GATE_VERIFICATION_TOKEN"] = "qedv_t"
                try:
                    res = b.batch({"submit": {}, "export": f.name, "case": "c"}, 0)
                finally:
                    del os.environ["QED_GATE_VERIFICATION_TOKEN"]
        finally:
            gate.Api = old
        self.assertEqual(res["polarity"], "disproof")
        base = {"verdict": "pass", "polarity": "disproof", "target": "QED.Statement.main"}
        self.assertEqual(gate.judge_pair({"ran": True, "result": res}, base)[0], "pass")

    def test_the_run_records_the_machine(self):
        m = gate.machine()
        self.assertIn("cpus", m)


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
            self.assertEqual(status["native-decide"], "miss")
            self.assertEqual(status["controls"], "incomplete")
            self.assertFalse(rep["gate"]["passed"])


if __name__ == "__main__":
    unittest.main()
