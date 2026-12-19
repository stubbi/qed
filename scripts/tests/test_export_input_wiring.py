"""The image build builds the export input of the counted kernel lean-4.33.1 (ADR 0056, decision 5),
gives it every case of deploy/lean/export-input/export-verdicts.sh (test_export_verdicts.py) and
puts it in the verify image, and the export input keeps the guards of rules 1, 3 and 4 that those
cases exercise.
"""

import unittest

from support import ROOT

HERE = ROOT / "deploy/lean/export-input"
LEANCHECKER = HERE / "leanchecker"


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
            "/opt/qed-export-input/v4.33.1\n",
            dockerfile,
        )
        self.assertIn(
            "COPY --from=lean /opt/qed-export-input/v4.33.1/bin/qed-leanchecker-export "
            "/opt/qed-export/v4.33.1/bin/qed-leanchecker-export\n",
            dockerfile,
        )
        smoke = (ROOT / "scripts/smoke-image.sh").read_text()
        self.assertIn("test -x /opt/qed-export/v4.33.1/bin/qed-leanchecker-export\n", smoke)

    def test_the_export_input_keeps_its_guards(self):
        export = (LEANCHECKER / "QedLeancheckerExport.lean").read_text()
        form = (LEANCHECKER / "QedLeancheckerForm.lean").read_text()
        for what, text, source in [
            ("rule 4: a name the environment holds", "      if (env.find? ci.name).isSome then\n", export),
            ("a copy only where the theorem is the same", "        if sameCopy d.constants[0]! prev then\n", export),
            ("the submission through the kernel", "    env ← replayed env (keep.foldl (fun acc d => acc ++ d.constants) #[])\n", export),
            ("an entry's block through the kernel", "      | .block .. => env ← replayed env d.constants\n", export),
            ("exactly the unit's constants", "    unless want.contains n do\n", export),
            ("no constant missing", "  unless after.size == want.size do\n", export),
            ("rule 1", "  unless written == p.lines do\n", export),
            ("a pool's closure", "      unless sameModules closure (moduleNames s) do\n", export),
            ("rule 3 needs the whole block", "      ofExcept \"inductive block\" (checkBlock ts cs rs)\n", form),
            ("no unsafe definition", '      unless (← strField o "safety") == "safe" do\n', form),
            ("no mdata", '  if (j.getObjVal? "mdata").isOk then throw', form),
            ("the meta line", "  unless lines[0]? == some metaLine do\n", form),
        ]:
            with self.subTest(what):
                self.assertIn(text, source)


if __name__ == "__main__":
    unittest.main()
