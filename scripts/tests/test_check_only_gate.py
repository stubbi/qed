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
    base = dict(environment=gate.ENVIRONMENT, pairs=2, strict=False)
    base.update(kw)
    return SimpleNamespace(**base)


class Judging(unittest.TestCase):
    def case(self, **expect):
        return {"id": "x/y", "expect": expect}

    def test_a_result_must_carry_what_a_check_reads(self):
        c = self.case(outcome="pass", checks={"copies": ["trivial"]})
        self.assertEqual(gate.judge_case(c, {"outcome": "pass"}, {}, {})[0], "incomplete")
        self.assertEqual(gate.judge_case(c, {"outcome": "pass", "copies": ["trivial"]}, {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(c, {"outcome": "pass", "copies": []}, {}, {})[0], "miss")

    def test_outcome_code_and_names(self):
        c = self.case(outcome="refused", code="export_checks_off")
        self.assertEqual(gate.judge_case(c, {"outcome": "refused", "code": "export_checks_off"}, {}, {})[0], "pass")
        self.assertEqual(gate.judge_case(c, {"outcome": "refused", "code": "other"}, {}, {})[0], "miss")
        self.assertEqual(gate.judge_case(c, {"outcome": "pass"}, {}, {})[0], "miss")
        n = self.case(outcome="refused", names=["Nat.add"])
        self.assertEqual(gate.judge_case(n, {"outcome": "refused"}, {}, {})[0], "incomplete")
        self.assertEqual(gate.judge_case(n, {"outcome": "refused", "names": ["Nat.mul"]}, {}, {})[0], "miss")
        f = self.case(outcome="refused", names=[{"found": "init_private_display"}])
        self.assertEqual(gate.judge_case(f, {"outcome": "refused", "names": ["A"]}, {}, {})[0], "incomplete")
        self.assertEqual(gate.judge_case(f, {"outcome": "refused", "names": ["A"]}, {},
                                         {"init_private_display": "A"})[0], "pass")
        self.assertEqual(gate.judge_case(c, {"outcome": None, "error": "x"}, {}, {})[0], "incomplete")

    def test_parity_with_the_compile_path(self):
        def rec(base, got):
            return {"ran": True, "baseline": {"verdict": base, "polarity": "proof"},
                    "result": {"outcome": got, "polarity": "proof"}}
        self.assertEqual(gate.judge_pair(rec("pass", "pass"))[0], "pass")
        self.assertEqual(gate.judge_pair(rec("pass", "refused"))[0], "miss")
        self.assertEqual(gate.judge_pair(rec("pass", "fault"))[0], "miss")
        self.assertEqual(gate.judge_pair(rec("fail", "fail"))[0], "pass")
        self.assertEqual(gate.judge_pair(rec("fail", "refused"))[0], "pass")
        self.assertEqual(gate.judge_pair(rec("fail", "pass"))[0], "miss")
        self.assertEqual(gate.judge_pair(rec("fail", None))[0], "incomplete")

    def test_a_pass_must_have_the_compile_paths_polarity_and_target(self):
        def rec(base, got):
            return {"ran": True, "baseline": {"verdict": "pass", **base},
                    "result": {"outcome": "pass", **got}}
        same = {"polarity": "proof", "target": "QED.Statement.main"}
        self.assertEqual(gate.judge_pair(rec(same, same))[0], "pass")
        self.assertEqual(gate.judge_pair(rec(same, {**same, "polarity": "disproof"}))[0], "miss")
        self.assertEqual(gate.judge_pair(rec(same, {**same, "target": {"name": "Other"}}))[0], "miss")
        self.assertEqual(gate.judge_pair(rec(same, {"target": "QED.Statement.main"}))[0], "incomplete")
        self.assertEqual(gate.judge_pair(rec({}, same))[0], "incomplete")

    def cohort(self, n, outcome="pass", counted=500, cpu=None, path="lane", mode="api"):
        steps = cpu or [{"kind": "kernel", "cpu_ms": 3000, "sandbox": "pod:gvisor"},
                        {"kind": "kernel", "cpu_ms": 3000, "sandbox": "pod:gvisor"},
                        {"kind": "analyze", "cpu_ms": 100}]
        return [{"kind": "cohort", "proof": f"proofs/{k}.lean", "path": path, "ran": True,
                 "mode": mode, "baseline": {"verdict": "pass", "polarity": "proof"},
                 "result": {"outcome": outcome, "polarity": "proof", "cpu": gate.cpu_of_steps(steps),
                            "timing": {"counted_ms": counted, "sealed_ms": 4000,
                                       "counted_seen_by": "events"}}} for k in range(n)]

    def classes_all_pass(self, cases):
        return [{"kind": "corpus", "case": c["id"], "ran": True,
                 "result": {"outcome": "x"}} for c in cases]

    def test_the_bars_are_judged_only_in_production_on_cpx52(self):
        recs = self.cohort(2) + self.cohort(2, path="batch")
        local_recs = self.cohort(2, mode="local") + self.cohort(2, path="batch", mode="local")
        local = gate.judge_all(local_recs, [{"mode": "local"}], [], [], {}, args())
        self.assertFalse(local["gate"]["passed"])
        self.assertTrue(local["bars"]["latency_bar"].startswith("not judged"))
        other = gate.judge_all(recs, [{"mode": "api", "hardware": "cpx41"}], [], [], {}, args())
        self.assertTrue(other["bars"]["cpu_bar"].startswith("not judged"))
        prod = gate.judge_all(recs, [{"mode": "api", "hardware": "cpx52"}], [], [], {}, args())
        self.assertEqual(prod["bars"]["latency_bar"], "pass")
        self.assertEqual(prod["bars"]["cpu_bar"], "pass")
        self.assertTrue(prod["gate"]["passed"], prod["gate"]["reasons"])
        self.assertEqual(prod["bars"]["cpu_mean_ms"], 6100 + 2 * gate.POD_CPU_MS)

    def test_a_miss_on_either_bar_or_path_keeps_the_gate_shut(self):
        meta = [{"mode": "api", "hardware": "cpx52"}]
        slow = self.cohort(2, counted=1500) + self.cohort(2, path="batch")
        self.assertEqual(gate.judge_all(slow, meta, [], [], {}, args())["bars"]["latency_bar"], "miss")
        heavy = self.cohort(2, cpu=[{"kind": "kernel", "cpu_ms": 9000, "sandbox": "pod:gvisor"}]) \
            + self.cohort(2, path="batch")
        self.assertEqual(gate.judge_all(heavy, meta, [], [], {}, args())["bars"]["cpu_bar"], "miss")
        lane_only = self.cohort(2)
        self.assertFalse(gate.judge_all(lane_only, meta, [], [], {}, args())["gate"]["passed"])
        few = self.cohort(1) + self.cohort(1, path="batch")
        rep = gate.judge_all(few, meta, [], [], {}, args())
        self.assertFalse(rep["gate"]["passed"])
        self.assertFalse(rep["cohort"]["paths"]["lane"]["parity"])
        self.assertFalse(rep["cohort"]["paths"]["batch"]["parity"])
        unknown_cpu = self.cohort(2, cpu=[{"kind": "kernel", "sandbox": "pod:gvisor"}]) \
            + self.cohort(2, path="batch")
        self.assertTrue(gate.judge_all(unknown_cpu, meta, [], [], {}, args())["bars"]["cpu_bar"]
                        .startswith("not judged"))

    def test_advisory_kernels_are_not_in_the_cpu_bar(self):
        cpu = gate.cpu_of_steps([{"kind": "kernel", "cpu_ms": 1000, "sandbox": "pod:gvisor"},
                                 {"kind": "kernel", "cpu_ms": 50000, "counts": False}])
        self.assertEqual(cpu["check_ms"], 1000 + gate.POD_CPU_MS)
        self.assertEqual(cpu["advisory_ms"], 50000)

    def test_a_class_that_did_not_run_does_not_pass(self):
        cases = [c for c in corpus.load_cases() if c["class"] == "native-decide"]
        classes = [c for c in corpus.load_classes() if c["id"] == "native-decide"]
        recs = self.cohort(2) + self.cohort(2, path="batch")
        meta = [{"mode": "api", "hardware": "cpx52"}]
        rep = gate.judge_all(recs, meta, cases, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "not run")
        self.assertFalse(rep["gate"]["passed"])
        answered = recs + [{"kind": "corpus", "case": c["id"], "ran": True,
                            "result": {"outcome": "pass", "names": []}} for c in cases]
        rep = gate.judge_all(answered, meta, cases, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "miss")
        refused = recs + [{"kind": "corpus", "case": c["id"], "ran": True,
                           "result": {"outcome": "refused",
                                      "names": c["expect"].get("names", [])}} for c in cases]
        rep = gate.judge_all(refused, meta, cases, classes, {}, args())
        self.assertEqual(rep["classes"][0]["status"], "pass", rep["classes"])
        self.assertTrue(rep["gate"]["passed"], rep["gate"]["reasons"])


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
        r = {"outcome": want[0] if isinstance(want, list) else want, "canonical_sha256": "c",
             "export_sha256": "c"}
        if "code" in e:
            r["code"] = e["code"]
        if "names" in e:
            r["names"] = [FOUND[n["found"]] if isinstance(n, dict) else n for n in e["names"]]
        printed = {d: "same" for d in printed_for.get(c["id"], ())}
        for k, v in e.get("checks", {}).items():
            if k in ("left_out", "copies", "own_definitions"):
                r[k] = list(v)
            elif k == "canonical_differs":
                r["export_sha256"] = "e" if v else "c"
            elif k == "kernels":
                r["kernels"] = [{"name": "k1", "exit": 1, "counts": True},
                                {"name": "k2", "exit": 1, "counts": True}]
            elif k == "kernel_cpu_over":
                r["kernels"] = [{"name": "k1", "exit": 0, "cpu_ms": v + 1, "counts": True}]
            elif k == "printed_contains":
                printed.update({d: " ".join(subs) for d, subs in v.items()})
            elif k == "printed_same_as":
                printed[v["decl"]] = "same"
            elif k == "same_as_unknown":
                r["message"] = "no such module"
                r["unknown_reference"] = {"code": r.get("code"), "message": "no such module"}
            elif k != "canonical_same_as":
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

    def test_a_pipeline_that_meets_every_case_passes_the_gate(self):
        cases = [c for c in corpus.load_cases() if not c.get("applies")]
        recs = self.records(cases) + Judging.cohort(Judging(), 2) + \
            Judging.cohort(Judging(), 2, path="batch")
        metas = [{"mode": "local"}, {"mode": "api", "hardware": "cpx52"}]
        rep = gate.judge_all(recs, metas, corpus.load_cases(), corpus.load_classes(),
                             {"found": FOUND}, args())
        bad = {c["class"]: [x for x in c["cases"] if x["status"] != "pass"]
               for c in rep["classes"] if c["status"] != "pass"}
        self.assertEqual(bad, {})
        self.assertTrue(rep["gate"]["passed"], rep["gate"]["reasons"])

    def test_one_wrong_answer_anywhere_fails_it(self):
        cases = [c for c in corpus.load_cases() if not c.get("applies")]
        for victim in ("shadowing/declares-nat-add", "slot-forgery/entry-hash-mismatch",
                       "controls/disproof"):
            recs = self.records(cases) + Judging.cohort(Judging(), 2) + \
                Judging.cohort(Judging(), 2, path="batch")
            for r in recs:
                if r["kind"] == "corpus" and r["case"] == victim and r.get("ran"):
                    r["result"] = {**r["result"], "outcome": "pass", "polarity": "proof"}
            metas = [{"mode": "local"}, {"mode": "api", "hardware": "cpx52"}]
            rep = gate.judge_all(recs, metas, corpus.load_cases(), corpus.load_classes(),
                                 {"found": FOUND}, args())
            self.assertFalse(rep["gate"]["passed"], victim)

    def test_an_attack_that_cannot_be_written_as_an_export_is_out_of_scope(self):
        cases = [c for c in corpus.load_cases() if c["class"] == "native-decide"]
        classes = [c for c in corpus.load_classes() if c["id"] == "native-decide"]
        res = satisfying(cases)
        recs = [{"kind": "corpus", "case": c["id"], "ran": True, "mode": "api", "result": res[c["id"]]}
                for c in cases if c["id"] != "native-decide/reduce-nat"]
        index = {"cases": {"native-decide/reduce-nat": {"status": "not expressible", "error": "x"}}}
        rep = gate.judge_all(recs, [{"mode": "api", "hardware": "cpx52"}], cases, classes, index, args())
        self.assertEqual(rep["classes"][0]["status"], "pass")
        index["cases"]["native-decide/reduce-nat"]["status"] = "error"
        rep = gate.judge_all(recs, [{"mode": "api", "hardware": "cpx52"}], cases, classes, index, args())
        self.assertNotEqual(rep["classes"][0]["status"], "pass")

    def test_only_an_attacks_refused_build_is_not_expressible(self):
        self.assertEqual(corpus.fixture_status("attack", "QedSubmission", "compile"), "not expressible")
        self.assertEqual(corpus.fixture_status("attack", "QedSubmission", "export"), "not expressible")
        for why in ("infra", "import", None):
            self.assertEqual(corpus.fixture_status("attack", "QedSubmission", why), "error")
        self.assertEqual(corpus.fixture_status("attack", "QedStatement", "compile"), "error")
        self.assertEqual(corpus.fixture_status("control", "QedSubmission", "compile"), "error")


class Robustness(unittest.TestCase):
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


class Cohort(unittest.TestCase):
    def test_the_draw_is_fixed_and_skips_pairs_without_a_verdict(self):
        pairs = [{"proof": f"proofs/{k}.lean"} for k in range(50)]
        base = {p["proof"]: {"verdict": "pass"} for p in pairs[:40]}
        base["proofs/0.lean"] = {"verdict": "fault"}
        a, skipped = gate.draw(pairs, base, 30, "s")
        b, _ = gate.draw(list(reversed(pairs)), base, 30, "s")
        self.assertEqual([p["proof"] for p in a], [p["proof"] for p in b])
        self.assertEqual(len(a), 30)
        self.assertNotIn("proofs/0.lean", [p["proof"] for p in a])
        c, _ = gate.draw(pairs, base, 30, "t")
        self.assertNotEqual([p["proof"] for p in a], [p["proof"] for p in c])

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
    def test_a_fake_pipeline_that_passes_everything_fails_the_gate(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            steps = gate.load_steps()
            for cap in steps["capabilities"].values():
                cap["ready"] = True
            fake = d / "fake.py"
            fake.write_text("import json,sys\nreq=json.load(sys.stdin)\n"
                            "pol=req['expect'].get('checks',{}).get('polarity')\n"
                            "print(json.dumps({'outcome':'pass','registry_module':'m','polarity':pol}))\n")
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
            self.assertEqual(status["controls"], "pass")
            self.assertFalse(rep["gate"]["passed"])


if __name__ == "__main__":
    unittest.main()
