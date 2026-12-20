"""The image build builds the export inputs of the counted kernels lean-4.33.1 and lean4lean-4.33.1
(ADR 0056, decision 5), gives them every case of deploy/lean/export-input/export-verdicts.sh
(test_export_verdicts.py) and the mutants of differential.sh, and puts them in the verify image, and
each export input keeps the guards of rules 1, 3 and 4 that those cases exercise.
"""

import unittest

from support import ROOT

HERE = ROOT / "deploy/lean/export-input"
LEANCHECKER = HERE / "leanchecker"
LEAN4LEAN = HERE / "lean4lean"


class TheImageBuildRunsIt(unittest.TestCase):
    def test_the_build_checks_what_it_built(self):
        build = (HERE / "build.sh").read_text()
        self.assertIn("\nset -eu\n", build)
        self.assertIn(
            '    sh "$here/export-verdicts.sh" "$out/bin/qed-canonical-dump" "$out/bin/qed-leanchecker-export"\n',
            build,
        )
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertIn(
            'RUN PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/export-input/build.sh leanchecker '
            "/opt/qed-export-input/v4.33.1 && \\\n",
            dockerfile,
        )
        self.assertIn(
            "COPY --from=lean /opt/qed-export-input/v4.33.1/bin/qed-leanchecker-export "
            "/opt/qed-export/v4.33.1/bin/qed-leanchecker-export\n",
            dockerfile,
        )
        smoke = (ROOT / "scripts/smoke-image.sh").read_text()
        self.assertIn("test -x /opt/qed-export/v4.33.1/bin/qed-leanchecker-export\n", smoke)

    def test_the_build_checks_the_second_against_the_first(self):
        build = (HERE / "build.sh").read_text()
        self.assertIn(
            '    sh "$here/export-verdicts.sh" "$other/bin/qed-canonical-dump" "$other/bin/qed-leanchecker-export" \\\n'
            '      "$out/bin/qed-lean4lean-export"\n',
            build,
        )
        self.assertIn(
            '    sh "$here/differential.sh" "$other/bin/qed-canonical-dump" "$other/bin/qed-leanchecker-export" \\\n'
            '      "$out/bin/qed-lean4lean-export"\n',
            build,
        )
        differential = (HERE / "differential.sh").read_text()
        self.assertIn("\nset -eu\n", differential)
        self.assertIn('    cmp -s "$tmp/base.input" "$tmp/rewritten" || fail', differential)
        self.assertIn('      [ -z "$first" ] || [ "$first" = "$same" ] ||\n', differential)
        self.assertIn('        [ -z "$verdict" ] || [ "$verdict" = "$v" ] ||\n', differential)
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertIn(
            '    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/export-input/build.sh lean4lean '
            "/opt/lean4lean/v4.33.1 /opt/qed-export-input/v4.33.1\n",
            dockerfile,
        )
        self.assertIn(
            "COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean-export "
            "/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export\n",
            dockerfile,
        )
        smoke = (ROOT / "scripts/smoke-image.sh").read_text()
        self.assertIn("test -x /opt/lean4lean/v4.33.1/bin/qed-lean4lean-export\n", smoke)

    def test_the_image_checks_the_readers_writer_against_the_module_and_the_kernels(self):
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertIn(
            'RUN PATH="/opt/lean/v4.33.1/bin:/opt/qed-export/v4.33.1/bin:$PATH" sh /src/deploy/lean/export-input/reader-parity.sh \\\n',
            dockerfile,
        )
        # In the stage that has qed-verify and the Lean builds both.
        stage = dockerfile[dockerfile.index("FROM lean AS environments") :]
        stage = stage[: stage.index("\nFROM ")]
        self.assertIn("reader-parity.sh", stage)
        parity = (HERE / "reader-parity.sh").read_text()
        self.assertIn("\nset -eu\n", parity)
        for text in [
            '  cmp -s "$tmp/$m.dumped" "$tmp/$m.canonical" ||\n',
            '  cmp -s "$tmp/$m.split.input" "$tmp/$m.entries.input" ||\n',
            '      out=$(LEAN_PATH=$tmp/run "$kernel" < "$tmp/$m.$input.input" 2>&1) ||\n',
            '      cmp -s "$tmp/$m.$input.input" "$tmp/rewritten" || fail',
            'for case in "QedForms Init" "QedIndB Init" "QedTree Init" "QedC6 QedC5"; do\n',
        ]:
            with self.subTest(text):
                self.assertIn(text, parity)

    def test_the_readers_share_no_code(self):
        form = (LEAN4LEAN / "QedLean4leanForm.lean").read_text()
        export = (LEAN4LEAN / "QedLean4leanExport.lean").read_text()
        for text in (form, export):
            self.assertNotIn("QedLeancheckerForm", text)
            self.assertNotIn("Lean.Data.Json", text)
            self.assertNotIn("import Lean.Json", text)
        theirs = (LEANCHECKER / "QedLeancheckerForm.lean").read_text()
        self.assertNotIn("QedLean4leanForm", theirs)

    def test_the_export_input_keeps_its_guards(self):
        export = (LEANCHECKER / "QedLeancheckerExport.lean").read_text()
        form = (LEANCHECKER / "QedLeancheckerForm.lean").read_text()
        for what, text, source in [
            ("rule 4: a name the environment holds", "      if (env.find? ci.name).isSome then\n", export),
            ("a copy only where the theorem is the same", "        if sameCopy d.constants[0]! prev then\n", export),
            ("the submission through the kernel", "    env ← replayed env (keep.foldl (fun acc d => acc ++ d.constants) #[])\n", export),
            ("an entry's block through the kernel", "      | .block .. => env ← replayed env d.constants\n", export),
            ("exactly the units' constants", "    unless declared.contains n do\n", export),
            ("no constant missing", "  unless gained.size == declared.size do\n", export),
            ("an entry uses only what the environment holds", "      usesOnlyHeld env k d\n", export),
            ("a fault after ready is no rejection", "could not load the input's imports: {e}\"; return exitFault", export),
            ("a closure holds Init.Prelude", "  unless (moduleNames s).contains `Init.Prelude do\n", export),
            ("a code Lean never exits with for a rejection", "def exitRejected : UInt32 := 40\n", export),
            ("entries before the submission", '    if kind == "entries" && parts.any (·.kind == "submission") then\n', form),
            ("rule 1", "  unless written == p.lines do\n", export),
            ("a pool's closure", "      unless sameModules closure (moduleNames s) do\n", export),
            ("rule 3 needs the whole block", "      ofExcept \"inductive block\" (checkBlock ts cs rs)\n", form),
            ("no unsafe definition", '      unless (← strField o "safety") == "safe" do\n', form),
            ("no mdata", '  if (j.getObjVal? "mdata").isOk then throw', form),
            ("the meta line", "  unless lines[0]? == some metaLine do\n", form),
        ]:
            with self.subTest(what):
                self.assertIn(text, source)

    def test_the_second_export_input_keeps_its_guards(self):
        export = (LEAN4LEAN / "QedLean4leanExport.lean").read_text()
        form = (LEAN4LEAN / "QedLean4leanForm.lean").read_text()
        for what, text, source in [
            ("rule 4: a name the environment holds", "      if (env.find? ci.name).isSome then\n", export),
            ("a copy only where the theorem is the same", "        if sameAsHeld it.constants[0]! prev then\n", export),
            ("the submission through the kernel", "    env ← toKernel fuel env (toAdd.foldl (fun acc it => acc ++ it.constants) #[])\n", export),
            ("an entry's block through the kernel", "      | .block .. => env ← toKernel fuel env it.constants\n", export),
            ("exactly the units' constants", "    unless names.contains n do\n", export),
            ("no constant missing", "  unless after.size == names.size do\n", export),
            ("an entry uses only what the environment holds", "      refsHeld env k it\n", export),
            ("a fault after ready is no rejection", 'could not load the imports: {e}"; return faultExit', export),
            ("a closure holds Init.Prelude", "  unless (moduleNames s).contains `Init.Prelude do\n", export),
            ("a code Lean never exits with for a rejection", "def rejectedExit : UInt32 := 40\n", export),
            ("entries before the submission", '    if kind == "entries" && units.any (·.kind == "submission") then\n', form),
            ("rule 1", "  unless written == u.lines do\n", export),
            ("a pool's closure", "      unless sameSet closure (moduleNames s) do\n", export),
            ("rule 3 needs the whole block", '      lift "an inductive block" (wellFormedBlock ts cs rs)\n', form),
            ("no unsafe definition", '      unless (← lift "safety" o[4]!.text) == "safe" do\n', form),
            ("no mdata", '    | .mdata .. => throw "metadata, which the canonical form leaves out"\n', form),
            ("the meta line", "  unless lines.size > 0 && lines[0]! == metaLine do\n", form),
            ("keys in byte order", "    unless prev < k do throw", form),
        ]:
            with self.subTest(what):
                self.assertIn(text, source)


if __name__ == "__main__":
    unittest.main()
