#!/usr/bin/env python3
"""Native tests of the exact pinned verifier view-report executable and build path."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[3]
PIN = "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
LEAN_ROOT = os.environ.get("QED_RESEARCH_LEAN_ROOT")
SCHEMA = "qed.module-import-observation/v2"


@unittest.skipUnless(LEAN_ROOT, "provide the pinned native Lean with QED_RESEARCH_LEAN_ROOT")
class ViewReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix="qed-view-report-test-")
        cls.addClassCleanup(cls.temp.cleanup)
        cls.work = Path(cls.temp.name).resolve()
        cls.lean_root = Path(LEAN_ROOT).resolve(strict=True)
        cls.toolchain = cls.lean_root / "lib/lean"
        cls.lean = cls.lean_root / "bin/lean"
        home = cls.work / "home"
        home.mkdir()
        cls.env = {
            "PATH": f"{cls.lean_root}/bin:/usr/bin:/bin",
            "HOME": str(home),
            "LC_ALL": "C",
            "LEAN_SYSROOT": str(cls.lean_root),
        }
        commit = subprocess.check_output(
            [str(cls.lean), "--githash"], env=cls.env, text=True, timeout=10,
        ).strip()
        if commit != PIN:
            raise RuntimeError("test requires the exact pinned native Lean")
        # Exercise the same executable build script the verify image will use.
        out = cls.work / "build"
        subprocess.run(
            ["sh", str(REPO / "deploy/lean/build-view-report.sh"), str(out)],
            cwd=cls.work, env=cls.env, check=True, timeout=240, capture_output=True,
        )
        cls.report = out / "bin/qed-view-report"
        cls.a = cls.work / "base"
        cls.b = cls.work / "solution"
        cls.root = cls.work / "root"
        for d in (cls.a, cls.b, cls.root):
            d.mkdir()
        (cls.a / "A.lean").write_text(
            "import Init\nprivate theorem hidden : True := trivial\ntheorem a : True := hidden\n",
        )
        (cls.b / "B.lean").write_text("import A\nimport A\ntheorem b : True := a\n")
        cls.compile_module(cls.a, "A", [cls.toolchain])
        cls.compile_module(cls.b, "B", [cls.toolchain, cls.a])
        # The actual unchanged module checker writes the fresh synthetic root.
        subprocess.run(
            [str(cls.lean), "--run", str(REPO / "deploy/lean/qed-export/QedModcheck.lean"),
             "--root", str(cls.root / "QedRoot.olean"), "A", "B"],
            cwd=cls.work, env=cls.lean_env([cls.toolchain, cls.a, cls.b]),
            check=True, capture_output=True, timeout=60,
        )
        cls.roots = [cls.toolchain, cls.a, cls.b, cls.root]

    @classmethod
    def lean_env(cls, roots):
        return dict(cls.env, LEAN_PATH=":".join(map(str, roots)), LEAN_ABORT_ON_PANIC="1")

    @classmethod
    def compile_module(cls, root, name, roots):
        subprocess.run(
            [str(cls.lean), "-o", f"{name}.olean", f"{name}.lean"], cwd=root,
            env=cls.lean_env(roots), check=True, timeout=60, capture_output=True,
        )

    def invoke(self, mode, target, roots=None, env=None):
        roots = self.roots if roots is None else roots
        args = [str(self.report), mode, target]
        for root in roots:
            args += ["--root", str(root)]
        return subprocess.run(
            args, cwd=self.work, env=self.lean_env(roots) if env is None else env,
            capture_output=True, timeout=60,
        )

    def measured(self, mode, target):
        result = self.invoke(mode, target)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        return json.loads(result.stdout)

    def check_regions(self, report):
        self.assertEqual(report["schema"], SCHEMA)
        self.assertIs(report["ordinary_names_disjoint"], True)
        self.assertIs(report["ordinary_selected_constants_match"], True)
        self.assertEqual(report["lean_githash"], PIN)
        self.assertEqual(report["roots"], list(map(str, self.roots)))
        self.assertEqual(report["toolchain_root_index"], 0)
        # Lean's normal initializer appends its built-in root after LEAN_PATH.
        self.assertEqual(report["effective_search_order"], [0, 1, 2, 3, 0])
        self.assertEqual(report["global_level"], "private")
        self.assertEqual(report["import_state"], "isolated-core")
        self.assertEqual(report["finalizer"], "Lean.Environment.finalizeImport")
        self.assertFalse(report["load_ir_sig"])
        self.assertEqual(report["trust_level"], 0)
        groups = (
            [r for m in report["modules"] for r in m["oleans"]]
            + [r for m in report["modules"] for r in m["ir_parts"]]
        )
        self.assertEqual(groups, report["finalized_regions"])
        self.assertEqual(len(groups), len({(r["root_index"], r["path"]) for r in groups}))
        self.assertEqual(len(report["modules"]), len({m["module"] for m in report["modules"]}))
        for region in groups + report["target_loaded_oleans"]:
            relative = Path(region["path"])
            self.assertFalse(relative.is_absolute())
            file = self.roots[region["root_index"]] / relative
            self.assertEqual(file.stat().st_size, region["bytes"])
            with file.open("rb") as f:
                # Exact bytes are for trusted-side independent hashing, not claimed by this reader.
                self.assertEqual(len(hashlib.file_digest(f, "sha256").hexdigest()), 64)
            self.assertIn(region["part"], ("olean", "olean.server", "olean.private", "ir.sig", "ir"))

    def test_fresh_root_reports_real_order_and_ordinary_run_parts(self):
        report = self.measured("--fresh", "QedRoot")
        self.check_regions(report)
        self.assertEqual(report["mode"], "fresh")
        self.assertFalse(report["finalized_is_module"])
        self.assertEqual(report["target_loaded_oleans"], [])
        self.assertIsNone(report["target_replay_part_index"])
        self.assertEqual([i["module"] for i in report["direct_imports"]], ["QedRoot"])
        by_name = {m["module"]: m for m in report["modules"]}
        self.assertEqual([i["module"] for i in by_name["QedRoot"]["declared_imports"]], ["A", "B"])
        for name in ("A", "B", "QedRoot"):
            m = by_name[name]
            self.assertFalse(m["data_is_module"])
            self.assertEqual(len(m["oleans"]), 1)
            self.assertEqual(m["ir_parts"], [])
            self.assertEqual(m["main_data_candidates"], [0])
            self.assertEqual(m["ir_data_candidates"], [0])
        self.assertIn("a", by_name["A"]["run_declared_names"])
        self.assertIn("_private.A.0.hidden", by_name["A"]["run_declared_names"])
        self.assertIn("b", by_name["B"]["run_declared_names"])
        self.assertEqual(by_name["QedRoot"]["run_declared_names"], [])
        self.assertIsNone(by_name["Init"]["run_declared_names"])
        self.assertIsNone(report["target_run_declared_names"])

    def test_actual_per_module_imports_preserve_order_and_toolchain_ambiguity(self):
        report = self.measured("--module", "B")
        self.check_regions(report)
        self.assertEqual(report["mode"], "module")
        self.assertTrue(report["finalized_is_module"])
        self.assertEqual(report["target_replay_part_index"], 0)
        self.assertEqual(report["target_loaded_oleans"][0]["path"], "B.olean")
        imports = report["direct_imports"]
        self.assertEqual([i["module"] for i in imports[:4]], ["Init", "Init", "A", "A"])
        self.assertFalse(imports[0]["is_meta"])
        self.assertTrue(imports[1]["is_meta"])
        self.assertEqual(imports[2], imports[3])
        by_name = {m["module"]: m for m in report["modules"]}
        self.assertNotIn("B", by_name)
        self.assertEqual(by_name["A"]["main_data_candidates"], [0])
        self.assertIn("a", by_name["A"]["run_declared_names"])
        self.assertIn("_private.A.0.hidden", by_name["A"]["run_declared_names"])
        self.assertIn("b", report["target_run_declared_names"])
        self.assertIsNone(by_name["Init"]["run_declared_names"])
        self.assertEqual(by_name["Init"]["main_data_candidates"], [0, 1, 2])
        self.assertTrue(report["ambiguous_loaded_data_choices"])

    def test_repeat_is_same_and_exact_hash_handoff_binds_all_actual_parts(self):
        one = self.measured("--module", "B")
        two = self.measured("--module", "B")
        self.assertEqual(one, two)
        measured = {}
        for row in one["finalized_regions"] + one["target_loaded_oleans"]:
            file = self.roots[row["root_index"]] / row["path"]
            blob = file.read_bytes()
            self.assertEqual(len(blob), row["bytes"])
            measured[(row["root_index"], row["path"])] = hashlib.sha256(blob).hexdigest()
        self.assertEqual(measured[(1, "A.olean")], hashlib.sha256((self.a / "A.olean").read_bytes()).hexdigest())
        self.assertEqual(measured[(2, "B.olean")], hashlib.sha256((self.b / "B.olean").read_bytes()).hexdigest())
        self.assertEqual(len(measured), len(one["finalized_regions"]) + 1)

    def test_refuses_ordinary_prefix_target_that_would_expand_in_checker(self):
        # A benign nested source module gives the kernel more than one replay
        # target when asked for B. This is outside the one-target pilot.
        nested = self.b / "B"
        nested.mkdir()
        try:
            (nested / "Other.lean").write_text("theorem another : True := trivial\n")
            self.compile_module(nested, "Other", [self.toolchain])
            result = self.invoke("--module", "B")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, b"")
        finally:
            for file in nested.iterdir():
                file.unlink()
            nested.rmdir()

    def test_refuses_ordinary_pair_with_two_equal_declared_names(self):
        # A benign pair can independently declare the same true theorem.
        # The held selected-inventory profile cannot assign that name to
        # both ordinary modules in a single fresh view.
        left = self.work / "equal-left"
        right = self.work / "equal-right"
        root = self.work / "equal-root"
        for d in (left, right, root):
            d.mkdir()
        text = "theorem common_name : True := trivial\n"
        (left / "Left.lean").write_text(text)
        (right / "Right.lean").write_text(text)
        self.compile_module(left, "Left", [self.toolchain])
        self.compile_module(right, "Right", [self.toolchain])
        subprocess.run(
            [str(self.lean), "--run", str(REPO / "deploy/lean/qed-export/QedModcheck.lean"),
             "--root", str(root / "QedRoot.olean"), "Left", "Right"],
            cwd=self.work, env=self.lean_env([self.toolchain, left, right]),
            check=True, capture_output=True, timeout=60,
        )
        result = self.invoke("--fresh", "QedRoot", [self.toolchain, left, right, root])
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertIn("ordinary declaration", result.stderr.decode(errors="replace"))

    def test_refuses_unexpected_environment_roots_without_partial_output(self):
        cases = [
            ("--module", "B", self.roots, self.lean_env(self.roots[:-1])),
            ("--module", "B", [*self.roots, self.a], None),
            ("--fresh", "B", self.roots, None),
            ("--module", "Missing", self.roots, None),
            ("--module", "Init", self.roots, None),
        ]
        for mode, target, roots, env in cases:
            with self.subTest(mode=mode, target=target, roots=roots):
                result = self.invoke(mode, target, roots, env)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")


if __name__ == "__main__":
    unittest.main(verbosity=2)
