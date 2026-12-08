"""Native ordinary fixture tests for the held Lean 4.33.1 research inventory."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
MODULES = [
    "Inventory",
    "Inventory.Internal",
    "Inventory.MetaSupport",
    "Inventory.Plain",
    "Inventory.Split",
    "Inventory.Visible",
]
PARTS = ["olean", "olean.server", "olean.private", "ir.sig", "ir"]


class InventoryTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        root = os.environ.get("QED_RESEARCH_LEAN_ROOT")
        if not root:
            raise unittest.SkipTest("set QED_RESEARCH_LEAN_ROOT to the local Lean 4.33.1 distribution")
        cls.lean_root = Path(root).resolve(strict=True)
        cls.temp = tempfile.TemporaryDirectory(prefix="qed-inventory-native-")
        cls.addClassCleanup(cls.temp.cleanup)
        cls.root = Path(cls.temp.name)
        home = cls.root / "home"
        home.mkdir()
        env = {"PATH": f"{cls.lean_root}/bin:/usr/bin:/bin", "HOME": str(home), "LC_ALL": "C"}
        cls.libs = {}
        for profile in ("default", "deferred", "repeated"):
            fixture = cls.root / profile
            shutil.copytree(HERE / "fixture", fixture)
            if profile == "deferred":
                config = fixture / "lakefile.toml"
                config.write_text(config.read_text() + 'leanOptions = { compiler.postponeCompile = true }\n')
            if profile == "repeated":
                # An ordinary source edit, built afresh by Lean. Both modes retain this
                # repeated explicit import in their actual serialized headers.
                for file, declaration in (
                    ("Plain.lean", "import Inventory.Visible"),
                    ("Split.lean", "public import Inventory.Visible"),
                ):
                    path = fixture / "Inventory" / file
                    path.write_text(path.read_text().replace(
                        declaration + "\n", declaration + "\n" + declaration + "\n", 1
                    ))
            subprocess.run(
                [str(cls.lean_root / "bin/lake"), "--no-cache", "build"],
                cwd=fixture, env=env, timeout=90, check=True, capture_output=True,
            )
            cls.libs[profile] = fixture / ".lake/build/lib/lean"

    def inventory(self, lib, modules=MODULES):
        return subprocess.run(
            [
                sys.executable, "-B", str(HERE / "inventory.py"),
                "--lean-root", str(self.lean_root),
                "--lib-root", str(lib), *modules,
            ],
            capture_output=True, text=True, timeout=120,
        )

    def data(self, profile):
        result = self.inventory(self.libs[profile])
        self.assertEqual(result.returncode, 0, result.stderr)
        output = json.loads(result.stdout)
        self.assertEqual(output["schema"], "qed.research.module-inventory/v1")
        self.assertEqual(output["scope"], "trusted-local-research")
        self.assertEqual(output["toolchain"]["lean_commit"], "819816b2e0a3bf405af45ae5c7af2491d8f5bee6")
        self.assertEqual([m["module"] for m in output["modules"]], MODULES)
        return {m["module"]: m for m in output["modules"]}

    def assert_file_evidence(self, module, root):
        for part in module["parts"]:
            path = root / part["path"]
            data = path.read_bytes()
            self.assertEqual(part["sha256"], hashlib.sha256(data).hexdigest())
            self.assertEqual(part["bytes"], len(data))
            self.assertEqual(part["mode"], path.stat().st_mode & 0o777)
            sidecar = path.with_name(path.name + ".hash")
            self.assertEqual(part["lake_hash"], sidecar.read_text())
            self.assertEqual(part["lake_hash_sidecar"]["path"], str(sidecar.relative_to(root)))
            self.assertEqual(part["lake_hash_sidecar"]["value"], sidecar.read_text())
            self.assertEqual(part["lake_hash_sidecar"]["sha256"], hashlib.sha256(sidecar.read_bytes()).hexdigest())
            self.assertEqual(part["lake_hash_sidecar"]["bytes"], 16)

    def test_default_build_inventories_plain_and_split_parts_and_actual_import_flags(self):
        modules = self.data("default")
        for name, module in modules.items():
            self.assert_file_evidence(module, self.libs["default"])
            for part in module["parts"]:
                if part["header_status"] == "default_ir_sig_placeholder":
                    self.assertEqual(part["role"], "ir.sig")
                    self.assertFalse(part["is_module"])
                    self.assertEqual(part["imports"], [])
                else:
                    self.assertEqual(part["is_module"], module["is_module"])
                    self.assertEqual(part["imports"], module["imports"])
            if name in ("Inventory", "Inventory.Plain"):
                self.assertFalse(module["is_module"])
                self.assertEqual([p["role"] for p in module["parts"]], ["olean"])
            else:
                self.assertTrue(module["is_module"])
                self.assertEqual([p["role"] for p in module["parts"]], PARTS)
                statuses = {p["role"]: p["header_status"] for p in module["parts"]}
                self.assertEqual(statuses["ir.sig"], "default_ir_sig_placeholder")
                self.assertTrue(all(status == "matches_main" for role, status in statuses.items() if role != "ir.sig"))
        # Lean's implicit Init imports are distinct ordered declarations, not duplicate names
        # to collapse: one normal and one meta import.
        implicit = [
            {"module": "Init", "import_all": False, "is_exported": True, "is_meta": False},
            {"module": "Init", "import_all": False, "is_exported": True, "is_meta": True},
        ]
        self.assertEqual(modules["Inventory.Split"]["imports"][:2], implicit)
        self.assertEqual(modules["Inventory.Plain"]["imports"][:2], implicit)
        split = [i for i in modules["Inventory.Split"]["imports"] if i["module"].startswith("Inventory.")]
        self.assertEqual(split, [
            {"module": "Inventory.Visible", "import_all": False, "is_exported": True, "is_meta": False},
            {"module": "Inventory.Internal", "import_all": True, "is_exported": False, "is_meta": False},
            {"module": "Inventory.MetaSupport", "import_all": False, "is_exported": False, "is_meta": True},
        ])
        plain = [i["module"] for i in modules["Inventory.Plain"]["imports"] if i["module"].startswith("Inventory.")]
        self.assertEqual(plain, ["Inventory.Visible", "Inventory.Split"])

    def test_deferred_compiler_emits_populated_matching_ir_signature_parts(self):
        modules = self.data("deferred")
        for name, module in modules.items():
            self.assert_file_evidence(module, self.libs["deferred"])
            for part in module["parts"]:
                self.assertEqual(part["header_status"], "matches_main", name)
                self.assertEqual(part["is_module"], module["is_module"])
                self.assertEqual(part["imports"], module["imports"])

    def test_identical_repeated_explicit_imports_are_kept_in_both_header_modes(self):
        modules = self.data("repeated")
        ordinary = {"module": "Inventory.Visible", "import_all": False, "is_exported": True, "is_meta": False}
        for name in ("Inventory.Plain", "Inventory.Split"):
            self.assertEqual(modules[name]["imports"][2:4], [ordinary, ordinary])
            self.assertEqual(
                sum(i["module"] == "Inventory.Visible" for i in modules[name]["imports"]), 2,
            )

    def test_missing_ordinary_parts_fail_without_inventory(self):
        for missing in ("Inventory/Split.olean.private", "Inventory/Split.ir.sig", "Inventory/Plain.olean"):
            with self.subTest(missing=missing), tempfile.TemporaryDirectory(dir=self.root) as tmp:
                lib = Path(tmp) / "lib"
                shutil.copytree(self.libs["default"], lib)
                (lib / missing).unlink()
                result = self.inventory(lib)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")

    def test_missing_all_split_extras_do_not_turn_a_module_system_file_into_plain(self):
        with tempfile.TemporaryDirectory(dir=self.root) as tmp:
            lib = Path(tmp) / "lib"
            shutil.copytree(self.libs["default"], lib)
            for role in PARTS[1:]:
                part = lib / f"Inventory/Split.{role}"
                part.unlink()
                part.with_name(part.name + ".hash").unlink()
            result = self.inventory(lib)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertIn("module system flag disagrees", result.stderr)

    def test_missing_lake_sidecar_is_reported_without_inventing_cached_metadata(self):
        with tempfile.TemporaryDirectory(dir=self.root) as tmp:
            lib = Path(tmp) / "lib"
            shutil.copytree(self.libs["default"], lib)
            original = lib / "Inventory/Plain.olean.hash"
            expected = original.read_text()
            original.unlink()
            result = self.inventory(lib)
            self.assertEqual(result.returncode, 0, result.stderr)
            module = next(m for m in json.loads(result.stdout)["modules"] if m["module"] == "Inventory.Plain")
            part, = module["parts"]
            self.assertIsNone(part["lake_hash_sidecar"])
            self.assertEqual(part["lake_hash"], expected)

    def test_expected_module_set_must_match_without_duplicate_or_unlisted_modules(self):
        for modules in (
            MODULES[:-1], MODULES + ["Inventory.Absent"], MODULES + [MODULES[0]],
            [f"TooMany.M{i}" for i in range(25)],
        ):
            with self.subTest(modules=modules):
                result = self.inventory(self.libs["default"], modules)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main(verbosity=2)
