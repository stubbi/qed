"""Keep the two native export inventories paired with the raw evidence."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]


class ExportInventoryTests(unittest.TestCase):
    def test_both_pinned_exporters_keep_unchecked_inventory_in_raw_export(self):
        template = (ROOT / "deploy/lean/qed-export/QedExport.lean.in").read_text()
        self.assertIn('initState env (if describeOut.isSome then ["--export-unsafe"] else [])',
                      template)
        build = (ROOT / "deploy/lean/build.sh").read_text()
        self.assertEqual(build.count('"$here/qed-export/QedExport.lean.in" > QedExport.lean'), 2)

    def test_real_project_smoke_proves_checked_listing_and_excludes_unchecked_inventory(self):
        fixture = (ROOT / "crates/qed-verify/tests/fixtures/projects"
                   / "a_projects_comparison_records_each_name/Main.lean").read_text()
        self.assertIn("unsafe def Cmp.runtimeOnly : Nat := 7", fixture)
        self.assertIn("inductive Cmp.InventoryChoice where", fixture)
        smoke = (ROOT / "scripts/smoke-image.sh").read_text()
        self.assertIn("project v4.36.0-core accepted", smoke)
        self.assertIn("project v4.33.1-core accepted", smoke)
        for name in ("Cmp.runtimeOnly", "Cmp.InventoryChoice.ctorIdx._impl"):
            self.assertIn(f'if grep -Fq "\\"name\\": \\"{name}\\"" /tmp/a.declarations.json; then exit 1; fi',
                          smoke)
        self.assertIn('grep -Fq "\\"name\\": \\"Cmp.extra\\"" /tmp/a.declarations.json || exit 1',
                      smoke)


if __name__ == "__main__":
    unittest.main()
