"""Choosing the run that the merge train and the release gate must check."""

import json
import unittest

from support import Scratch, workflow_run


class WorkflowRuns(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.head = "1" * 40
        # GitHub created CI runs 1164 and 1165 on the head of #380 in the same second.
        self.older = dict(workflow_run(20, "CI", self.head, "pull_request", "2026-12-20T12:22:24Z"),
                          workflow_id=7, run_number=1164, run_attempt=2)
        self.newer = dict(self.older, id=10, run_number=1165, run_attempt=1)

    def select(self, *runs):
        self.s.state = {"runs": runs}
        return self.s.run("workflow-runs.sh", "stubbi/qed", self.head, "pull_request")

    def test_selects_the_later_run_in_either_order_regardless_of_result(self):
        for older, newer in [("cancelled", "success"), ("success", "failure"), ("success", None)]:
            a = dict(self.older, conclusion=older)
            b = dict(self.newer, conclusion=newer, status="completed" if newer else "in_progress")
            for runs in ((a, b), (b, a)):
                with self.subTest(older=older, newer=newer, first=runs[0]["id"]):
                    result = self.select(*runs)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(json.loads(result.stdout), [b])

    def test_refuses_ambiguous_ties(self):
        for change in ({"workflow_id": 8}, {"workflow_id": None}, {"run_number": 1164},
                       {"run_number": "1165"}, {"run_number": 0}, {"run_number": None}):
            with self.subTest(change=change):
                result = self.select(self.older, dict(self.newer, **change))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("invalid or incomplete", result.stderr)

    def test_timestamp_still_takes_precedence(self):
        later = dict(self.older, created_at="2026-12-20T12:22:25Z", conclusion="failure")
        result = self.select(later, self.newer)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), [later])
