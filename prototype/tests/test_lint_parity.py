"""The browser lint (site/js/lint.js, run in Node) and the Python lint (qedlib/lint.py) must give the same
result, field for field, under the one policy file.

    python3 -m unittest tests.test_lint_parity -v

Inputs: every case of tests/lint_cases.json (the adversarial strings of the pass 1 audit, the proof-of-concept
and attack files, and the cases added since), and at least 300 real proof files from a Left to Solve checkout
(read only; QED_L2S_REPO, default /home/claude/untrusted/oma/repo). Compared: ok, findings (rule, why, line, in
order), imports, bytes, lines, golf, decls, and the stripped code itself.

Skipped with a message when Node, site/js/lint.js or the checkout is missing. Any difference is a failure.
"""
import json, os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, ROOT)
from qedlib import hashing, lint  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
LINT_JS = os.path.join(ROOT, "site", "js", "lint.js")
REPO = os.environ.get("QED_L2S_REPO", "/home/claude/untrusted/oma/repo")
NODE = shutil.which("node") or shutil.which("nodejs")
N_REAL = 320
# Files that once tripped one of the two lints: a comment with `--` in it, an identifier `prefix₁`, a structure
# named Process, the largest proofs.
MUST_INCLUDE = ("tarski-finite-basis-semigroups", "Erdos656.erdos_656", "Borsuk.borsuk_conjecture.four.eight_parts", "mo-40561", "mo-506803.R1.H2",
                "Erdos142.erdos_142.variants.lower.R1.H2.R2.H1.R3.H1.R2.H1", "oeis-a203914.R1.H1.R1.H1.R1.H2.R1.H2")

RUNNER = r"""
const fs = require('fs');
const L = require(process.argv[2]);
const policy = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
const inputs = JSON.parse(fs.readFileSync(process.argv[4], 'utf8'));
const out = fs.openSync(process.argv[5], 'w');
for (const item of inputs) {
  let line;
  try {
    const code = L.stripComments(item.src);
    const r = L.lint(item.src, policy);
    line = { name: item.name, ok: r.ok, findings: r.findings.map(f => [f.rule, f.why, f.line]), imports: r.imports, bytes: r.bytes, lines: r.lines,
             golf: r.golf, decls: r.decls, policy: r.policy, code_len: code.length, code: item.keep_code ? code : undefined };
  } catch (e) { line = { name: item.name, error: String(e && e.stack || e) }; }
  fs.writeSync(out, JSON.stringify(line) + '\n');
}
fs.closeSync(out);
"""


def python_result(src, policy, keep_code):
    code = lint.strip_comments(src)
    r = lint.lint(src, policy, code)
    return {"ok": r["ok"], "findings": [[f["rule"], f["why"], f["line"]] for f in r["findings"]], "imports": r["imports"], "bytes": r["bytes"],
            "lines": r["lines"], "golf": r["golf"], "decls": r["decls"], "policy": r["policy"],
            "code_len": len(code.encode("utf-16-le")) // 2, "code": code if keep_code else None}


def node_results(items):
    with tempfile.TemporaryDirectory() as d:
        runner, inp, out = os.path.join(d, "run.js"), os.path.join(d, "in.json"), os.path.join(d, "out.jsonl")
        with open(runner, "w", encoding="utf-8") as f:
            f.write(RUNNER)
        with open(inp, "w", encoding="utf-8") as f:
            json.dump(items, f)                      # ensure_ascii: astral characters travel as surrogate pairs
        p = subprocess.run([NODE, "--max-old-space-size=2048", runner, LINT_JS, lint.POLICY_PATH, inp, out], capture_output=True, text=True, timeout=900)
        if p.returncode != 0:
            raise AssertionError("node failed (rc %s): %s" % (p.returncode, (p.stderr or p.stdout)[-2000:]))
        with open(out, encoding="utf-8") as f:
            return [json.loads(line) for line in f]


def real_files():
    proofs = os.path.join(REPO, "proofs")
    names = sorted(fn[:-5] for fn in os.listdir(proofs) if fn.endswith(".lean"))
    step = max(1, len(names) // (N_REAL - 20))
    pick = set(names[::step]) | {n for n in MUST_INCLUDE if n in set(names)}
    sizes = sorted(names, key=lambda n: -os.path.getsize(os.path.join(proofs, n + ".lean")))
    pick |= set(sizes[:6])                                                         # the largest, up to about 1 MB each
    crlf = 0
    for n in names[::7]:                                                           # some files with carriage returns
        if crlf >= 12:
            break
        with open(os.path.join(proofs, n + ".lean"), "rb") as f:
            if b"\r" in f.read():
                pick.add(n); crlf += 1
    items = []
    for n in sorted(pick):
        with open(os.path.join(proofs, n + ".lean"), "rb") as f:
            items.append({"name": "proofs/" + n, "src": f.read().decode("utf-8", "replace")})
    return items


def differences(items, policy):
    js = node_results(items)
    if len(js) != len(items):
        raise AssertionError("node returned %d results for %d inputs" % (len(js), len(items)))
    diffs = []
    for item, j in zip(items, js):
        if "error" in j:
            diffs.append((item["name"], "lint.js threw", j["error"][:300], "")); continue
        p = python_result(item["src"], policy, item.get("keep_code"))
        for k in ("ok", "findings", "imports", "bytes", "lines", "golf", "decls", "policy", "code_len", "code"):
            if p[k] != j.get(k):
                show = (lambda v: repr(v)[:260])
                diffs.append((item["name"], k, "python " + show(p[k]), "js     " + show(j.get(k))))
    return diffs


@unittest.skipUnless(NODE, "node is not installed: the browser lint cannot be run here")
@unittest.skipUnless(os.path.isfile(LINT_JS), "site/js/lint.js does not exist yet: nothing to compare the Python lint with")
class LintParity(unittest.TestCase):
    maxDiff = None

    def setUp(self):
        self.policy = lint.load_policy()

    def report(self, diffs, what):
        if diffs:
            names = sorted({d[0] for d in diffs})
            lines = ["%d %s differ between site/js/lint.js and qedlib/lint.py (%d fields):" % (len(names), what, len(diffs))]
            for name, key, a, b in diffs[:40]:
                lines += ["  %s: %s" % (name, key), "      " + a, "      " + b]
            self.fail("\n".join(lines))

    def test_shared_fixture(self):
        with open(os.path.join(HERE, "lint_cases.json"), encoding="utf-8") as f:
            cases = json.load(f)["cases"]
        items = [{"name": c["name"], "src": c["src"] + c.get("pad", "") * c.get("pad_times", 0), "keep_code": len(c["src"]) < 20000 and not c.get("pad")} for c in cases]
        self.assertGreaterEqual(len(items), 100)
        self.report(differences(items, self.policy), "fixture cases")

    def test_the_browser_lint_gives_the_fixture_s_expected_results(self):
        with open(os.path.join(HERE, "lint_cases.json"), encoding="utf-8") as f:
            cases = json.load(f)["cases"]
        items = [{"name": c["name"], "src": c["src"] + c.get("pad", "") * c.get("pad_times", 0)} for c in cases]
        wrong = []
        for c, j in zip(cases, node_results(items)):
            got = {"ok": j.get("ok"), "findings": [[f[0], f[2]] for f in j.get("findings", [])], "imports": j.get("imports"), "bytes": j.get("bytes"),
                   "lines": j.get("lines"), "golf": j.get("golf"), "decls": j.get("decls")}
            if got != c["expect"]:
                wrong.append((c["name"], c["expect"], got))
        self.assertEqual(wrong[:5], [], "%d cases" % len(wrong))

    def test_extra_adversarial_strings(self):
        # line ends, separators and whitespace that Python and JavaScript regular expressions treat differently
        extra = {
            "CR only": "theorem t : True := trivial\raxiom a : False\r",
            "LS": "theorem t : True := trivial axiom a : False\n",
            "PS": "theorem t : True := trivial macro \"x\" : term => `(1)\n",
            "NEL after set_option": "set_option\u0085foo.bar true\n",
            "FS after set_option": "set_option\u001cfoo.bar true\n",
            "BOM after set_option": "set_option﻿foo.bar true\n",
            "NBSP in import": "import Mathlib\nimport Foo Bar\n",
            "astral identifiers": "theorem 𝓝sorry (𝕜 : Nat) : True := trivial\nexample := sorry𝓝\ndef x𝔸 := 1\n",
            "lone surrogate free BMP mix": "def ℝ≥0x := 1 -- 𝓝\n/- 𝕜 -/ axiom a : False\n",
            "string with every escape": 'def s := "a\\n\\t\\\\\\"\\u{1F600}\\x41" axiom b : False\n',
            "backslash at end of file": 'def s := "abc\\',
            "quote at end of file": 'theorem t : True := trivial "',
            "comment opener at end of file": "theorem t : True := trivial /-",
            "dash at end of file": "theorem t : True := trivial -",
            "many nested comments": "/-" * 200 + " sorry " + "-/" * 200 + " axiom a : False\n",
            "unbalanced closers": "-/ -/ -/ theorem t : False := sorry /- -/ -/\n",
            "option names": "set_option a.b.c true\nset_option a..b true\nset_option .a true\nset_option a. true\nset_option «a b».c true\nset_option a' true\nset_option a!? 1\n",
            "prefixed neighbours": "#eval1\n#eval_\n#eval(1)\n#eval«x»\n#evalé\nx#eval 1\n##eval 1\n#print_axioms\n#printaxioms\n",
            "words at the very start and end": "sorry",
            "word then EOF after dot": "x.sorry",
            "decl keywords with odd followers": "def'x := 1\ndef!x := 1\ndef«x» := 1\ndef.x := 1\ndef\n  x := 1\n  theorem\tt : True := trivial\n",
            "tabs and form feeds": "theorem\tt : True := trivial\f\naxiom\fa : False\n\x0baxiom b : False\n",
            "empty lines only": "\n\n\n",
            "golf with every space": "a\tb\nc\x0bd\x0ce\rf\x1cg\x1dh\x1ei\x1fj k\u0085l m n o p q r s t　u﻿v​w\n",
        }
        items = [{"name": k, "src": v, "keep_code": True} for k, v in extra.items()]
        self.report(differences(items, self.policy), "extra strings")

    @unittest.skipUnless(os.path.isdir(os.path.join(REPO, "proofs")), "no Left to Solve checkout at %s (set QED_L2S_REPO): real proof files are not compared" % REPO)
    def test_real_proof_files(self):
        items = real_files()
        self.assertGreaterEqual(len(items), 300)
        self.report(differences(items, self.policy), "real proof files (of %d)" % len(items))

    @unittest.skipUnless(os.path.isdir(os.path.join(REPO, "reductions")), "no Left to Solve checkout at %s" % REPO)
    def test_real_reduction_and_statement_files(self):
        items = []
        for kind, every in (("reductions", 120), ("statements", 400)):
            d = os.path.join(REPO, kind)
            for fn in sorted(os.listdir(d))[::every]:
                if fn.endswith(".lean"):
                    with open(os.path.join(d, fn), "rb") as f:
                        items.append({"name": kind + "/" + fn[:-5], "src": f.read().decode("utf-8", "replace")})
        self.assertGreaterEqual(len(items), 100)
        self.report(differences(items, self.policy), "reduction and statement files (of %d)" % len(items))

    def test_the_boot_policy_gives_the_same_results_as_the_policy_file(self):
        # build_site.py inlines the policy without its documentation keys; the lint must not depend on them
        boot = os.path.join(ROOT, "site", "js", "boot.js")
        if not os.path.isfile(boot):
            self.skipTest("site/js/boot.js is not built")
        with open(boot, encoding="utf-8") as f:
            text = f.read()
        inlined = json.loads(text[len("window.QED_BOOT = "):text.rindex(";")])["policy"]
        full = {k: v for k, v in self.policy.items()}
        strip = lambda o: {k: strip(v) for k, v in o.items() if not k.startswith("about")} if isinstance(o, dict) else o
        self.assertEqual(inlined, strip(full), "site/js/boot.js holds another policy than policy/qed-strict-1.json: run tools/build_site.py")


if __name__ == "__main__":
    unittest.main()
