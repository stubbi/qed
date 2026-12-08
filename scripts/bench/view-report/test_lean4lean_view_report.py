#!/usr/bin/env python3
"""Native actual Lean4Lean observer tests for the independent source pin."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import unittest

import test_view_report as lean_tests

LEAN4LEAN = os.environ.get("QED_RESEARCH_LEAN4LEAN_SOURCE")
PIN = "61ff34ddcc852e9cec61a73f3e688b6b2011b78e"


@unittest.skipUnless(lean_tests.LEAN_ROOT and LEAN4LEAN, "provide pinned Lean and Lean4Lean")
class Lean4leanViewReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Reuse the exact ordinary fixture and existing Lean report build.
        cls.fixture = lean_tests.ViewReportTests("test_fresh_root_reports_real_order_and_ordinary_run_parts")
        cls.fixture.setUpClass()
        cls.addClassCleanup(cls.fixture.doClassCleanups)
        source = cls.fixture.work / "lean4lean"
        shutil.copytree(Path(LEAN4LEAN).resolve(strict=True), source, symlinks=True)
        subprocess.run(
            ["sh", str(lean_tests.REPO / "deploy/lean/build-lean4lean-view-report.sh"), str(source)],
            cwd=cls.fixture.work, env=cls.fixture.env, check=True, timeout=300, capture_output=True,
        )
        cls.binary = source / "bin/qed-lean4lean-view-report"

    def measure(self, mode, target):
        roots = self.fixture.roots
        cmd = [str(self.binary), mode, target]
        for root in roots:
            cmd += ["--root", str(root)]
        run = subprocess.run(
            cmd, cwd=self.fixture.work, env=self.fixture.lean_env(roots),
            capture_output=True, timeout=60,
        )
        self.assertEqual(run.returncode, 0, run.stderr.decode(errors="replace"))
        report = json.loads(run.stdout)
        self.assertEqual(report["schema"], "qed.lean4lean-module-import-observation/v2")
        self.assertEqual(report["lean4lean_commit"], PIN)
        self.assertIs(report["ordinary_names_disjoint"], True)
        self.assertIs(report["ordinary_selected_constants_match"], True)
        return report

    def test_fresh_actual_import_path_matches_lean_observation(self):
        lean = self.fixture.measured("--fresh", "QedRoot")
        l4l = self.measure("--fresh", "QedRoot")
        self.assertEqual(l4l["finalizer"], "Lean.Environment.finalizeImport")
        self.assertFalse(l4l["finalized_is_module"])
        self.assertIsNone(l4l["finalized_main_module"])
        for key, value in lean.items():
            if key != "schema":
                self.assertEqual(l4l[key], value, key)

    def test_actual_module_finalizer_has_only_olean_regions_and_no_ir_server_selection(self):
        lean = self.fixture.measured("--module", "B")
        l4l = self.measure("--module", "B")
        self.assertEqual(l4l["finalizer"], "Lean.Kernel.Environment.finalizeImport")
        self.assertFalse(l4l["finalized_is_module"])
        self.assertEqual(l4l["finalized_main_module"], "B")
        self.assertEqual(l4l["direct_imports"], lean["direct_imports"])
        self.assertEqual(l4l["target_loaded_oleans"], lean["target_loaded_oleans"])
        self.assertEqual(l4l["target_run_declared_names"], lean["target_run_declared_names"])
        self.assertEqual(l4l["finalized_regions"], [r for m in l4l["modules"] for r in m["oleans"]])
        self.assertGreater(len(lean["finalized_regions"]), len(l4l["finalized_regions"]))
        self.assertEqual(len(l4l["modules"]), len(lean["modules"]))
        for m, old in zip(l4l["modules"], lean["modules"]):
            self.assertIsNone(m["ir_data_candidates"])
            self.assertIsNone(m["server_data_candidates"])
            for key, value in old.items():
                if key not in ("ir_data_candidates", "server_data_candidates"):
                    self.assertEqual(m[key], value, (m["module"], key))
        self.assertTrue(l4l["ambiguous_loaded_data_choices"])
        self.assertEqual(
            next(m for m in l4l["modules"] if m["module"] == "Init")["main_data_candidates"],
            [0, 1, 2],
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
