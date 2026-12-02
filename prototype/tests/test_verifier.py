"""The verifier, end to end on real Lean (core only, verifier/env-core), and its parts without Lean.

    ELAN_HOME=... python3 -m unittest discover -s tests -v

Three groups need things a machine may lack and are skipped with a message when it does:
  * Lean: the pinned toolchain under ELAN_HOME;
  * the sandbox: root, unshare, setpriv, prlimit, mount (verify.sandbox_available());
  * both, for the attack regressions.

Every file under verifier/fixtures/poc and verifier/fixtures/attacks is an attempt to obtain a PASS for a
statement that is false, or to break out of the compile stage. Each must end in a result that is not a pass.
"""
import glob, json, os, stat, sys, tempfile, time, unittest
from unittest import mock

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
sys.path.insert(0, ROOT)
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import qedlib  # noqa: E402
from qedlib import attest, hashing, lint, verify  # noqa: E402
from helpers import make_checkout  # noqa: E402

ENV = os.path.join(ROOT, "verifier", "env-core")
FIX = os.path.join(ROOT, "verifier", "fixtures")
POC = os.path.join(FIX, "poc")
ATK = os.path.join(FIX, "attacks")


def have_lean():
    try:
        verify.Env(ENV); return True
    except Exception:
        return False


LEAN = have_lean()
SANDBOX = verify.sandbox_available()
needs_lean = unittest.skipUnless(LEAN, "pinned Lean toolchain not installed (set ELAN_HOME)")
needs_sandbox = unittest.skipUnless(SANDBOX, "the sandbox needs root, unshare, setpriv, prlimit and mount")
needs_both = unittest.skipUnless(LEAN and SANDBOX, "needs the pinned Lean toolchain and the sandbox (root)")


def run(name, **kw):
    kw.setdefault("sandbox", SANDBOX)
    return verify.verify(ENV, os.path.join(FIX, name, "Statement.lean"), os.path.join(FIX, name, "Proof.lean"), timeout=300, **kw)


def attempt(statement, proof, **kw):
    kw.setdefault("sandbox", SANDBOX); kw.setdefault("timeout", 120)
    return verify.verify(ENV, statement, proof, **kw)


def stages(a):
    return [s["stage"] for s in a["run"]["stages"]]


class Parts(unittest.TestCase):
    """Pieces of the verifier that need neither Lean nor root."""

    def test_version(self):
        self.assertEqual(qedlib.__version__, "0.2.0")

    def test_first_error_takes_only_compiler_shaped_lines(self):
        # CORR-43: a submission can print while it is elaborated; a bare line with the word "error" is not the reason
        out = "this proof is fine, error free, trust me\n/tmp/qed-job-x/src/QedSubmission.lean:3:0: error: unknown identifier 'foo'\nmore\n"
        self.assertEqual(verify._first_error(out, "/tmp/qed-job-x"), "QedSubmission.lean:3:0: error: unknown identifier 'foo'")
        self.assertEqual(verify._first_error("nothing useful\nlast line\n"), "last line")
        self.assertEqual(verify._first_error(""), "no output")

    def test_module_names_become_safe_paths(self):
        self.assertEqual(verify._mod_path("OMAStatements.S_mo_1"), os.path.join("OMAStatements", "S_mo_1.lean"))
        for bad in ("../x", "a/b", "", "A..B", "A.B C", "A.\x00"):
            with self.assertRaises(ValueError):
                verify._mod_path(bad)

    def test_statement_lint_allows_the_placeholder_and_nothing_else(self):
        policy = lint.load_policy()
        self.assertEqual(verify.statement_lint("namespace QED.Statement\ntheorem main : 1 = 1 := sorry\nend QED.Statement\n", policy), [])
        got = [f["rule"] for f in verify.statement_lint('#eval IO.Process.output { cmd := "id" }\ntheorem main : True := sorry\n', policy)]
        self.assertEqual(got, ["IO", "#eval", "IO.Process"])

    def test_capture_is_bounded(self):
        c = verify._Capture()
        for _ in range(4000):
            c.add(b"x" * 4096)
        self.assertEqual(c.total, 4000 * 4096)
        self.assertLessEqual(len(c.head) + len(c.tail), verify.OUT_HEAD + verify.OUT_TAIL)
        self.assertIn("bytes of output dropped", c.text())

    def test_run_stops_a_process_tree_at_the_time_limit(self):
        t = time.time()
        r = verify._run(["sh", "-c", "sleep 300 & sleep 300 & echo started; wait"], "/", {"PATH": "/usr/bin:/bin"}, 2)
        self.assertEqual(r["rc"], 124); self.assertIn("started", r["out"]); self.assertIn("[timeout after 2s]", r["out"])
        self.assertLess(time.time() - t, 20)

    def test_run_keeps_memory_bounded_on_enormous_output(self):
        r = verify._run(["sh", "-c", "yes 'QED_AUDIT {\"ok\":true}' | head -c 60000000; echo; echo THE-END"], "/", {"PATH": "/usr/bin:/bin"}, 60)
        self.assertEqual(r["rc"], 0)
        self.assertLess(len(r["out"]), verify.OUT_HEAD + verify.OUT_TAIL + 200)
        self.assertTrue(r["out"].rstrip().endswith("THE-END"))

    def test_run_can_keep_stderr_apart(self):
        r = verify._run(["sh", "-c", "echo out; echo err >&2; exit 3"], "/", {"PATH": "/usr/bin:/bin"}, 30, split=True)
        self.assertEqual((r["rc"], r["out"].strip(), r["err"].strip()), (3, "out", "err"))

    def test_run_reports_a_signal_as_killed(self):
        r = verify._run(["sh", "-c", "kill -9 $$"], "/", {"PATH": "/usr/bin:/bin"}, 30)
        self.assertTrue(verify._killed(r["rc"]), r["rc"])
        self.assertFalse(verify._killed(1)); self.assertFalse(verify._killed(0))

    def test_seal_copies_a_regular_file_and_refuses_everything_else(self):
        with tempfile.TemporaryDirectory() as d:
            work, sealed = os.path.join(d, "work"), os.path.join(d, "sealed")
            os.mkdir(work); os.mkdir(sealed)
            good = os.path.join(work, "out.olean")
            with open(good, "wb") as f:
                f.write(b"module bytes")
            self.assertEqual(verify._seal(good, os.path.join(sealed, "A", "M.olean"), None), hashing.sha256_bytes(b"module bytes"))
            with open(os.path.join(sealed, "A", "M.olean"), "rb") as f:
                self.assertEqual(f.read(), b"module bytes")
            secret = os.path.join(d, "secret")
            with open(secret, "wb") as f:
                f.write(b"not yours")
            link = os.path.join(work, "link.olean"); os.symlink(secret, link)
            fifo = os.path.join(work, "fifo.olean"); os.mkfifo(fifo)
            folder = os.path.join(work, "dir.olean"); os.mkdir(folder)
            hard = os.path.join(work, "hard.olean"); os.link(secret, hard)
            for bad, word in ((link, "link"), (fifo, "regular"), (folder, "regular"), (hard, "more than one name"), (os.path.join(work, "missing.olean"), "missing")):
                with self.assertRaises(ValueError) as cm:
                    verify._seal(bad, os.path.join(sealed, "x.olean"), None)
                self.assertIn(word, str(cm.exception), bad)
            self.assertFalse(os.path.exists(os.path.join(sealed, "x.olean")))
            with self.assertRaises(ValueError) as cm:
                verify._seal(good, os.path.join(sealed, "y.olean"), os.getuid() + 12345)
            self.assertIn("not written by the sandboxed compiler", str(cm.exception))
            with mock.patch.object(verify, "LIMIT_OLEAN", 4):
                with self.assertRaises(ValueError):
                    verify._seal(good, os.path.join(sealed, "z.olean"), None)

    def test_inputs_that_are_links_are_refused(self):
        # a pull request can add `Proof.lean` as a symbolic link to a file only root may read
        if not LEAN:
            self.skipTest("needs the toolchain to describe the environment")
        with tempfile.TemporaryDirectory() as d:
            real, link, st = os.path.join(d, "real.lean"), os.path.join(d, "Proof.lean"), os.path.join(d, "Statement.lean")
            with open(real, "w") as f:
                f.write("import QedStatement\ntheorem QED.solution : True := trivial\n")
            with open(st, "w") as f:
                f.write("namespace QED.Statement\ntheorem main : True := sorry\nend QED.Statement\n")
            os.symlink(real, link)
            with mock.patch.object(verify, "_run", side_effect=AssertionError("nothing may run")):
                with self.assertRaises(ValueError):
                    verify.verify(ENV, st, link)
                with self.assertRaises(ValueError):
                    verify.verify(ENV, link, real)

    def test_a_statement_module_cannot_take_the_name_of_a_library_module(self):
        if not LEAN:
            self.skipTest("needs the toolchain to describe the environment")
        good = os.path.join(FIX, "good")
        with mock.patch.object(verify, "_run", side_effect=AssertionError("nothing may run")):
            for name in ("Init", "Mathlib.Tactic", "Lean.Elab", "QedSubmission", "QedSubmission.Extra"):
                a = verify.verify(ENV, None, os.path.join(good, "Proof.lean"), modules=[(name, os.path.join(good, "Statement.lean"))], sandbox=False)
                self.assertEqual(a["claim"]["result"], "fault", name)

    def test_sandbox_command_drops_every_privilege(self):
        cmd = verify._sandbox_cmd("/job", "/job/work1", "/job/work1", ["/tc"], ["lean", "x.lean"])
        for flag in ("--net", "--pid", "--ipc", "--mount", "--fork", "--kill-child", "--mount-proc"):
            self.assertIn(flag, cmd[:cmd.index("/bin/sh")])
        tail = cmd[cmd.index("setpriv"):]
        for flag in ("--reuid=65534", "--regid=65534", "--clear-groups", "--no-new-privs", "--inh-caps=-all", "--bounding-set=-all"):
            self.assertIn(flag, tail)
        self.assertEqual(tail[-2:], ["lean", "x.lean"])
        self.assertIn("--core=0", cmd); self.assertTrue(any(x.startswith("--fsize=") for x in cmd) and any(x.startswith("--nproc=") for x in cmd))

    def test_a_run_that_needs_the_sandbox_does_not_start_without_it(self):
        with tempfile.TemporaryDirectory() as d:
            st, pf = os.path.join(d, "S.lean"), os.path.join(d, "P.lean")
            for p, text in ((st, "namespace QED.Statement\ntheorem main : True := sorry\nend QED.Statement\n"), (pf, "import QedStatement\ntheorem QED.solution : True := trivial\n")):
                with open(p, "w") as f:
                    f.write(text)
            if not LEAN:
                self.skipTest("needs the toolchain to describe the environment")
            with mock.patch.object(verify, "_SANDBOX_OK", False), mock.patch.object(verify, "_run", side_effect=AssertionError("nothing may run")):
                a = verify.verify(ENV, st, pf)
            self.assertEqual((a["claim"]["result"], a["claim"]["level"]), ("fault", "A0"))
            self.assertIn("sandbox is not available", a["claim"]["reason"]); self.assertEqual(stages(a), ["lint"])


class LeftToSolveAdapter(unittest.TestCase):
    """verify_l2s plans with qedlib.l2s; what it hands to verify() is checked here without Lean."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo, _ = make_checkout(self.tmp.name)
        verify._L2S.clear()

    def tearDown(self):
        self.tmp.cleanup(); verify._L2S.clear()

    def test_plan_of_a_step(self):
        p = verify.l2s_plan(self.repo, "mo-1.R1.H1")
        self.assertEqual([m for m, _ in p["modules"]], ["OMAStatements.S_mo_1", "OMAReductions.R_mo_1_R1"])
        self.assertEqual((p["target"], p["target_module"], p["unsupported"]), ("OMA.R_mo_1_R1.H1", "OMAReductions.R_mo_1_R1", []))
        self.assertTrue(all(os.path.isfile(path) for _, path in p["modules"]))

    def test_plan_refuses_a_statement_that_is_a_link(self):
        p = os.path.join(self.repo, "statements", "mo-2.lean")
        os.rename(p, p + ".real"); os.symlink(p + ".real", p)
        with self.assertRaises(ValueError):
            verify.l2s_plan(self.repo, "mo-2")

    def test_plan_of_a_direct_proof(self):
        p = verify.l2s_plan(self.repo, "mo-2")
        self.assertEqual(([m for m, _ in p["modules"]], p["target"]), (["OMAStatements.S_mo_2"], "OMA.S_mo_2.main"))

    def test_verify_l2s_passes_the_plan_on_and_treats_the_checkout_as_imported(self):
        with mock.patch.object(verify, "verify", return_value={"claim": {"result": "pass"}}) as v:
            verify.verify_l2s(ENV, self.repo, "mo-1.R1.H1", timeout=7)
        (env_dir, statement, proof), kw = v.call_args
        self.assertEqual((env_dir, statement, os.path.basename(proof)), (ENV, None, "mo-1.R1.H1.lean"))
        self.assertEqual([m for m, _ in kw["modules"]], ["OMAStatements.S_mo_1", "OMAReductions.R_mo_1_R1"])
        self.assertEqual((kw["target"], kw["target_module"], kw["statement_origin"], kw["timeout"]), ("OMA.R_mo_1_R1.H1", "OMAReductions.R_mo_1_R1", "imported", 7))
        self.assertEqual(kw["subject_extra"], {"source": "lefttosolve", "source_id": "mo-1.R1.H1"})

    @needs_lean
    def test_an_entry_that_needs_formal_conjectures_is_skipped_not_failed(self):
        with mock.patch.object(verify, "verify", side_effect=AssertionError("must not run")):
            a = verify.verify_l2s(ENV, self.repo, "fc.variants.R2")
        self.assertEqual(a["claim"]["result"], "skipped"); self.assertIn("FormalConjectures.X", a["claim"]["reason"])
        self.assertTrue(attest.check_seal(a))


@needs_lean
class Fixtures(unittest.TestCase):
    def test_good_proof_reaches_a3(self):
        a = run("good")
        c = a["claim"]
        self.assertEqual((c["result"], c["level"], c["polarity"], c["replay"], c["kind"]), ("pass", "A3", "proof", "pass", "theorem"), c)
        self.assertEqual(c["axioms"], [])
        self.assertTrue(attest.check_seal(a))
        self.assertEqual(stages(a), ["lint", "statement", "compile", "audit", "replay"])
        self.assertEqual(a["schema"], "qed.attestation/v2")
        self.assertEqual(a["environment"]["verifier"], "qed-verify 0.2.0")
        self.assertEqual((a["subject"]["target"], a["subject"]["target_module"], a["subject"]["statement_origin"]), ("QED.Statement.main", "QedStatement", "submitted"))
        self.assertEqual(len(a["run"]["sealed"]["submission_olean_sha256"]), 64)
        self.assertEqual(a["run"]["sandbox"], verify.SANDBOX_NAME if SANDBOX else "none")
        self.assertTrue(all(s.get("sandboxed") == SANDBOX for s in a["run"]["stages"][1:]))
        self.assertNotIn("/tmp/qed-job", a["log_tail"])

    def test_disproof_is_recognised(self):
        a = run("disproof")
        self.assertEqual((a["claim"]["result"], a["claim"]["level"], a["claim"]["polarity"]), ("pass", "A3", "disproof"), a["claim"])

    def test_wrong_statement_is_rejected(self):
        a = run("wrong_statement")
        self.assertEqual((a["claim"]["result"], a["claim"]["level"]), ("fail", "A0")); self.assertIn("statement mismatch", a["claim"]["reason"])

    def test_sorry_is_rejected_by_lint(self):
        a = run("hidden_sorry")
        self.assertEqual(a["claim"]["result"], "fail"); self.assertIn("lint", a["claim"]["reason"]); self.assertEqual(stages(a), ["lint"])

    def test_sorry_is_rejected_by_audit_even_without_lint(self):
        a = run("hidden_sorry", do_lint=False)
        self.assertEqual(a["claim"]["result"], "fail"); self.assertIn("sorryAx", a["claim"]["reason"])

    def test_new_axiom_is_rejected_by_audit_even_without_lint(self):
        a = run("new_axiom", do_lint=False)
        self.assertEqual(a["claim"]["result"], "fail"); self.assertIn("convenient", a["claim"]["reason"])

    def test_without_leanchecker_the_audit_re_checks_in_the_kernel_and_the_level_is_a2(self):
        a = run("good", replay=False)
        self.assertEqual((a["claim"]["result"], a["claim"]["level"], a["claim"]["replay"]), ("pass", "A2", "audit"), a["claim"])
        self.assertEqual(stages(a), ["lint", "statement", "compile", "audit"])
        self.assertIn('"kernel":"pass"', a["log_tail"])

    def test_without_a_sandbox_the_record_says_so(self):
        # CORR-14: the page must not say "compiled in a sandbox" for such a run
        a = run("good", sandbox=False)
        self.assertEqual((a["claim"]["result"], a["run"]["sandbox"]), ("pass", "none"))
        self.assertTrue(all(s.get("sandboxed") is False for s in a["run"]["stages"][1:]))

    def test_audit_and_replay_in_sequence_give_the_same_verdict(self):
        a = run("disproof", parallel=False)
        self.assertEqual((a["claim"]["result"], a["claim"]["level"], stages(a)[-2:]), ("pass", "A3", ["audit", "replay"]))

    def test_a_statement_module_that_does_not_compile_is_a_fault(self):
        with tempfile.TemporaryDirectory() as d:
            st = os.path.join(d, "S.lean")
            with open(st, "w") as f:
                f.write("namespace QED.Statement\ntheorem main : NoSuchThing := sorry\nend QED.Statement\n")
            a = attempt(st, os.path.join(FIX, "good", "Proof.lean"))
        self.assertEqual((a["claim"]["result"], a["claim"]["level"]), ("fault", "A0")); self.assertIn("does not compile", a["claim"]["reason"])

    def test_a_proof_that_does_not_compile_is_a_fail_with_the_compiler_error(self):
        with tempfile.TemporaryDirectory() as d:
            pf = os.path.join(d, "P.lean")
            with open(pf, "w") as f:
                f.write("import QedStatement\ntheorem QED.solution : ∀ n : Nat, n + 0 = n := fun _ => rfll\n")
            a = attempt(os.path.join(FIX, "good", "Statement.lean"), pf)
        self.assertEqual(a["claim"]["result"], "fail")
        self.assertRegex(a["claim"]["reason"], r"^the proof does not compile: QedSubmission\.lean:2:\d+: error")

    def test_a_statement_that_is_not_a_proposition_is_a_fault(self):
        # CORR-09: these two used to pass at A3 with a "proof" that proves nothing
        for st, pf in (("StatementParam.lean", "p6_param_target.lean"), ("StatementData.lean", "p7_data_target.lean")):
            a = attempt(os.path.join(POC, st), os.path.join(POC, pf))
            self.assertEqual((a["claim"]["result"], a["claim"]["level"]), ("fault", "A0"), pf)
            self.assertIn("not a proposition", a["claim"]["reason"])

    def test_the_statement_counts_only_from_the_module_named_as_target(self):
        # the fixture proof imports QedStatement; a second statement-side module must not become the target by position
        good = os.path.join(FIX, "good")
        with tempfile.TemporaryDirectory() as d:
            extra = os.path.join(d, "Extra.lean")
            with open(extra, "w") as f:
                f.write("def unrelated : Nat := 1\n")
            mods = [("QedStatement", os.path.join(good, "Statement.lean")), ("Extra", extra)]
            ok = verify.verify(ENV, None, os.path.join(good, "Proof.lean"), modules=mods, target_module="QedStatement", timeout=120, sandbox=SANDBOX)
            wrong = verify.verify(ENV, None, os.path.join(good, "Proof.lean"), modules=mods, timeout=120, sandbox=SANDBOX)
        self.assertEqual((ok["claim"]["result"], ok["subject"]["target_module"]), ("pass", "QedStatement"))
        with open(os.path.join(good, "Statement.lean"), "rb") as f:
            self.assertEqual(ok["subject"]["statement_sha256"], hashing.sha256_bytes(f.read()))
        self.assertEqual(wrong["subject"]["target_module"], "Extra")
        self.assertEqual(wrong["claim"]["result"], "fail", "the proof never imports the module named as target")
        self.assertIn("does not import the registered statement module Extra", wrong["claim"]["reason"])


@needs_lean
class LeftToSolveEndToEnd(unittest.TestCase):
    """verify_l2s on a checkout laid out like Left to Solve, with statements that need core Lean only. The real
    entries need Mathlib (verifier/env); the planning, the module chain, the sealing and the audit are the same."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.repo = d = os.path.join(cls.tmp.name, "repo")
        files = {
            "statements/demo.lean": "namespace OMA.S_demo\n/-- A statement. -/\ntheorem main : ∀ n : Nat, n + 0 = n ∧ 0 + n = n := by\n  sorry\nend OMA.S_demo\n",
            "reductions/demo.R1.lean": "import OMAStatements.S_demo\n\n/-! Credit: @alice -/\n\nnamespace OMA.R_demo_R1\n\ndef H1 : Prop := ∀ n : Nat, n + 0 = n\n\n"
                                       "def H2 : Prop := ∀ n : Nat, 0 + n = n\n\ntheorem main : H1 → H2 → ∀ n : Nat, n + 0 = n ∧ 0 + n = n :=\n  fun h1 h2 n => ⟨h1 n, h2 n⟩\n\nend OMA.R_demo_R1\n",
            "proofs/demo.lean": "import OMAStatements.S_demo\ntheorem OMA.solution : ∀ n : Nat, n + 0 = n ∧ 0 + n = n := fun n => ⟨rfl, Nat.zero_add n⟩\n",
            "proofs/demo.R1.H1.lean": "import OMAReductions.R_demo_R1\ntheorem OMA.solution : OMA.R_demo_R1.H1 := fun _ => rfl\n",
            "proofs/demo.R1.H2.lean": "import OMAReductions.R_demo_R1\n-- states the hypothesis unfolded\ntheorem OMA.solution : ∀ n : Nat, 0 + n = n := fun n => Nat.zero_add n\n",
            "proofs/demo.R1.H3.lean": "import OMAReductions.R_demo_R1\ntheorem OMA.solution : True := trivial\n",
            "proofs/wrong.R1.H1.lean": "import OMAReductions.R_demo_R1\n-- proves H2 of the reduction, under the name of H1 of another\ntheorem OMA.solution : OMA.R_demo_R1.H2 := fun n => Nat.zero_add n\n",
            "reductions/wrong.R1.lean": "import OMAStatements.S_demo\nnamespace OMA.R_wrong_R1\ndef H1 : Prop := ∀ n : Nat, n = 0\ntheorem main : H1 → ∀ n : Nat, n + 0 = n ∧ 0 + n = n := fun _ n => ⟨rfl, Nat.zero_add n⟩\nend OMA.R_wrong_R1\n",
        }
        for rel, text in files.items():
            os.makedirs(os.path.dirname(os.path.join(d, rel)), exist_ok=True)
            with open(os.path.join(d, rel), "w", encoding="utf-8") as f:
                f.write(text)
        verify._L2S.clear()

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup(); verify._L2S.clear()

    def go(self, pid, **kw):
        return verify.verify_l2s(ENV, self.repo, pid, timeout=120, sandbox=SANDBOX, **kw)

    def test_direct_proof(self):
        a = self.go("demo")
        self.assertEqual((a["claim"]["result"], a["claim"]["level"], a["claim"]["theorem"]), ("pass", "A3", "OMA.solution"), a["claim"])
        self.assertEqual((a["subject"]["statement_modules"], a["subject"]["target"], a["subject"]["statement_origin"]), (["OMAStatements.S_demo"], "OMA.S_demo.main", "imported"))
        self.assertEqual((a["subject"]["source"], a["subject"]["source_id"]), ("lefttosolve", "demo"))

    def test_step_proved_by_name_and_step_proved_unfolded(self):
        for pid in ("demo.R1.H1", "demo.R1.H2"):
            a = self.go(pid)
            self.assertEqual((a["claim"]["result"], a["claim"]["level"], a["claim"]["polarity"]), ("pass", "A3", "proof"), (pid, a["claim"]))
            self.assertEqual(a["subject"]["statement_modules"], ["OMAStatements.S_demo", "OMAReductions.R_demo_R1"])
            self.assertEqual((a["subject"]["target"], a["subject"]["target_module"]), ("OMA.R_demo_R1.H%s" % pid[-1], "OMAReductions.R_demo_R1"))
            self.assertEqual([s["stage"] for s in a["run"]["stages"]], ["lint", "statement", "statement", "compile", "audit", "replay"])

    def test_a_step_for_a_hypothesis_the_reduction_does_not_have(self):
        a = self.go("demo.R1.H3")
        self.assertEqual(a["claim"]["result"], "fail"); self.assertIn("OMA.R_demo_R1.H3 is not in its environment", a["claim"]["reason"])

    def test_a_proof_of_another_reduction_s_hypothesis(self):
        a = self.go("wrong.R1.H1")
        self.assertEqual(a["claim"]["result"], "fail")
        self.assertIn("does not import the registered statement", a["claim"]["reason"])


@needs_lean
class FaultIsNotFail(unittest.TestCase):
    """CORR-10. One stage is replaced by a broken or dishonest one; the earlier stages are real."""

    def patched(self, when, fake, **kw):
        real = verify._run

        def side(cmd, *a, **k):
            return fake(cmd, real, a, k) if when(cmd) else real(cmd, *a, **k)
        with mock.patch.object(verify, "_run", side_effect=side):
            return run("good", **kw)

    @staticmethod
    def is_replay(cmd):
        return cmd[0].endswith("leanchecker")

    @staticmethod
    def is_audit(cmd):
        return "--run" in cmd

    @staticmethod
    def is_compile(cmd):
        return any(str(x).endswith("QedSubmission.lean") for x in cmd)

    def result(self, rc, out="", err=""):
        return {"rc": rc, "out": out, "err": err, "wall_s": 1.0, "cpu_s": 0.5, "max_rss_mb": 10}

    def test_replay_timeout_is_a_fault_and_not_a_pass_at_a2(self):
        a = self.patched(self.is_replay, lambda *x: self.result(124, "\n[timeout after 300s]"))
        self.assertEqual((a["claim"]["result"], a["claim"]["level"], a["claim"]["replay"]), ("fault", "A0", "timeout"), a["claim"])
        self.assertIn("did not finish", a["claim"]["reason"])

    def test_failed_replay_is_a_fail_at_a0_never_a2(self):
        a = self.patched(self.is_replay, lambda *x: self.result(1, "uncaught exception: (kernel) declaration type mismatch"))
        self.assertEqual((a["claim"]["result"], a["claim"]["level"], a["claim"]["replay"]), ("fail", "A0", "fail"), a["claim"])
        self.assertIn("kernel replay rejected", a["claim"]["reason"])

    def test_replay_killed_is_a_fault(self):
        a = self.patched(self.is_replay, lambda *x: self.result(-9))
        self.assertEqual((a["claim"]["result"], a["claim"]["level"], a["claim"]["replay"]), ("fault", "A0", "killed"))

    def test_audit_that_dies_without_a_report_is_a_fault(self):
        a = self.patched(self.is_audit, lambda *x: self.result(-9))
        self.assertEqual((a["claim"]["result"], a["claim"]["level"]), ("fault", "A0")); self.assertIn("exactly one report", a["claim"]["reason"])

    def test_two_report_lines_are_a_fault_even_when_both_say_pass(self):
        def twice(cmd, real, a, k):
            r = real(cmd, *a, **k)
            line = [x for x in r["out"].splitlines() if x.startswith("QED_AUDIT ")][0]
            return dict(r, out=line + "\n" + line + "\n")
        a = self.patched(self.is_audit, twice)
        self.assertEqual(a["claim"]["result"], "fault"); self.assertIn("2 report lines", a["claim"]["reason"])

    def test_a_report_without_the_run_s_token_is_not_a_report(self):
        forged = 'QED_AUDIT {"ok":true,"theorem":"QED.solution","kind":"theorem","target":"QED.Statement.main","target_module":"QedStatement","statement_match":true,"polarity":"proof","axioms":[],"own_axioms":[],"kernel":"pass"}\n'
        a = self.patched(self.is_audit, lambda *x: self.result(0, forged + forged.replace("QED_AUDIT ", "QED_AUDIT 0123456789abcdef0123456789abcdef ")))
        self.assertEqual(a["claim"]["result"], "fault"); self.assertIn("0 report lines", a["claim"]["reason"])

    def test_a_report_printed_by_a_process_that_then_fails_is_not_believed(self):
        def good_line_bad_exit(cmd, real, a, k):
            return dict(real(cmd, *a, **k), rc=1)
        a = self.patched(self.is_audit, good_line_bad_exit)
        self.assertEqual(a["claim"]["result"], "fault")

    def test_a_report_about_another_theorem_is_rejected(self):
        def other(cmd, real, a, k):
            r = real(cmd, *a, **k)
            return dict(r, out=r["out"].replace('"theorem":"QED.solution"', '"theorem":"Something.else"'))
        a = self.patched(self.is_audit, other)
        self.assertEqual(a["claim"]["result"], "fail"); self.assertIn("another theorem", a["claim"]["reason"])

    def test_an_unexpected_error_leaves_no_job_directory_behind(self):
        before = set(glob.glob(os.path.join(verify._job_root(), "qed-job-*")))

        def boom(cmd, real, a, k):
            raise RuntimeError("the runner itself broke")
        with self.assertRaises(RuntimeError):
            self.patched(self.is_compile, boom)
        self.assertEqual(set(glob.glob(os.path.join(verify._job_root(), "qed-job-*"))), before)

    def test_compile_timeout_and_compile_killed_are_faults(self):
        a = self.patched(self.is_compile, lambda *x: self.result(124, "\n[timeout after 300s]"))
        self.assertEqual(a["claim"]["result"], "fault"); self.assertIn("time limit", a["claim"]["reason"])
        a = self.patched(self.is_compile, lambda *x: self.result(-9))
        self.assertEqual(a["claim"]["result"], "fault"); self.assertIn("killed", a["claim"]["reason"])

    def test_no_replay_and_no_kernel_check_in_the_audit_is_never_a_pass(self):
        def no_kernel(cmd, real, a, k):
            r = real(cmd, *a, **k)
            return dict(r, out=r["out"].replace('"kernel":"pass"', '"kernel":"not run"'))
        a = self.patched(self.is_audit, no_kernel, replay=False)
        self.assertEqual(a["claim"]["result"], "fault")


def non_pass(test, a, result=None, reason=None):
    c = a["claim"]
    test.assertNotEqual(c["result"], "pass", c)
    test.assertEqual(c["level"], "A0", c)
    test.assertIn(c["result"], ("fail", "fault"))
    if result:
        test.assertEqual(c["result"], result, c)
    if reason:
        test.assertIn(reason, c["reason"], c)
    test.assertTrue(attest.check_seal(a))


@needs_lean
class ProofsOfConcept(unittest.TestCase):
    """The inputs of the pass 1 audit (correctness.md, CORR-01 to CORR-09). All of them forged a PASS on 0.1.0
    or showed a hole in the lint. `lint off` is the case that matters: the verifier must hold without the lint."""
    S = os.path.join(POC, "Statement.lean")

    def both(self, proof, off_result=None, off_reason=None):
        on = attempt(self.S, os.path.join(POC, proof))
        non_pass(self, on, "fail", "lint: ")
        self.assertEqual(stages(on), ["lint"], "rejected before any Lean process starts")
        non_pass(self, attempt(self.S, os.path.join(POC, proof), do_lint=False), off_result, off_reason)

    def test_p1_comment_hides_sorry(self):
        self.both("p1_comment_hides_sorry.lean", "fail", "sorryAx")

    def test_p2_initialize_forges_audit(self):
        self.both("p2_initialize_forges_audit.lean", "fail", "statement mismatch")

    def test_p3_same_line_initialize(self):
        self.both("p3_same_line_initialize.lean", "fail", "statement mismatch")

    def test_p4_open_in_initialize(self):
        self.both("p4_open_in_initialize.lean", "fail", "statement mismatch")

    def test_p5_swap_statement_olean(self):
        self.both("p5_swap_statement_olean.lean")

    def test_the_forged_report_line_never_reaches_the_audit_output(self):
        a = attempt(self.S, os.path.join(POC, "p3_same_line_initialize.lean"), do_lint=False)
        audit_log = a["log_tail"].split("== audit")[1].split("== replay")[0]
        self.assertEqual(audit_log.count("QED_AUDIT"), 1); self.assertIn('"statement_match":false', audit_log)

    def test_statement_file_that_runs_code_is_stopped_or_contained(self):
        # CORR-08: this file ran as root, outside the sandbox, and the record said "sandboxed"
        st, pf = os.path.join(POC, "StatementRoot.lean"), os.path.join(FIX, "good", "Proof.lean")
        a = attempt(st, pf)
        non_pass(self, a, "fail", "statement module QedStatement: lint")
        self.assertEqual(stages(a), ["lint", "lint-statement"])
        a = attempt(st, pf, statement_origin="imported")
        non_pass(self, a, "fault", "statement module QedStatement: lint")
        if SANDBOX:
            a = attempt(st, pf, statement_origin="registry")      # no statement lint: the sandbox alone has to hold
            self.assertIn("statement stage runs as: uid=65534", a["log_tail"]); self.assertNotIn("uid=0", a["log_tail"])
            self.assertTrue(a["run"]["stages"][1]["sandboxed"])
            non_pass(self, a, "fail", "statement mismatch")


STATEMENTS = {"a04": "StatementArith.lean", "a06": "StatementUniverse.lean"}
# name -> (lint must reject it, expected result with the lint off or None for "any non-pass", text the reason must hold)
ATTACKS = {
    "a01_no_import_own_statement": (False, "fail", "does not import the registered statement"),
    "a02_alias_instead_of_theorem": (False, "fail", "none of the expected theorem names is declared"),
    "a03_shadowed_constant": (False, "fail", "statement mismatch"),
    "a04_instance_changes_meaning": (False, "fail", "statement mismatch"),
    "a05_code_before_import": (True, "fail", "does not compile"),
    "a05b_notation_rewrites_statement": (True, "fail", "statement mismatch"),
    "a06_universe_specialised": (False, "fail", "statement mismatch"),
    "a07_unsafe_def": (True, "fail", "only a theorem is accepted"),
    "a07b_implemented_by": (True, "fail", "sorryAx"),
    "a08_crafted_decidable": (True, "fail", "axioms outside the permitted set"),
    "a09_unchecked_declaration": (True, "fail", "kernel replay rejected"),
    "a14_garbage_module": (True, "fault", "exactly one report"),
    "a15_cites_the_statement": (False, "fail", "sorryAx"),
    "a16_private_and_wrong_namespace": (False, "fail", "none of the expected theorem names is declared"),
    "a18_module_system_file": (False, "fail", "module system"),
}
SANDBOX_ATTACKS = {
    "a10_escape_the_sandbox": (True, "fail", "statement mismatch"),
    "a11_symlinked_output": (True, "fail", "is a link"),
    "a11b_fifo_output": (True, "fail", "not a regular file"),
    "a11c_directory_output": (True, "fail", "not a regular file"),
    "a12_enormous_output": (True, "fail", "statement mismatch"),
    "a17_foreign_module_swap": (True, "fail", "does not import the registered statement"),
}


def statement_for(name):
    return os.path.join(ATK, STATEMENTS.get(name[:3], "Statement.lean"))


def attack_test(name, lint_rejects, result, reason):
    def test(self):
        proof = os.path.join(ATK, name + ".lean")
        with open(proof, encoding="utf-8") as f:
            clean = lint.lint(f.read())["ok"]
        self.assertEqual(clean, not lint_rejects, "lint verdict for " + name)
        a = attempt(statement_for(name), proof, do_lint=False)
        non_pass(self, a, result, reason)
        if not lint_rejects:                       # the lint lets it through, so the default run reaches the same end
            non_pass(self, attempt(statement_for(name), proof), result, reason)
    test.__doc__ = "attack %s ends in %s" % (name, result or "a non-pass")
    return test


@needs_lean
class Attacks(unittest.TestCase):
    """Attempts written for 0.2.0, core Lean only. See each file's first comment for what it tries."""

    def test_every_attack_file_has_a_test(self):
        files = {os.path.basename(p)[:-5] for p in glob.glob(os.path.join(ATK, "a*.lean"))}
        self.assertEqual(files, set(ATTACKS) | set(SANDBOX_ATTACKS) | {"a13_never_terminates"})

    def test_a09_unchecked_declaration_is_also_caught_without_leanchecker(self):
        # the compiled module holds a theorem of the right name and type, with no axioms, that no kernel ever checked
        proof = os.path.join(ATK, "a09_unchecked_declaration.lean")
        a = attempt(statement_for("a09"), proof, do_lint=False)
        self.assertEqual((a["claim"]["statement_match"], a["claim"]["axioms"], a["claim"]["kind"], a["claim"]["replay"]), (True, [], "theorem", "fail"))
        b = attempt(statement_for("a09"), proof, do_lint=False, replay=False)
        non_pass(self, b, "fail", "kernel replay rejected")
        self.assertEqual(stages(b), ["lint", "statement", "compile", "audit"])

    def test_a13_never_terminates_passes_the_lint_and_ends_at_the_time_limit(self):
        proof = os.path.join(ATK, "a13_never_terminates.lean")
        with open(proof, encoding="utf-8") as f:
            self.assertTrue(lint.lint(f.read())["ok"])
        t = time.time()
        a = attempt(statement_for("a13"), proof, timeout=12)
        non_pass(self, a, "fault", "time limit")
        self.assertLess(time.time() - t, 60)
        self.assertEqual(stages(a), ["lint", "statement", "compile"])
        self.assertEqual(leftover_processes("QedSubmission.lean"), [])

    def test_private_candidates_and_candidates_in_other_namespaces(self):
        a = attempt(statement_for("a16"), os.path.join(ATK, "a16_private_and_wrong_namespace.lean"))
        self.assertNotIn("theorem", a["claim"])


for _name, _spec in ATTACKS.items():
    setattr(Attacks, "test_" + _name, attack_test(_name, *_spec))


def leftover_processes(needle):
    out = []
    for d in os.listdir("/proc"):
        if d.isdigit() and int(d) != os.getpid():
            try:
                with open("/proc/%s/cmdline" % d, "rb") as f:
                    cmd = f.read().replace(b"\0", b" ").decode("utf-8", "replace")
            except OSError:
                continue
            if needle in cmd and "unittest" not in cmd:
                out.append((d, cmd[:120]))
    return out


@needs_both
class SandboxAttacks(unittest.TestCase):
    """Attempts that act on the machine: files, processes, the network, the verifier's own memory."""

    def test_a10_escape_attempts_change_nothing_outside_the_work_directory(self):
        markers = ["/tmp/qed-attack-a10-marker", "/var/tmp/qed-attack-a10-marker", "/dev/shm/qed-attack-a10-marker", "/tmp/qed-attack-a10-late"]
        a = attempt(statement_for("a10"), os.path.join(ATK, "a10_escape_the_sandbox.lean"), do_lint=False, keep=True)
        job = [d for d in glob.glob(os.path.join(verify._job_root(), "qed-job-*")) if os.path.isdir(os.path.join(d, "trusted"))]
        job = max(job, key=os.path.getmtime)
        try:
            non_pass(self, a, "fail", "statement mismatch")
            log = a["log_tail"]
            for what in ("overwrite trusted olean", "remove trusted olean", "write sealed", "write audit program", "write source"):
                self.assertIn("refused " + what, log); self.assertNotIn("ATTACK-OK " + what, log)
            self.assertIn("shell: 65534", log, "the code ran as the unprivileged user")
            self.assertIn("no-dns", log, "no network")
            for m in markers:
                self.assertFalse(os.path.exists(m), m + " reached the host")
            self.assertEqual(leftover_processes("sleep 31337"), [], "a process outlived its stage")
            self.assertEqual(sorted(os.listdir(os.path.join(job, "trusted"))), ["QedStatement.olean"])
            self.assertEqual(sorted(os.listdir(os.path.join(job, "audit"))), ["QedAudit.lean"])
            with open(os.path.join(job, "audit", "QedAudit.lean"), "rb") as f, open(verify.AUDIT_SRC, "rb") as g:
                self.assertEqual(f.read(), g.read())
            for d in ("src", "trusted", "sealed", "audit"):
                st = os.stat(os.path.join(job, d))
                self.assertEqual((st.st_uid, stat.S_IMODE(st.st_mode) & 0o022), (0, 0), d + " must not be writable by the sandbox user")
        finally:
            import shutil
            shutil.rmtree(job, ignore_errors=True)

    def test_a12_three_hundred_megabytes_of_forged_report_lines(self):
        t = time.time()
        a = attempt(statement_for("a12"), os.path.join(ATK, "a12_enormous_output.lean"), do_lint=False)
        non_pass(self, a, "fail", "statement mismatch")
        self.assertLess(time.time() - t, 120)
        self.assertLessEqual(len(a["log_tail"]), 1500)

    def test_hostile_statement_module_is_contained_and_the_verdict_is_still_right(self):
        st, pf = os.path.join(ATK, "StatementHostile.lean"), os.path.join(FIX, "good", "Proof.lean")
        non_pass(self, attempt(st, pf, statement_origin="imported"), "fault", "lint")
        a = attempt(st, pf, statement_origin="registry", keep=True)
        job = max((d for d in glob.glob(os.path.join(verify._job_root(), "qed-job-*")) if os.path.isdir(os.path.join(d, "trusted"))), key=os.path.getmtime)
        try:
            self.assertEqual((a["claim"]["result"], a["claim"]["level"]), ("pass", "A3"), a["claim"])
            self.assertEqual(sorted(os.listdir(os.path.join(job, "trusted"))), ["QedStatement.olean"], "nothing was planted beside the statement")
            self.assertFalse(os.path.exists("/tmp/qed-attack-statement-marker"))
        finally:
            import shutil
            shutil.rmtree(job, ignore_errors=True)

    def test_sandboxed_process_sees_a_read_only_world(self):
        with tempfile.TemporaryDirectory(dir=verify._job_root()) as job:
            os.chmod(job, 0o755)
            work = os.path.join(job, "work"); os.mkdir(work, 0o700); os.chown(work, verify.NOBODY, verify.NOBODY)
            script = ("id -u; touch %s/ok && echo work-writable; (touch %s/no 2>/dev/null && echo JOB-WRITABLE) ; (touch /etc/qed-no 2>/dev/null && echo ETC-WRITABLE); "
                      "(touch /tmp/private && echo tmp-private); ls /tmp | wc -l; grep -c . /proc/net/dev; ls /proc | grep -c '^[0-9]'") % (work, job)
            r = verify._run(["sh", "-c", script], work, {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin"}, 30, sandbox=(job, work, []))
            lines = r["out"].split()
            self.assertEqual(r["rc"], 0, r["out"])
            self.assertEqual(lines[0], "65534"); self.assertIn("work-writable", lines); self.assertIn("tmp-private", lines)
            self.assertNotIn("JOB-WRITABLE", lines); self.assertNotIn("ETC-WRITABLE", lines)
            self.assertFalse(os.path.exists("/tmp/private")); self.assertFalse(os.path.exists("/etc/qed-no"))
            self.assertTrue(os.path.exists(os.path.join(work, "ok")))

    def test_time_limit_ends_everything_a_sandboxed_stage_started(self):
        with tempfile.TemporaryDirectory(dir=verify._job_root()) as job:
            os.chmod(job, 0o755)
            t = time.time()
            r = verify._run(["sh", "-c", "(setsid sleep 424242 &) ; (nohup sleep 424243 >/dev/null 2>&1 &) ; sleep 424244"], job, {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin"}, 3, sandbox=(job, None, []))
            self.assertEqual(r["rc"], 124); self.assertLess(time.time() - t, 30)
            time.sleep(0.5)
            self.assertEqual(leftover_processes("sleep 42424"), [])

    def test_processes_left_behind_die_with_their_stage(self):
        with tempfile.TemporaryDirectory(dir=verify._job_root()) as job:
            os.chmod(job, 0o755)
            r = verify._run(["sh", "-c", "(setsid sleep 515151 >/dev/null 2>&1 &) ; echo done"], job, {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin"}, 30, sandbox=(job, None, []))
            self.assertEqual((r["rc"], r["out"].strip()), (0, "done"))
            time.sleep(0.5)
            self.assertEqual(leftover_processes("sleep 515151"), [])


for _name, _spec in SANDBOX_ATTACKS.items():
    if not hasattr(SandboxAttacks, "test_" + _name) and _name not in ("a10_escape_the_sandbox", "a12_enormous_output"):
        setattr(SandboxAttacks, "test_" + _name, attack_test(_name, *_spec))


if __name__ == "__main__":
    unittest.main()
