"""The static lint (qedlib/lint.py, policy/qed-strict-1.json). No Lean needed.

    python3 -m unittest tests.test_lint -v
"""
import json, os, re, sys, unittest

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
sys.path.insert(0, ROOT)
from qedlib import lint  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
POLICY = lint.load_policy()


def cases():
    with open(os.path.join(HERE, "lint_cases.json"), encoding="utf-8") as f:
        doc = json.load(f)
    for c in doc["cases"]:
        yield c["name"], c["src"] + c.get("pad", "") * c.get("pad_times", 0), c["expect"]


def rules(src):
    return [f["rule"] for f in lint.lint(src, POLICY)["findings"]]


class SharedFixture(unittest.TestCase):
    def test_every_case_of_the_shared_fixture(self):
        n = 0
        for name, src, want in cases():
            r = lint.lint(src, POLICY)
            got = {"ok": r["ok"], "findings": [[f["rule"], f["line"]] for f in r["findings"]], "imports": r["imports"],
                   "bytes": r["bytes"], "lines": r["lines"], "golf": r["golf"], "decls": r["decls"]}
            self.assertEqual(got, want, name)
            n += 1
        self.assertGreaterEqual(n, 100)

    def test_the_importer_single_pass_gives_the_same_result(self):
        for name, src, _ in cases():
            code = lint.strip_comments(src)
            self.assertEqual(lint.scan(src, POLICY, code), (lint.lint(src, POLICY, code), lint.tactic_profile(code, POLICY)), name)

    def test_fixture_is_for_this_policy(self):
        with open(os.path.join(HERE, "lint_cases.json"), encoding="utf-8") as f:
            doc = json.load(f)
        self.assertEqual((doc["policy"], doc["revision"]), (POLICY["id"], POLICY["revision"]))


class Scanner(unittest.TestCase):
    """CORR-03: one comment used to switch the lint off."""

    def test_comments_and_strings_are_ignored(self):
        r = lint.lint('/- sorry /- nested -/ axiom -/\n-- sorry\ndef s := "sorry"\ntheorem t : True := trivial\n')
        self.assertTrue(r["ok"], r["findings"])

    def test_double_dash_inside_a_block_comment_does_not_hide_what_follows(self):
        self.assertEqual(rules("/- Hough--Nielsen -/\ntheorem t : False := sorry\naxiom a : False\n#eval 1\n"), ["sorry", "#eval", "axiom"])

    def test_a_quote_inside_a_comment_does_not_open_a_string(self):
        self.assertEqual(rules('/- 5" pipe -/\ntheorem t : False := sorry -- "\n'), ["sorry"])

    def test_dashes_in_a_comment(self):
        self.assertEqual(rules('/- ----- -/\nmacro "x" : term => `(1)\n'), ["macro"])

    def test_string_gap(self):
        self.assertEqual(rules('def s := "abc\\\n   def"\ntheorem t : False := sorry\ndef u := "x"\n'), ["sorry"])
        self.assertEqual(rules('def s := "abc\\\r\n   def" \ntheorem t : False := sorry\ndef u := "x"\n'), ["sorry"])

    def test_character_literal_quote(self):
        self.assertEqual(rules("def c := '\"'\ntheorem t : False := sorry\ndef d := '\"'\n"), ["sorry"])

    def test_line_numbers_survive_multi_line_comments_and_strings(self):
        r = lint.lint('/- one\ntwo\nthree -/\n\n"a\nb"\ntheorem t : False := sorry\n')
        self.assertEqual([(f["rule"], f["line"]) for f in r["findings"]], [("sorry", 7)])

    def test_stripping_keeps_the_number_of_lines(self):
        src = 'a /- x\ny -/ b -- c\n"d\ne" f\n'
        self.assertEqual(lint.strip_comments(src), 'a \n b \n""\n f\n')
        for name, src, _ in cases():
            self.assertEqual(lint.strip_comments(src).count("\n"), src.count("\n"), name)

    def test_unterminated_string_keeps_the_rest_as_code(self):
        self.assertEqual(rules('def s := "sorry\ntheorem t : False := sorry\n'), ["sorry"])

    def test_megabyte_input_is_linear(self):
        import time
        src = ("theorem t%d : True := by\n  simp /- c -- d -/ -- e\n" * 40000)
        t = time.time(); r = lint.lint(src, POLICY); dt = time.time() - t
        self.assertTrue(r["ok"]); self.assertLess(dt, 5.0, "lint took %.1fs on %.1f MB" % (dt, len(src) / 1e6))


class Rules(unittest.TestCase):
    def test_forbidden_constructs(self):
        got = set(rules("theorem t : False := by sorry\naxiom a : False\n#eval 1\nset_option debug.skipKernelTC true\nlocal notation \"x\" => 1\n"))
        self.assertTrue({"sorry", "axiom", "#eval", "notation", "debug.skipKernelTC"} <= got, got)

    def test_command_keywords_are_reserved_words_and_are_found_anywhere(self):
        # CORR-05. Lean rejects `prefix` and `syntax` as identifiers, so this is a finding, not a harmless name.
        self.assertEqual(rules("theorem t (prefix syntax : Nat) : prefix = prefix := rfl\n"), ["prefix", "syntax"])
        self.assertEqual(rules("theorem a : True := trivial axiom foo : False\n"), ["axiom"])
        self.assertEqual(rules("namespace A end A opaque bar : Nat\n"), ["opaque"])
        self.assertEqual(rules("open Nat in axiom baz : False\nopen Lean in initialize pure ()\n"), ["axiom", "initialize"])
        self.assertEqual(rules('scoped[Foo] notation "x" => 1\nnotation3 "y" => 1\n'), ["notation", "notation3"])

    def test_a_command_right_after_a_number_or_an_operator(self):
        self.assertEqual(rules("theorem a : Nat := 1initialize pure ()\n"), ["initialize"])
        self.assertEqual(rules("example : Bool := !sorry\n"), ["sorry"])

    def test_identifiers_that_contain_a_forbidden_word_are_fine(self):
        self.assertEqual(rules("theorem my_sorry (sorry' sorry! sorryα «sorry» partial_sum axiomatic : Nat) : True := trivial\n"), [])
        self.assertEqual(rules("theorem t (prefix₁ : Nat) : prefix₁ = prefix₁ := rfl\n"), [], "subscripts continue an identifier (one real proof needs this)")
        self.assertEqual(rules("example := x.sorry\n"), [])
        self.assertEqual(rules("example := sorry.x\n"), ["sorry"])

    def test_code_that_runs_while_the_file_is_elaborated(self):
        # CORR-06
        self.assertEqual(rules('#eval! (IO.println "x" : IO Unit)\n'), ["IO", "#eval"])
        self.assertEqual(rules("example : True := by run_tac (pure ())\n"), ["run_tac"])
        self.assertEqual(rules("#guard_msgs in\nexample : True := trivial\n"), [])
        self.assertEqual(rules("example (S : Finset Nat) : #S = #S := rfl\n"), [], "#S is the cardinality of S")

    def test_io_cannot_be_reached_by_opening_a_namespace(self):
        # CORR-07
        self.assertIn("IO", rules('open IO in\n#eval! show IO Unit from FS.writeFile "x" "y"\n'))
        self.assertEqual(rules("structure Process where\n  n : Nat\ndef FS := 1\n"), [], "FS and Process are ordinary names in real proofs")

    def test_set_option(self):
        ok = "set_option maxHeartbeats 400000 in\nset_option linter.unusedVariables false\nset_option pp.all true\nset_option autoImplicit true\n"
        self.assertEqual(rules(ok), [])
        self.assertEqual(rules("set_option «debug».skipKernelTC true\n"), ["set_option «debug».skipKernelTC"])
        self.assertEqual(rules("set_option «maxHeartbeats» 1\n"), ["set_option «maxHeartbeats»"], "a quoted name is never on the allow-list")
        self.assertEqual(rules("set_option\n  debug.skipKernelTC true\n"), ["debug.skipKernelTC"])
        self.assertEqual(rules("set_option foo.bar true\nset_option foo.bar false\n"), ["set_option foo.bar"])
        self.assertEqual(rules("set_option linter true\nset_option maxHeartbeats.x 1\n"), ["set_option linter", "set_option maxHeartbeats.x"])

    def test_order_of_findings(self):
        src = "#eval 1\ndef x := IO.FS.readFile\nset_option foo true\naxiom a : False\ntheorem t : False := sorry\n"
        self.assertEqual(rules(src), ["IO", "sorry", "#eval", "IO.FS", "axiom", "set_option foo"])

    def test_size_limit(self):
        r = lint.lint("theorem t : True := trivial\n" + "-- pad\n" * 300000)
        self.assertEqual([(f["rule"], f["line"]) for f in r["findings"]], [("size", 0)])

    def test_every_real_poc_and_attack_file_that_should_be_caught_is_caught(self):
        fix = os.path.join(ROOT, "verifier", "fixtures")
        for name in ("poc/p1_comment_hides_sorry", "poc/p2_initialize_forges_audit", "poc/p3_same_line_initialize", "poc/p4_open_in_initialize",
                     "poc/p5_swap_statement_olean", "poc/kw2", "poc/opt2", "attacks/a09_unchecked_declaration", "attacks/a10_escape_the_sandbox",
                     "attacks/a12_enormous_output", "attacks/a14_garbage_module", "attacks/a17_foreign_module_swap", "attacks/a07_unsafe_def"):
            with open(os.path.join(fix, name + ".lean"), encoding="utf-8") as f:
                self.assertFalse(lint.lint(f.read(), POLICY)["ok"], name)


class Policy(unittest.TestCase):
    def test_space_class_is_python_whitespace(self):
        cls = re.compile("[%s]" % POLICY["matching"]["space"])
        mine = {c for c in range(0x110000) if cls.fullmatch(chr(c))}
        self.assertEqual(mine, {c for c in range(0x110000) if chr(c).isspace()})
        self.assertEqual(len(mine), 29)

    def test_golf_counts_code_points_outside_the_space_class(self):
        cls = re.compile("[%s]+" % POLICY["matching"]["space"])
        for _, src, _ in cases():
            code = lint.strip_comments(src)
            self.assertEqual(lint.golf_length(code), len(cls.sub("", code)))

    def test_templates_use_only_syntax_shared_by_python_and_javascript(self):
        m = POLICY["matching"]
        for k in ("tokens", "commands", "prefixed", "substrings", "option", "import", "declaration"):
            body = m[k]
            for bad in (r"\s", r"\S", r"\b", r"\w", r"\d", r"\A", r"\Z", "(?P<", "(?i)", "(?s)"):
                self.assertNotIn(bad, body, k)
            self.assertNotRegex(body.replace("[^", "[").replace("\\.", ""), r"(?<![\[\\])[\^$]|(?<!\\)\.(?![^\[]*\])", k)
            re.compile(lint.pattern(POLICY, k, ["a", "b"] if "{words}" in body else None))

    def test_js_option_pattern_is_the_template(self):
        self.assertEqual(POLICY["set_option_pattern_js"], POLICY["matching"]["option"].replace("{space}", POLICY["matching"]["space"]))

    def test_identifier_class_is_the_pinned_lean(self):
        # Lean 4.33.1 isIdRest, without U+1D49C..U+1D59F (see matching.about_ident), plus « ».
        want = set()
        for a, b in ((0x21, 0x21), (0x27, 0x27), (0x30, 0x39), (0x3f, 0x3f), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a), (0xab, 0xab), (0xbb, 0xbb),
                     (0xc0, 0xd6), (0xd8, 0xf6), (0xf8, 0x17f), (0x391, 0x39f), (0x3a1, 0x3a2), (0x3a4, 0x3a9), (0x3b1, 0x3ba), (0x3bc, 0x3fb),
                     (0x1d62, 0x1d6a), (0x1f00, 0x1ffe), (0x2080, 0x2089), (0x2090, 0x209c), (0x2100, 0x214f), (0x2c7c, 0x2c7c)):
            want.update(range(a, b + 1))
        cls = re.compile("[%s]" % POLICY["matching"]["ident"])
        self.assertEqual({c for c in range(0x30000) if cls.fullmatch(chr(c))}, want)

    def test_every_list_documents_itself(self):
        for key in ("forbidden_tokens", "forbidden_commands", "forbidden_prefixed", "forbidden_substrings", "set_option_allow", "statement_allow", "limits", "matching"):
            about = "about_" + key.replace("forbidden_", "").replace("_allow", "") if key not in ("statement_allow", "matching") else None
            if key == "statement_allow":
                self.assertIn("about_statement_allow", POLICY)
            elif key == "matching":
                self.assertIn("about", POLICY["matching"])
            else:
                self.assertIn(about, POLICY, key)


if __name__ == "__main__":
    unittest.main()
