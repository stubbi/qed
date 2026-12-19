"""deploy/lean/replay/same-verdicts.sh compares a checker that replays a run's modules in one process
against its upstream program run once per module, and the image build stops when a verdict differs
(ADR 0026).

Stand-ins answer like the programs. `lean -o` writes `compiled` to its output and `lean --run
Forge.lean` writes `forged` to its third argument. Each checker prints `replaying <module>` for each
module it is given, and fails on a module whose file is forged, naming what the fixture's source
names, as the real programs name the constant or import that fails, and on a Dup module also the
kernel's error for the name it redeclares. QedDupI is the exception: its forged import has the same
theorem, which QED's programs keep. Variants misbehave only when given
several modules, as a shared import would, or on the modules that redeclare a name of their
imports. The comparison must pass the stand-ins that agree, run every case it names, and fail every
variant. Other tests check that both build steps run it, that the lean4lean build checks the
replay it copies, that the driver keeps each module's environment to its own imports, and that
both programs replay a module's constants through the check of names its imports have.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from support import ROOT

REPLAY = ROOT / "deploy/lean/replay"
SCRIPT = REPLAY / "same-verdicts.sh"

FAKE_LEAN = """#!/bin/sh
if [ "$1" = --run ]; then printf 'forged\\n' > "$5"; exit 0; fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then shift; printf 'compiled\\n' > "$1"; fi
  shift
done
"""

# @ONE@ runs, for each module, when the checker is given one module; @SEVERAL@ when it is given
# several. Both default to the module's own verdict.
CHECKER = """#!/bin/sh
fixtures=@FIXTURES@
modules=""
for a in "$@"; do case "$a" in -*) ;; *) modules="$modules $a" ;; esac; done
several=no
[ "$(echo $modules | wc -w)" -gt 1 ] && several=yes
first=$(echo $modules | cut -d ' ' -f 1)
count=0
for m in $modules; do
  file=""
  for dir in $(printf '%s' "$LEAN_PATH" | tr : ' '); do
    [ -e "$dir/$m.olean" ] && file="$dir/$m.olean" && break
  done
  [ -n "$file" ] || { echo "uncaught exception: Could not find any oleans for: $m" >&2; exit 1; }
  bad=no
  grep -q forged "$file" && bad=yes
  [ "$m" = QedDupI ] && bad=no
  @HOOK@
  @PRINT@
  if [ "$bad" = yes ]; then
    echo "checker found a problem in $m: $(cat "$fixtures/$m.lean")" >&2
    case "$m" in QedDup*)
      echo "(kernel) constant has already been declared '$(awk '$1 == "theorem" { print $2 }' "$fixtures/$m.lean")'" >&2 ;;
    esac
    @EXIT@
  fi
  count=$((count + 1))
done
@COUNT@
"""


def checker(hook: str = "", exit: str = "exit 1", count: str = "", show: str = 'echo "replaying $m"') -> str:
    return (
        CHECKER.replace("@FIXTURES@", str(REPLAY / "fixtures"))
        .replace("@HOOK@", hook or ":")
        .replace("@EXIT@", exit)
        .replace("@COUNT@", count or ":")
        .replace("@PRINT@", show)
    )


AGREEING = checker()
# Counts checked declarations as lean4lean does, one per module.
COUNTING = checker(count='echo "checked $count declarations"')
# Accepts, given several modules, what it rejects alone: a module whose environment held what
# another module imported, or a theorem another module had declared.
ACCEPTS_IN_ONE_PROCESS = checker(hook='[ "$several" = yes ] && bad=no')
# Rejects, given several modules, a module it accepts alone: a name another module declared.
REJECTS_IN_ONE_PROCESS = checker(hook='[ "$several" = yes ] && [ "$m" = QedK2 ] && bad=yes')
# Names the problem, given several modules, and exits 0.
EXITS_ZERO_IN_ONE_PROCESS = checker(exit='[ "$several" = yes ] || exit 1')
# Replays only the first of several modules.
FIRST_ONLY = checker(hook='[ "$several" = yes ] && [ "$count" -gt 0 ] && break')
# Counts one declaration fewer given several modules.
MISCOUNTS = checker(
    count='[ "$several" = yes ] && count=$((count - 1)); echo "checked $count declarations"'
)
# Prints no module it replays.
SILENT = checker(show=":")
# Fails, given several modules, without saying what.
UNNAMED_IN_ONE_PROCESS = checker(
    hook='[ "$several" = yes ] && [ "$bad" = yes ] && exit 1'
)
# Fails, given one module, without saying what.
UNNAMED_ALONE = checker(hook='[ "$several" = no ] && [ "$bad" = yes ] && exit 1')
# Accepts the forged QedR only when it comes first of several modules: no case lists it so, and
# only the reversed run of `QedC1 QedR` gives that order.
ACCEPTS_IN_THE_REVERSED_ORDER = checker(
    hook='[ "$several" = yes ] && [ "$first" = QedR ] && [ "$m" = QedR ] && bad=no'
)
FAILS_EVERYTHING = checker(hook="bad=yes")
PASSES_EVERYTHING = checker(hook="bad=no")
# Upstream leanchecker: skips a redeclared theorem whose statement matches its import's, unchecked.
SKIPS_REDECLARED = checker(hook='case "$m" in QedDupT | QedDupS) bad=no ;; esac')
# Upstream lean4lean: refuses every name the imports have, the same theorem too.
REFUSES_EVERY_REDECLARED = checker(hook='[ "$m" = QedDupI ] && bad=yes')
# Accepts a redeclared theorem with another proof.
ACCEPTS_ANOTHER_PROOF = checker(hook='[ "$m" = QedDupT ] && bad=no')
# Refuses a redeclared theorem, but exits 0.
REFUSES_WITH_EXIT_ZERO = checker(exit='case "$m" in QedDup*) ;; *) exit 1 ;; esac')
# Refuses a redeclared theorem without naming it.
REFUSES_WITHOUT_A_NAME = checker(hook='case "$m" in QedDupT | QedDupS) echo "refused $m" >&2; exit 1 ;; esac')
# Refuses a redeclared theorem with an error that names it, but not the kernel's error for it, as
# lean4lean's `-v` names every theorem it adds.
REFUSES_NAMING_ONLY = checker(
    hook="case \"$m\" in QedDupT | QedDupS | QedDupA) "
    "echo \"adding thmDecl $(awk '$1 == \"theorem\" { print $2 }' \"$fixtures/$m.lean\")\" >&2; exit 1 ;; esac"
)
# Accepts a theorem that redeclares an imported axiom.
ACCEPTS_A_THEOREM_FOR_AN_AXIOM = checker(hook='[ "$m" = QedDupA ] && bad=no')
# Keeps the same theorem, but replays only the first of several modules.
KEEPS_FIRST_ONLY = checker(hook='[ "$m" = QedDupI ] && [ "$several" = yes ] && break')

# Every case the comparison must run, in order: the expectation and the modules. Each case of
# several modules also runs in the reverse order.
CASES = [
    ("ok", "QedC1"),
    ("ok", "QedC1 QedC2"),
    ("ok", "QedC1 QedC2 QedC3"),
    ("ok", "QedC1 QedC2 QedC3 QedC4"),
    ("ok", "QedC1 QedC2 QedC3 QedC4 QedC5"),
    ("ok", "QedC1 QedC2 QedC3 QedC4 QedC5 QedC6"),
    ("ok", "QedD0 QedD1 QedD2 QedD3"),
    ("ok", "QedU1 QedU2 QedU3"),
    ("ok", "QedK1 QedK2"),
    ("ok", "QedU2 QedL1"),
    ("fails", "QedBad"),
    ("fails", "QedC1 QedBad QedC2"),
    ("fails", "QedOnBad QedBad"),
    ("fails", "QedT2 QedT1"),
    ("fails", "QedT1 QedOnT2"),
    ("fails", "QedO1 QedU3"),
    ("fails", "QedR"),
    ("fails", "QedC1 QedR"),
    ("refused", "QedDupT"),
    ("refused", "QedT2 QedDupT"),
    ("refused", "QedDupS"),
    ("refused", "QedDupA"),
    ("refused", "QedA0 QedDupA"),
    ("kept", "QedDupI"),
    ("kept", "QedT2 QedDupI"),
    ("same", "QedP0 QedC1"),
]
RUNS = [
    run
    for _, modules in CASES
    for run in ([modules] if " " not in modules else [modules, " ".join(reversed(modules.split()))])
]


def compare(upstream: str, ours: str) -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory() as tmp:
        bin_dir = Path(tmp)
        for name, text in (("lean", FAKE_LEAN), ("upstream", upstream), ("ours", ours)):
            path = bin_dir / name
            path.write_text(text)
            path.chmod(0o755)
        env = dict(os.environ, PATH=f"{bin_dir}:/usr/bin:/bin")
        return subprocess.run(
            ["sh", str(SCRIPT), str(bin_dir / "upstream"), str(bin_dir / "ours")],
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )


class SameVerdicts(unittest.TestCase):
    def test_programs_that_agree_pass_every_case(self):
        for program in (AGREEING, COUNTING):
            run = compare(program, program)
            self.assertEqual(run.returncode, 0, run.stderr)
            ran = [line.split(": ")[1] for line in run.stdout.splitlines() if line.startswith("same-verdicts: ")]
            self.assertEqual(ran, RUNS)

    def test_every_case_has_its_expectation(self):
        text = SCRIPT.read_text()
        checks = [line.split() for line in text.splitlines() if line.startswith("check ")]
        self.assertEqual([c[1] for c in checks], [want for want, _ in CASES])
        for check, (_, modules) in zip(checks, CASES):
            self.assertTrue(" ".join(check).endswith(modules), check)

    def test_accepting_in_one_process_what_a_process_per_module_rejects_does_not_pass(self):
        run = compare(AGREEING, ACCEPTS_IN_ONE_PROCESS)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedC1 QedBad QedC2 (QedBad.t): the exit codes differ", run.stderr)

    def test_rejecting_in_one_process_what_a_process_per_module_accepts_does_not_pass(self):
        run = compare(AGREEING, REJECTS_IN_ONE_PROCESS)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedK1 QedK2 (one name in two unconnected modules): the exit codes differ", run.stderr)

    def test_a_program_that_differs_only_in_its_exit_code_does_not_pass(self):
        run = compare(AGREEING, EXITS_ZERO_IN_ONE_PROCESS)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("the exit codes differ", run.stderr)

    def test_a_program_that_replays_fewer_modules_does_not_pass(self):
        run = compare(AGREEING, FIRST_ONLY)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedC1 QedC2 (a chain of two): they replayed other modules", run.stderr)

    def test_a_program_that_checks_other_declarations_does_not_pass(self):
        run = compare(COUNTING, MISCOUNTS)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedC1 QedC2 (a chain of two): they checked other declarations", run.stderr)

    def test_programs_that_show_no_module_do_not_pass(self):
        run = compare(SILENT, SILENT)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedC1 (a chain of one): a module was not replayed", run.stderr)

    def test_a_program_that_fails_without_naming_the_problem_does_not_pass(self):
        run = compare(AGREEING, UNNAMED_IN_ONE_PROCESS)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedC1 QedBad QedC2 (QedBad.t): ours did not name QedBad.t", run.stderr)

    def test_an_upstream_that_fails_without_naming_the_problem_does_not_pass(self):
        run = compare(UNNAMED_ALONE, UNNAMED_ALONE)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedBad (QedBad.t): upstream did not name QedBad.t", run.stderr)

    def test_a_program_wrong_only_in_the_reversed_order_does_not_pass(self):
        run = compare(AGREEING, ACCEPTS_IN_THE_REVERSED_ORDER)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedR QedC1 (QedDup.x): the exit codes differ", run.stderr)

    def test_programs_that_fail_every_run_do_not_pass(self):
        run = compare(FAILS_EVERYTHING, FAILS_EVERYTHING)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedC1 (a chain of one): upstream did not pass it", run.stderr)

    def test_programs_that_pass_every_run_do_not_pass(self):
        run = compare(PASSES_EVERYTHING, PASSES_EVERYTHING)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedBad (QedBad.t): upstream passed it", run.stderr)

    def test_a_redeclared_name_is_judged_by_ours_whatever_upstream_does(self):
        for upstream in (SKIPS_REDECLARED, REFUSES_EVERY_REDECLARED):
            run = compare(upstream, AGREEING)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn("same-verdicts: QedDupT: exit 1, upstream exit ", run.stdout)
            self.assertIn("same-verdicts: QedDupI: exit 0, upstream exit ", run.stdout)

    def test_accepting_a_redeclared_theorem_with_another_proof_does_not_pass(self):
        run = compare(SKIPS_REDECLARED, ACCEPTS_ANOTHER_PROOF)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedDupT (QedTwice.same): ours did not refuse it", run.stderr)

    def test_refusing_a_redeclared_theorem_with_exit_zero_does_not_pass(self):
        run = compare(AGREEING, REFUSES_WITH_EXIT_ZERO)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedDupT (QedTwice.same): ours did not refuse it", run.stderr)

    def test_refusing_a_redeclared_theorem_without_naming_it_does_not_pass(self):
        run = compare(AGREEING, REFUSES_WITHOUT_A_NAME)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedDupT (QedTwice.same): ours did not name QedTwice.same", run.stderr)

    def test_refusing_without_the_kernels_error_for_the_name_does_not_pass(self):
        run = compare(AGREEING, REFUSES_NAMING_ONLY)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedDupT (QedTwice.same): ours did not name QedTwice.same", run.stderr)

    def test_accepting_a_theorem_for_an_imported_axiom_does_not_pass(self):
        run = compare(AGREEING, ACCEPTS_A_THEOREM_FOR_AN_AXIOM)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedDupA (QedAx.t): ours did not refuse it", run.stderr)

    def test_refusing_the_same_theorem_does_not_pass(self):
        run = compare(AGREEING, REFUSES_EVERY_REDECLARED)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("QedDupI (a theorem the imports have the same): ours did not keep it", run.stderr)

    def test_keeping_the_same_theorem_without_replaying_every_module_does_not_pass(self):
        run = compare(AGREEING, KEEPS_FIRST_ONLY)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("a module was not replayed", run.stderr)


class Wiring(unittest.TestCase):
    def test_build_sh_compares_verdicts_after_modules(self):
        text = (ROOT / "deploy/lean/build.sh").read_text()
        self.assertIn(
            'if [ -n "${checker:-}" ]; then\n'
            '  cp ".lake/build/bin/$checker" "bin/$checker"\n'
            '  sh "$here/replay/same-modules.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"\n'
            '  sh "$here/replay/same-verdicts.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"\n'
            "fi\n",
            text,
        )

    def test_the_lean4lean_build_checks_what_it_copies_and_compares_verdicts(self):
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        stage = dockerfile[dockerfile.index("FROM debian AS lean") :]
        stage = stage[: stage.index("\nFROM ")]
        run = stage[stage.index("RUN git clone --quiet https://github.com/digama0/lean4lean .;") :]
        run = run[: run.index("\n\n")]
        steps = [
            'git checkout --quiet "${LEAN4LEAN_COMMIT}";',
            "sha256sum -c /src/deploy/lean/replay/lean4lean-replay.sha256;",
            "git apply -p0 /src/deploy/lean/replay/lean4lean.patch;",
            "lake build lean4lean qed-lean4lean;",
            "same-modules.sh bin/lean4lean bin/qed-lean4lean;",
            "same-verdicts.sh bin/lean4lean bin/qed-lean4lean;",
        ]
        self.assertEqual([run.index(s) for s in steps], sorted(run.index(s) for s in steps))
        self.assertNotRegex(run, r"\|\| *true|\|\| *:")

    def test_the_copied_replay_is_pinned_by_its_file(self):
        pinned = (REPLAY / "lean4lean-replay.sha256").read_text().split()
        self.assertEqual(len(pinned), 2)
        self.assertRegex(pinned[0], r"^[0-9a-f]{64}$")
        self.assertEqual(pinned[1], "Lean4Lean/Replay.lean")
        patch = (REPLAY / "lean4lean.patch").read_text()
        self.assertIn("deploy/lean/replay/lean4lean-replay.sha256", patch)


class Driver(unittest.TestCase):
    """What the image build checks with Lean, kept visible to the tests that run without it."""

    def test_each_module_gets_the_imports_of_its_own_process(self):
        text = (REPLAY / "QedModules.lean").read_text()
        state = text[text.index("def Imports.state") :]
        state = state[: state.index("\n\n")]
        for line in [
            "  let (_, s) ← (importModulesCore imports).run (← self.loaded.get)",
            "  let order ← IO.ofExcept <| closure (fun m => map[m]?.bind main?) imports",
            "  for m in order do",
            "  return (qed_private% Lean.Environment Lean.ImportState.mk) own order",
        ]:
            self.assertIn(line, state)
        closure = text[text.index("partial def closure") : text.index("/-- The import state")]
        visit = closure[closure.index("  visit (imports") :]
        # Each module after the modules it imports, transitively, as importModulesCore lists them.
        self.assertLess(visit.index("      visit d.imports\n"), visit.index("order.push i.module"))

    def test_both_programs_replay_from_the_shared_import(self):
        lc = (REPLAY / "leanchecker.patch").read_text()
        for line in [
            "-  let (_, s) ← importModulesCore mod.imports |>.run",
            "+  let s ← imports.state mod.imports",
            "-      tasks := tasks.push (m, ← IO.asTask (replayFromImports m))",
            "+    let imports ← QedModules.Imports.new",
            "+      if let .error e ← (replayFromImports imports m).toBaseIO then",
        ]:
            self.assertIn("\n" + line + "\n", lc)
        l4l = (REPLAY / "lean4lean.patch").read_text()
        for line in [
            "+  let s ← imports.state mod.imports",
            "-      tasks := tasks.push (m, ← IO.asTask (replayFromImports m verbose compare (fuel := fuel)))",
            "+    let imports ← QedModules.Imports.new",
            "+      match ← (replayShared imports m verbose compare (fuel := fuel)).toBaseIO with",
        ]:
            self.assertIn("\n" + line + "\n", l4l)
        self.assertNotIn("\n+  let (_, s) ← (importModulesCore", l4l)

    def test_both_programs_replay_what_the_check_of_names_leaves(self):
        # stubbi/qed#176: Lean's replay skips a theorem whose statement the imports have, unchecked.
        lc = (REPLAY / "leanchecker.patch").read_text()
        for line in [
            "+  let last := parts[parts.size-1].1",
            "+  let newConstants ← match QedModules.toReplay env.toKernelEnv last.constNames last.constants with",
            "+    | .ok cs => pure cs",
            "+    | .error n =>",
            "+      throw <| IO.userError s!\"while replaying declaration '{n}':\\n{QedModules.alreadyDeclared n}\"",
            "+  discard <| env.replay newConstants",
        ]:
            self.assertIn("\n" + line + "\n", lc)
        l4l = (REPLAY / "lean4lean.patch").read_text()
        for line in [
            "+  let newConstants ← match QedModules.toReplay env mod.constNames mod.constants with",
            "+    | .ok cs => pure cs",
            "+    | .error n => throw <| IO.userError s!\"at {n}: {QedModules.alreadyDeclared n}\"",
            "+  return (← replay { newConstants, verbose, compare, fuel } env).1",
        ]:
            self.assertIn("\n" + line + "\n", l4l)
        # No other table of a module's constants reaches either replay.
        for patch in (lc, l4l):
            for line in patch.splitlines():
                if "newConstants := newConstants.insert" in line:
                    self.assertTrue(line.startswith("-"), line)

    def test_only_the_same_theorem_may_have_a_name_of_the_imports(self):
        text = (REPLAY / "QedModules.lean").read_text()
        same = text[text.index("def sameTheorem") :]
        same = same[: same.index("\n\n")]
        # Only a theorem over a theorem, every field compared: no other arm, such as a theorem over
        # an axiom, which Lean's import would let the theorem replace.
        self.assertEqual(
            same,
            "def sameTheorem : ConstantInfo → ConstantInfo → Bool\n"
            "  | .thmInfo t, .thmInfo p =>\n"
            "    t.name == p.name && t.levelParams == p.levelParams && t.type.equal p.type &&\n"
            "      t.value.equal p.value && t.all == p.all\n"
            "  | _, _ => false",
        )
        replay = text[text.index("def toReplay") :]
        replay = replay[: replay.index("\n\n")]
        for line in [
            "  for n in names, ci in constants do",
            "    match env.find? n with",
            "    | none => replayed := replayed.insert n ci",
            "    | some prev => unless sameTheorem ci prev do throw n",
        ]:
            self.assertIn(line + "\n", replay)
        # The library replay reads a line that starts with `(kernel) ` as a verdict (ADR 0048).
        self.assertIn('  s!"(kernel) constant has already been declared \'{n}\'"\n', text)

    def test_the_comparison_forges_each_redeclaration(self):
        text = SCRIPT.read_text()
        for line in [
            "forge import QedDupT QedT2",
            "forge value QedDupT QedTwice.same False",
            "forge import QedDupS QedS0",
            "forge import QedDupI QedT2",
            "forge import QedDupA QedA0",
        ]:
            self.assertIn("\n" + line + "\n", text)
        for module in ("run/QedS0", "run/QedDupT", "run/QedDupS", "run/QedDupI", "run/QedA0", "run/QedDupA"):
            self.assertIn(module, text)
        sorry = (REPLAY / "fixtures/QedS0.lean").read_text()
        self.assertIn("theorem QedSorry.t : True := sorry", sorry)
        for name in ("QedDupT", "QedDupI"):
            self.assertIn("theorem QedTwice.same : True := trivial", (REPLAY / f"fixtures/{name}.lean").read_text())
        self.assertIn("theorem QedSorry.t : True := trivial", (REPLAY / "fixtures/QedDupS.lean").read_text())
        self.assertIn("\naxiom QedAx.t : True\n", (REPLAY / "fixtures/QedA0.lean").read_text())
        self.assertIn("\ntheorem QedAx.t : True := trivial\n", (REPLAY / "fixtures/QedDupA.lean").read_text())


if __name__ == "__main__":
    unittest.main()
