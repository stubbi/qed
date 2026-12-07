"""A missing dispatch grant must fail before expensive image publication."""
import unittest
import yaml
from support import ROOT


class DispatchPreflight(unittest.TestCase):
    def test_preflight_blocks_publication_and_reads_no_repository_code(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/images.yaml").read_text())
        jobs = workflow["jobs"]
        preflight = jobs["preflight"]
        self.assertEqual(preflight["needs"], "gate")
        self.assertEqual(preflight["if"], "github.ref == 'refs/heads/main' && needs.gate.outputs.publish == 'true'")
        self.assertEqual(preflight["environment"], "production")
        self.assertEqual(preflight["permissions"], {})
        self.assertEqual(len(preflight["steps"]), 1)
        step = preflight["steps"][0]
        self.assertTrue(step["uses"].startswith("actions/create-github-app-token@"))
        self.assertEqual(step["with"], {
            "app-id": "${{ vars.DISPATCH_APP_ID }}",
            "private-key": "${{ secrets.DISPATCH_APP_PRIVATE_KEY }}",
            "owner": "stubbi", "repositories": "cloud", "permission-actions": "write",
        })
        for name in workflow["env"]["IMAGES"].split():
            publish = jobs[f"publish-{name}"]
            self.assertEqual(publish["needs"], ["gate", "preflight", "release"])
            self.assertTrue(publish["if"].startswith("needs.gate.outputs.publish == 'true' && "), name)
        self.assertNotIn("continue-on-error", preflight)
        self.assertNotIn("continue-on-error", step)
