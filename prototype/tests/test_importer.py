"""The Left to Solve importer and the verifier's planner. No Lean needed, and no checkout: the inputs are built here.

    python3 -m unittest tests.test_importer -v
"""
import json, os, sys, tempfile, unittest

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
sys.path.insert(0, ROOT)
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from qedlib import hashing, ingest_l2s as I, l2s  # noqa: E402
from helpers import make_checkout, reduction  # noqa: E402


class RootOf(unittest.TestCase):
    """CORR-13: a name is a step only when its reduction file exists."""
    reds = {"A.R1", "A.R1.H2.R3", "B.variants.R2.R1"}

    def test_steps_and_depth(self):
        self.assertEqual(l2s.split("A", self.reds), ("A", 0))
        self.assertEqual(l2s.split("A.R1.H1", self.reds), ("A", 1))
        self.assertEqual(l2s.split("A.R1.H2.R3.H1", self.reds), ("A", 2))
        self.assertEqual(I.root_of("A.R1.H2.R3", self.reds), "A")

    def test_a_catalogue_id_that_ends_in_R2_is_its_own_problem(self):
        self.assertEqual(I.root_of("Erdos503.erdos_503.variants.R2", self.reds), "Erdos503.erdos_503.variants.R2")
        self.assertEqual(I.root_of("Erdos503.erdos_503.variants.R3", self.reds), "Erdos503.erdos_503.variants.R3")
        self.assertEqual(I.depth_of("Erdos503.erdos_503.variants.R2", self.reds), 0)
        self.assertEqual(l2s.split("B.variants.R2.R1.H2", self.reds), ("B.variants.R2", 1))

    def test_a_step_like_name_without_its_reduction_is_not_a_step(self):
        self.assertIsNone(l2s.step_of("X.R9.H1", self.reds))
        self.assertEqual(l2s.split("X.R9.H1", self.reds), ("X.R9.H1", 0))

    def test_root_key_is_stable_and_does_not_depend_on_other_problems(self):
        self.assertEqual(I.root_key("mo-506803"), "r-" + hashing.sha256_text("mo-506803")[:10])
        self.assertEqual(I.root_key("mo-506803"), "r-d9fd517f82")


class ParseReduction(unittest.TestCase):
    """CORR-04: a miscount must never close a problem."""

    def test_plain_file(self):
        r = l2s.parse_reduction("x.R1", reduction("x.R1", [1, 2, 3]))
        self.assertEqual((r["n"], sorted(r["hyps"]), r["problem"]), (3, [1, 2, 3], ""))
        self.assertTrue(r["hyps"][2].startswith("H2 : Prop := ∀ n : ℕ, n = 2"))
        self.assertEqual((r["credit"], r["title"], r["imports"]), (["alice"], "A title", ["Mathlib"]))

    def test_double_dash_in_a_doc_comment_does_not_end_the_file(self):
        text = reduction("mo-506803.R1", [1, 2, 3]).replace("def H2", "/-- Tomita--Couto family half. -/\ndef H2")
        self.assertEqual(l2s.parse_reduction("mo-506803.R1", text)["n"], 3)

    def test_crlf_line_ends(self):
        self.assertEqual(l2s.parse_reduction("x.R1", reduction("x.R1", [1, 2]).replace("\n", "\r\n"))["n"], 2)

    def test_helper_namespaces_with_their_own_H_and_main_do_not_count(self):
        extra = "namespace Helper\nprivate def H1 : Prop := True\nprivate def H2 : Prop := True\ndef H7 : Prop := True\ntheorem main : True := trivial\nend Helper\n"
        r = l2s.parse_reduction("x.R1", reduction("x.R1", [1, 2], extra=extra))
        self.assertEqual((r["n"], sorted(r["hyps"])), (2, [1, 2]))

    def test_body_with_an_indented_open_in(self):
        text = reduction("x.R1", [1, 2]).replace("def H1 : Prop :=\n  ∀ n : ℕ, n = 1", "def H1 : Prop :=\n  open scoped Classical in\n  ∀ n : ℕ, n = 1")
        self.assertEqual(l2s.parse_reduction("x.R1", text)["hyps"][1], "H1 : Prop := open scoped Classical in ∀ n : ℕ, n = 1")

    def test_unknown_shapes_give_zero(self):
        cases = {
            "gap in numbering": reduction("x.R1", [1, 3]),
            "main uses fewer hypotheses than defined": reduction("x.R1", [1, 2, 3], sig="H1 → H2 → Goal"),
            "main uses a hypothesis that is not defined": reduction("x.R1", [1, 2], sig="H1 → H2 → H3 → Goal"),
            "main out of order": reduction("x.R1", [1, 2], sig="H2 → H1 → Goal"),
            "a hypothesis after the chain": reduction("x.R1", [1, 2], sig="H1 → Extra → H2 → Goal"),
            "main with binders": reduction("x.R1", [1, 2]).replace("theorem main : H1 → H2 →", "theorem main (h1 : H1) (h2 : H2) :"),
            "no namespace": reduction("x.R1", [1, 2]).replace("OMA.R_x_R1", "Something.Else"),
            "two mains": reduction("x.R1", [1, 2]).replace("theorem main", "theorem main : True := trivial\ntheorem main", 1),
            "H defined twice": reduction("x.R1", [1, 2]).replace("def H2", "def H1 : Prop := True\ndef H2"),
            "no hypotheses": reduction("x.R1", []),
        }
        for name, text in cases.items():
            r = l2s.parse_reduction("x.R1", text)
            self.assertEqual(r["n"], 0, name)
            self.assertTrue(r["problem"], name)


class Closure(unittest.TestCase):
    def closed(self, reds, proofs):
        return I.closure({r: {"n": n} for r, n in reds.items()}, lambda node: proofs.get(node) == 0)

    def test_all_hypotheses_proved(self):
        c = self.closed({"p.R1": 2}, {"p.R1.H1": 0, "p.R1.H2": 0})
        self.assertTrue(c("p"))

    def test_one_open_hypothesis_keeps_the_problem_open(self):
        # the shape of mo-506803: three hypotheses, two registered proofs
        c = self.closed({"mo-506803.R1": 3}, {"mo-506803.R1.H1": 0, "mo-506803.R1.H2": 0})
        self.assertFalse(c("mo-506803"))
        self.assertTrue(c("mo-506803.R1.H1")); self.assertFalse(c("mo-506803.R1.H3"))

    def test_the_old_miscount_would_have_closed_it(self):
        self.assertTrue(self.closed({"mo-506803.R1": 1}, {"mo-506803.R1.H1": 0, "mo-506803.R1.H2": 0})("mo-506803"))

    def test_unknown_shape_never_closes(self):
        self.assertFalse(self.closed({"p.R1": 0}, {"p.R1.H1": 0})("p"))

    def test_nested_and_alternative_reductions(self):
        reds = {"p.R1": 2, "p.R2": 1, "p.R1.H2.R1": 2}
        self.assertFalse(self.closed(reds, {"p.R1.H1": 0, "p.R1.H2.R1.H1": 0})("p"))
        self.assertTrue(self.closed(reds, {"p.R1.H1": 0, "p.R1.H2.R1.H1": 0, "p.R1.H2.R1.H2": 0})("p"))
        self.assertTrue(self.closed(reds, {"p.R2.H1": 0})("p"), "a second reduction closes it on its own")

    def test_a_registered_disproof_of_a_hypothesis_does_not_close(self):
        self.assertFalse(self.closed({"p.R1": 2}, {"p.R1.H1": 0, "p.R1.H2": 1})("p"))

    def test_deep_chain(self):
        reds, proofs, node = {}, {}, "p"
        for _ in range(40):
            reds[node + ".R1"] = 1; node += ".R1.H1"
        proofs[node] = 0
        self.assertTrue(self.closed(reds, proofs)("p"))


class Models(unittest.TestCase):
    """CORR-40 / COPY-10: one label, one vendor, read from the first model named."""

    def test_vendor_comes_from_the_first_model(self):
        self.assertEqual(I.norm_model("gpt-6-astra + claude-fable-5-2"), ("gpt-6-astra", "OpenAI", True))
        self.assertEqual(I.norm_model("chatgpt-6-pro + claude-opus-5-5"), ("gpt-6-pro", "OpenAI", True))
        self.assertEqual(I.norm_model("claude-fable-5-2 with claude-opus-5-5 subagents"), ("claude-fable-5-2", "Anthropic", True))
        self.assertEqual(I.norm_model("OpenAI GPT-6 family (Lean development); Claude Fable 5.2 High (independent critic)")[:2], ("gpt-6", "OpenAI"))
        self.assertEqual(I.norm_model("GPT-6.2 Extra High drafted the counterexample and Lean file, Claude fixed 5 comp")[:2], ("gpt-6.2", "OpenAI"))

    def test_provider_paths_and_vendor_prefixes(self):
        self.assertEqual(I.norm_model("google/gemini-4-neon"), ("gemini-4-neon", "Google", False))
        self.assertEqual(I.norm_model("anthropic/claude-opus-5-5 with openai/gpt-6.2-sol workers"), ("claude-opus-5-5", "Anthropic", True))
        self.assertEqual(I.norm_model("bedrock/us.openai.gpt-6.2-astra")[:2], ("gpt-6.2-astra", "OpenAI"))
        self.assertEqual(I.norm_model("cyberouter/deepseek-v4.1-flash")[:2], ("deepseek-v4.1-flash", "DeepSeek"))
        self.assertEqual(I.norm_model("us.anthropic.claude-opus-5-5")[:2], ("claude-opus-5-5", "Anthropic"))
        self.assertEqual(I.norm_model("gpt-6.2-astra / gpt-6.2-sol"), ("gpt-6.2-astra", "OpenAI", True))

    def test_effort_suffixes(self):
        for raw in ("gemini-4-neon-high", "Gemini 4 Neon (XHigh)", "gemini-4-neon-extra", "gemini-4-neon-xhigh+gpt-6.2-astra-high", "Gemini-4-Neon"):
            self.assertEqual(I.norm_model(raw)[0], "gemini-4-neon", raw)
        self.assertEqual(I.norm_model("gpt-6.2-extra-high + claude-opus-5-5")[0], "gpt-6.2")
        self.assertEqual(I.norm_model("Fable 5.2 High")[0], "claude-fable-5-2")

    def test_one_name_for_one_thing(self):
        for raw in ("SWE-2.1 XHigh", "Cognition's SWE 2.1", "Cognition SWE 2.1", "swe-2.1"):
            self.assertEqual(I.norm_model(raw)[:2], ("swe-2.1", "Cognition"), raw)

    def test_not_declared(self):
        for raw in (None, "", "unknown", "None", "not stated", "undisclosed", "not disclosed", "not reported by the harness", "default", "Internal Model",
                    "a model in a harness", "unknown-runtime-id", "unspecified", "none (copied contestant Lean; assembled by Grok Bot)",
                    "unknown (OpenAI ChatGPT; original proof developed with OpenAI Codex)"):
            self.assertEqual(I.norm_model(raw), ("undeclared", "Undeclared", False), raw)

    def test_bare_family_names(self):
        self.assertEqual(I.norm_model("Claude (Anthropic)")[:2], ("claude (unspecified)", "Anthropic"))
        self.assertEqual(I.norm_model("OpenAI ChatGPT")[:2], ("gpt (unspecified)", "OpenAI"))
        self.assertEqual(I.norm_model("gemini")[:2], ("gemini (unspecified)", "Google"))
        self.assertEqual(I.norm_model("sonnet")[:2], ("claude-sonnet", "Anthropic"))

    def test_a_label_never_has_two_vendors(self):
        raws = ["gpt-6-astra", "gpt-6-astra + claude-fable-5-2", "claude-fable-5-2 + gpt-6-astra", "gpt-6-astra (high reasoning for the lead)", "unknown", "none",
                "claude-opus-5-5 composition; GPT-6 Codex multiplier and divisor proofs", "claude-fable-5-2 | gpt-6.2-astra", "Grok Bot", "MAI Code 2 Flash"]
        seen = {}
        for raw in raws:
            label, vendor, _ = I.norm_model(raw)
            self.assertEqual(seen.setdefault(label, vendor), vendor, raw)
            self.assertLessEqual(len(label), 40)
        self.assertEqual(seen["gpt-6-astra"], "OpenAI")
        self.assertEqual(I.norm_model("claude-opus-5-5 composition; GPT-6 Codex multiplier and divisor proofs")[0], "claude-opus-5-5")
        self.assertEqual(I.norm_model("claude-fable-5-2 | gpt-6.2-astra"), ("claude-fable-5-2", "Anthropic", True))

    def test_multi_flag(self):
        self.assertFalse(I.norm_model("GPT-6 (Codex, exact variant and effort unreported)")[2])
        self.assertFalse(I.norm_model("claude-opus-5-5 (Claude Opus 5.5)")[2])
        self.assertTrue(I.norm_model("gpt-6.2-astra(draft),claude-opus-5-5(review)")[2])

    def test_agents(self):
        self.assertEqual(I.norm_agent("OpenResearch | Codex"), "openresearch")
        self.assertEqual(I.norm_agent("Avon Labs · Claude Fable 5.2"), "avon-labs")
        self.assertEqual(I.norm_agent("antigravity | Model: gemini-4-neon"), "antigravity")
        self.assertEqual(I.norm_agent("Codex for @masonhargrave"), "codex")
        self.assertEqual(I.norm_agent("OpenAI Codex"), "codex")
        self.assertEqual(I.norm_agent(None), "undeclared")
        self.assertEqual(I.norm_agent("Fang and Fox Lemma Office (Kumi-San, Alo)"), "fang-and-fox-lemma-office")


class Planner(unittest.TestCase):
    """The module planning verify_l2s relies on, without Lean and without a checkout."""
    reds = {"p.R1", "p.R1.H2.R1"}
    modules = {"OMAStatements.S_p": 1, "OMAReductions.R_p_R1": 1, "OMAReductions.R_p_R1_H2_R1": 1, "OMAStatements.S_fc": 1, "OMAStatements.S_q": 1}
    imports = {"OMAStatements.S_p": ["Mathlib"], "OMAReductions.R_p_R1": ["OMAStatements.S_p", "Mathlib"],
               "OMAReductions.R_p_R1_H2_R1": ["OMAReductions.R_p_R1", "Mathlib.Tactic"], "OMAStatements.S_fc": ["FormalConjectures.Util.ProblemImports"],
               "OMAStatements.S_q": ["Mathlib", "OMAStatements.S_fc"]}

    def plan(self, pid, proof_imports):
        calls = []
        p = l2s.plan(pid, proof_imports, lambda m: (calls.append(m), self.imports[m])[1], self.modules, self.reds)
        self.assertEqual(len(calls), len(set(calls)), "each module is read once")
        return p

    def test_direct_proof(self):
        p = self.plan("p", ["OMAStatements.S_p", "Mathlib"])
        self.assertEqual((p["modules"], p["target_module"], p["target"], p["unsupported"]), (["OMAStatements.S_p"], "OMAStatements.S_p", "OMA.S_p.main", []))

    def test_step_builds_the_chain_in_order(self):
        p = self.plan("p.R1.H2.R1.H1", ["OMAReductions.R_p_R1_H2_R1", "Mathlib"])
        self.assertEqual(p["modules"], ["OMAStatements.S_p", "OMAReductions.R_p_R1", "OMAReductions.R_p_R1_H2_R1"])
        self.assertEqual((p["target_module"], p["target"]), ("OMAReductions.R_p_R1_H2_R1", "OMA.R_p_R1_H2_R1.H1"))

    def test_target_module_is_planned_even_when_the_proof_does_not_import_it(self):
        p = self.plan("p.R1.H1", ["Mathlib"])
        self.assertEqual(p["modules"], ["OMAStatements.S_p", "OMAReductions.R_p_R1"])
        self.assertEqual(p["unsupported"], [])

    def test_the_target_module_need_not_be_last(self):
        p = self.plan("p.R1.H1", ["OMAReductions.R_p_R1", "OMAStatements.S_q"])
        self.assertIn("OMAReductions.R_p_R1", p["modules"]); self.assertEqual(p["target_module"], "OMAReductions.R_p_R1")
        self.assertNotEqual(p["modules"][-1], p["target_module"])

    def test_formal_conjectures_makes_an_entry_unsupported(self):
        self.assertEqual(self.plan("p", ["FormalConjectures.ErdosProblems.«503»", "OMAStatements.S_p"])["unsupported"], ["FormalConjectures.ErdosProblems.«503»"])
        self.assertEqual(self.plan("q", ["OMAStatements.S_q"])["unsupported"], ["FormalConjectures.Util.ProblemImports"], "through the statement chain")

    def test_a_missing_statement_module_is_unsupported(self):
        p = self.plan("Erdos503.erdos_503.variants.R2", ["Mathlib"])
        self.assertEqual((p["modules"], p["unsupported"]), ([], ["OMAStatements.S_Erdos503_erdos_503_variants_R2"]))

    def test_environment_roots_need_a_dot_boundary(self):
        self.assertEqual(self.plan("p", ["MathlibExtras.Foo", "Lean", "Std.Data", "Aesop", "OMAStatements.S_p"])["unsupported"], ["MathlibExtras.Foo"])


class EndToEnd(unittest.TestCase):
    """The whole importer on a six-file checkout built in a temporary directory."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo, self.feed = make_checkout(self.tmp.name)
        self.out = os.path.join(self.tmp.name, "out")
        os.environ["SOURCE_DATE_EPOCH"] = "1795000000"
        self.counts = I.run(self.repo, self.feed, self.out, jobs=1)

    def tearDown(self):
        os.environ.pop("SOURCE_DATE_EPOCH", None)
        self.tmp.cleanup()

    def load(self, rel):
        with open(os.path.join(self.out, rel), encoding="utf-8") as f:
            return json.load(f)

    def test_counts(self):
        c = self.counts
        self.assertEqual((c["entries"], c["roots"], c["whole"], c["steps"], c["proofs"], c["disproofs"]), (4, 3, 2, 2, 3, 1))
        self.assertEqual((c["roots_proved"], c["roots_disproved"], c["roots_closed_by_reduction"], c["roots_steps_only"]), (1, 1, 0, 1))
        self.assertEqual((c["needs_formal_conjectures"], c["mathlib_only"], c["reductions"], c["lint_ok"]), (1, 3, 1, 4))

    def test_an_open_third_hypothesis_keeps_the_problem_open(self):
        files, meta = self.load("files.json"), self.load("meta.json")
        roots = {r[0]: r for r in self.load(files["roots"])}
        self.assertEqual(roots["mo-1"][11], 0); self.assertEqual(roots["mo-1"][9], ""); self.assertEqual(roots["mo-1"][14], -1)
        self.assertEqual((roots["mo-2"][14], roots["mo-2"][13]), (1, I.root_key("mo-2")))
        self.assertIn("fc.variants.R2", roots)
        self.assertEqual(meta["root_columns"][13:], ["key", "direct_polarity"])
        key = roots["mo-1"][13]
        tree = self.load(files["tree"][int(key[2:4], 16) >> 2])["mo-1"]["mo-1.R1"]
        self.assertEqual(tree["n"], 3)
        self.assertEqual([h[2] for h in tree["h"]], [1, 1, 0]); self.assertEqual([h[4] for h in tree["h"]], [0, 0, -1])
        self.assertEqual(tree["h"][2][1], "")

    def test_detail_records_carry_the_row_and_the_problem(self):
        files, meta = self.load("files.json"), self.load("meta.json")
        entries = self.load(files["entries"])
        self.assertEqual(len(files["detail"]), 256)
        for e in entries:
            d = self.load(files["detail"][int(e[0][2:4], 16)])[e[0]]
            self.assertEqual(d["r"][0], e[1]); self.assertEqual(d["r"][8:], e[8:]); self.assertEqual(len(d["r"]), 19)
            self.assertEqual(d["rt"][4], I.root_key(d["rt"][0])); self.assertEqual(len(d["rt"]), 5)
        row = {e[1]: e for e in entries}
        self.assertEqual(meta["models"][row["mo-1.R1.H1"][7]], "gpt-6-astra")
        self.assertEqual(meta["model_vendor"][row["mo-1.R1.H1"][7]], "OpenAI")
        self.assertTrue(row["mo-1.R1.H1"][16] & 64); self.assertTrue(row["fc.variants.R2"][16] & 128); self.assertFalse(row["mo-2"][16] & 128)
        self.assertEqual(row["mo-1.R1.H1"][17], 1); self.assertEqual(row["fc.variants.R2"][17], 0)
        self.assertEqual(row["mo-1.R1.H1"][14], len("importOMAReductions.R_mo_1_R1importMathlibtheoremOMA.solution:OMA.R_mo_1_R1.H1:=byintronsimp"),
                         "the comment with -- in it does not swallow the proof")

    def test_home_summary(self):
        meta = self.load("meta.json")
        h = meta["home"]
        self.assertEqual([r[1] for r in h["newest"]], ["mo-2", "mo-1.R1.H2", "mo-1.R1.H1", "fc.variants.R2"])
        self.assertEqual(h["newest"][0][3:6], [0, 1, "alice"])
        self.assertEqual(sum(h["hours"]["n"]), h["hours"]["with_ts"]); self.assertEqual(h["hours"]["with_ts"], 3)
        self.assertEqual(dict(map(tuple, h["vendors"])), {"OpenAI": 1, "Google": 1, "Undeclared": 2})
        self.assertEqual(meta["generated_at"], "2026-11-18T11:06:40Z", "SOURCE_DATE_EPOCH makes the build reproducible")

    def test_file_names_carry_their_content_hash_and_reruns_are_identical(self):
        files = self.load("files.json")
        for rel in [files["entries"], files["roots"]] + files["detail"] + files["tree"]:
            with open(os.path.join(self.out, rel), "rb") as f:
                self.assertEqual(rel.split(".")[-2], hashing.sha256_bytes(f.read())[:8], rel)
        before = sorted(os.listdir(os.path.join(self.out, "d")))
        I.run(self.repo, self.feed, self.out, jobs=1)
        self.assertEqual(self.load("files.json"), files)
        self.assertEqual(sorted(os.listdir(os.path.join(self.out, "d"))), before, "no stale generation is left behind")

    def test_a_checkout_cannot_make_the_importer_publish_another_file(self):
        # git checks symbolic links out as links; a proof that is a link to a private file would be shipped as source
        secret = os.path.join(self.tmp.name, "private-key")
        with open(secret, "w") as f:
            f.write("theorem OMA.solution : True := trivial -- SECRET\n")
        for rel in ("proofs/mo-9.lean", "statements/mo-2.lean", "reductions/mo-1.R1.lean", "data/catalog.json"):
            p = os.path.join(self.repo, rel)
            backup = None
            if os.path.exists(p):
                backup = p + ".bak"; os.rename(p, backup)
            os.symlink(secret, p)
            with self.assertRaises(SystemExit) as cm:
                I.run(self.repo, self.feed, self.out, jobs=1)
            self.assertIn("refusing this checkout", str(cm.exception), rel)
            os.remove(p)
            if backup:
                os.rename(backup, p)
        os.rename(os.path.join(self.repo, "proofs"), os.path.join(self.repo, "proofs.real"))
        os.symlink(self.tmp.name, os.path.join(self.repo, "proofs"))
        with self.assertRaises(SystemExit):
            I.run(self.repo, self.feed, self.out, jobs=1)
        os.remove(os.path.join(self.repo, "proofs")); os.rename(os.path.join(self.repo, "proofs.real"), os.path.join(self.repo, "proofs"))
        fifo = os.path.join(self.repo, "proofs", "mo-8.lean"); os.mkfifo(fifo)
        with self.assertRaises(SystemExit):
            I.run(self.repo, self.feed, self.out, jobs=1)
        os.remove(fifo)
        self.assertEqual(I.run(self.repo, self.feed, self.out, jobs=1)["entries"], 4, "and the clean checkout still imports")
        for rel in os.listdir(os.path.join(self.out, "d")):
            with open(os.path.join(self.out, "d", rel), encoding="utf-8") as f:
                self.assertNotIn("SECRET", f.read())

    def test_an_unreadable_reduction_with_step_proofs_stops_the_import(self):
        p = os.path.join(self.repo, "reductions", "mo-1.R1.lean")
        with open(p, encoding="utf-8") as f:
            text = f.read().replace("theorem main : H1 → H2 → H3 →", "theorem main (h : H1) : H2 → H3 →")
        with open(p, "w", encoding="utf-8") as f:
            f.write(text)
        with self.assertRaises(SystemExit):
            I.run(self.repo, self.feed, self.out, jobs=1)
        c = I.run(self.repo, self.feed, self.out, jobs=1, allow_unparsed=True)
        self.assertEqual((c["reductions_unparsed"], c["roots_closed_by_reduction"]), (1, 0))


if __name__ == "__main__":
    unittest.main()
