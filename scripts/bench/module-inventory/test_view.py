"""Native ordinary effective-import view measurements, not kernel replay tests."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

HERE = Path(__file__).resolve().parent
MODULES = [
    "Inventory", "Inventory.Internal", "Inventory.MetaSupport", "Inventory.OrdinaryMeta",
    "Inventory.Plain", "Inventory.Split", "Inventory.Visible",
]
TARGETS = ["Inventory.Split", "Inventory.OrdinaryMeta"]


def canonical(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")


def file_sha(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


class EffectiveViewTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        root = os.environ.get("QED_RESEARCH_LEAN_ROOT")
        if not root:
            raise unittest.SkipTest("set QED_RESEARCH_LEAN_ROOT to local Lean 4.33.1")
        cls.lean_root = Path(root).resolve(strict=True)
        cls.temp = tempfile.TemporaryDirectory(prefix="qed-native-view-tests-")
        cls.addClassCleanup(cls.temp.cleanup)
        home = Path(cls.temp.name) / "home"
        home.mkdir()
        env = {"PATH": f"{cls.lean_root}/bin:/usr/bin:/bin", "HOME": str(home), "LC_ALL": "C"}
        cls.reports = {}
        cls.libs = {}
        for profile in ("default", "deferred"):
            fixture = Path(cls.temp.name) / profile
            shutil.copytree(HERE / "fixture", fixture)
            # A repeated ordinary public import, and a sibling that reaches the same
            # MetaSupport module non-meta. The shared import order is Split then sibling.
            p = fixture / "Inventory/Split.lean"
            declaration = "public import Inventory.Visible\n"
            p.write_text(p.read_text().replace(declaration, declaration + declaration, 1))
            (fixture / "Inventory/OrdinaryMeta.lean").write_text(
                "import Inventory.MetaSupport\n\ntheorem ordinary_meta_truth : True := True.intro\n"
            )
            p = fixture / "Inventory.lean"
            p.write_text(p.read_text() + "import Inventory.OrdinaryMeta\n")
            if profile == "deferred":
                p = fixture / "lakefile.toml"
                p.write_text(p.read_text() + "leanOptions = { compiler.postponeCompile = true }\n")
            subprocess.run(
                [str(cls.lean_root / "bin/lake"), "--no-cache", "build"],
                cwd=fixture, env=env, timeout=90, check=True, capture_output=True,
            )
            lib = fixture / ".lake/build/lib/lean"
            cls.libs[profile] = lib
            started = time.monotonic()
            result = subprocess.run(
                [sys.executable, "-B", str(HERE / "view.py"), "--lean-root", str(cls.lean_root),
                 "--lib-root", str(lib), "--root-module", "Inventory",
                 "--target", TARGETS[0], "--target", TARGETS[1], *MODULES],
                capture_output=True, timeout=250,
            )
            if result.returncode:
                raise RuntimeError(result.stderr.decode(errors="replace"))
            report = json.loads(result.stdout)
            cls.reports[profile] = report
            print(
                f"{profile}: {report['snapshot_region_files']} region files, "
                f"{report['snapshot_bytes']} bytes, {len(report['snapshot_root']['modules'])} root modules, "
                f"{time.monotonic() - started:.3f}s effective-view report",
                flush=True,
            )

    def find(self, profile, mode, target):
        return next(v for v in self.reports[profile]["views"] if (v["mode"], v["target"]) == (mode, target))

    def module(self, view, name):
        return next(m for m in view["modules"] if m["module"] == name)

    def test_snapshot_contains_all_exact_actual_region_files_and_hashes(self):
        for profile, report in self.reports.items():
            self.assertEqual(report["schema"], "qed.research.module-import-view/v1")
            self.assertEqual(report["scope"], "trusted-local-research")
            self.assertEqual(report["toolchain"]["lean_commit"], "819816b2e0a3bf405af45ae5c7af2491d8f5bee6")
            root = report["snapshot_root"]
            regions = root["finalized_regions"]
            self.assertEqual(report["snapshot_region_files"], len(regions))
            self.assertEqual(report["snapshot_bytes"], sum(r["bytes"] for r in regions))
            self.assertTrue(set(MODULES).issubset({m["module"] for m in root["modules"]}))
            for region in regions:
                source = {"fixture": self.libs[profile], "toolchain": self.lean_root / "lib/lean"}[region["origin"]]
                relative = Path(region["path"])
                self.assertFalse(relative.is_absolute())
                self.assertNotIn("..", relative.parts)
                actual = source / relative
                self.assertEqual(region["sha256"], file_sha(actual))
                self.assertEqual(region["bytes"], actual.stat().st_size)
                self.assertEqual(region["mode"], actual.stat().st_mode & 0o7777)
            catalog = {(r["origin"], r["path"]): r for r in regions}
            identity = hashlib.sha256(canonical(report["toolchain"])).hexdigest()
            for view in [root, *report["views"]]:
                self.assertEqual(view["research_reader_identity_sha256"], identity)
                raw = dict(view)
                checksum = raw.pop("research_view_sha256")
                self.assertEqual(checksum, hashlib.sha256(canonical(raw)).hexdigest())
                for r in view["finalized_regions"] + view["target_loaded_oleans"]:
                    self.assertEqual(r, catalog[(r["origin"], r["path"])])

    def test_repeated_declarations_remain_ordered_but_effective_modules_are_unique(self):
        for profile in self.reports:
            view = self.find(profile, "per-module", "Inventory.Split")
            direct = view["direct_imports"]
            self.assertEqual([i["module"] for i in direct[:4]], ["Init", "Init", "Inventory.Visible", "Inventory.Visible"])
            self.assertFalse(direct[0]["is_meta"])
            self.assertTrue(direct[1]["is_meta"])
            self.assertEqual(direct[2], direct[3])
            names = [m["module"] for m in view["modules"]]
            self.assertEqual(len(names), len(set(names)))
            self.assertEqual(names.count("Init"), 1)
            self.assertEqual(names.count("Inventory.Visible"), 1)
            self.assertNotIn("Inventory.Split", names)

    def test_actual_target_part_and_private_data_choices_are_recorded_not_inferred(self):
        for profile in self.reports:
            split = self.find(profile, "per-module", "Inventory.Split")
            plain = self.find(profile, "per-module", "Inventory.OrdinaryMeta")
            self.assertEqual([r["path"] for r in split["target_loaded_oleans"]], [
                "Inventory/Split.olean", "Inventory/Split.olean.server", "Inventory/Split.olean.private",
            ])
            self.assertEqual(split["target_replay_part_index"], 2)
            self.assertEqual(plain["target_replay_part_index"], 0)
            self.assertEqual(plain["target_loaded_oleans"][0]["path"], "Inventory/OrdinaryMeta.olean")
            for view in (split, plain):
                self.assertEqual(view["global_level"], "private")
                self.assertTrue(view["finalized_is_module"])
                self.assertFalse(view["load_ir_sig"])
                self.assertEqual(view["trust_level"], 0)
                meta = self.module(view, "Inventory.MetaSupport")
                self.assertTrue(meta["import_all"] and meta["has_data"])
                self.assertEqual(meta["main_data_candidates"], [2])
                self.assertEqual(meta["ir_data_candidates"], [4])
                self.assertTrue(meta["ir_parts"][1]["path"].endswith(".ir"))
                # Init is a genuine shared-root-pointer ambiguity. Do not arbitrarily
                # declare one selected physical path when the API produces all three.
                self.assertEqual(self.module(view, "Init")["main_data_candidates"], [0, 1, 2])
            for target in TARGETS:
                fresh = self.find(profile, "fresh", target)
                self.assertIn(target, [m["module"] for m in fresh["modules"]])
                self.assertFalse(fresh["finalized_is_module"])
                self.assertEqual(fresh["target_loaded_oleans"], [])
                self.assertIsNone(fresh["target_replay_part_index"])

    def test_shared_private_state_has_real_flag_difference_even_with_same_loaded_bytes(self):
        for report in self.reports.values():
            first, second = report["per_module_shared_observations"]
            for observation in (first, second):
                for k in ("ordered_modules_equal", "loaded_regions_equal", "target_parts_equal",
                          "data_choice_candidates_equal", "direct_imports_equal", "finalizer_settings_equal"):
                    self.assertTrue(observation[k], k)
            self.assertEqual(first["effective_flag_and_declaration_differences"], [])
            self.assertEqual(second["effective_flag_and_declaration_differences"], [{
                "module": "Inventory.MetaSupport",
                "fields": {"is_meta": [False, True], "needs_ir_trans": [False, True]},
            }])

    def test_discovery_root_must_cover_every_expected_fixture_part_without_fallback(self):
        result = subprocess.run(
            [sys.executable, "-B", str(HERE / "view.py"), "--lean-root", str(self.lean_root),
             "--lib-root", str(self.libs["default"]), "--root-module", "Inventory.Split",
             "--target", "Inventory.Split", *MODULES],
            capture_output=True, timeout=100,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"did not load the complete expected fixture part inventory", result.stderr)

    def test_ir_signature_bytes_differ_but_this_private_mode_uses_full_ir_in_both_profiles(self):
        default = self.module(self.find("default", "per-module", "Inventory.Split"), "Inventory.MetaSupport")
        deferred = self.module(self.find("deferred", "per-module", "Inventory.Split"), "Inventory.MetaSupport")
        self.assertEqual(default["ir_parts"][0]["bytes"], 176)
        self.assertGreater(deferred["ir_parts"][0]["bytes"], 176)
        self.assertNotEqual(default["ir_parts"][0]["sha256"], deferred["ir_parts"][0]["sha256"])
        self.assertEqual(default["ir_data_candidates"], [4])
        self.assertEqual(deferred["ir_data_candidates"], [4])


if __name__ == "__main__":
    unittest.main(verbosity=2)
