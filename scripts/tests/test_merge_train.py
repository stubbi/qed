"""Behaviour of scripts/merge-train.sh: it merges only what CI tested in full."""

import json
import unittest

from support import REQUIRED_JOBS, Scratch, jobs, workflow_run

HEAD = "2" * 40


class Train(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.s.commit({"README.md": "a"})
        self.pr = {
            "number": 4,
            "headRefOid": HEAD,
            "headRefName": "feature",
            "labels": [{"name": "ship"}],
            "createdAt": "2026-12-02T08:00:00Z",
            "isDraft": False,
            "mergeable": True,
        }
        self.s.state = {
            "prs": [self.pr],
            "runs": [workflow_run(1, "CI", HEAD, "pull_request", "2026-12-02T09:00:00Z")],
            "jobs": {"1": jobs()},
        }

    def train(self):
        result = self.s.run(
            "merge-train.sh", env={"REQUIRED_JOBS": json.dumps(REQUIRED_JOBS), "MERGEABLE_WAIT": "0"}
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def merges(self):
        return [c for c in self.s.calls() if c[:3] == ["api", "-X", "PUT"]]

    def edits(self):
        return [c for c in self.s.calls() if c[:2] == ["pr", "edit"]]

    def test_squashes_a_green_pull_request_at_the_head_it_checked(self):
        self.train()
        self.assertEqual(
            self.merges(),
            [["api", "-X", "PUT", "repos/stubbi/qed/pulls/4/merge", "-f", "merge_method=squash", "-f", f"sha={HEAD}"]],
        )

    def test_keeps_the_commits_with_merge_commit(self):
        self.pr["labels"].append({"name": "merge-commit"})
        self.train()
        self.assertIn("merge_method=merge", self.merges()[0])

    def test_skips_a_draft(self):
        self.pr["isDraft"] = True
        self.train()
        self.assertEqual(self.merges(), [])

    def test_waits_while_ci_runs_or_has_not_started(self):
        for runs in ([workflow_run(1, "CI", HEAD, "pull_request", "2026-12-02T09:00:00Z", status="in_progress")], []):
            with self.subTest(runs=len(runs)):
                self.s.state["runs"] = runs
                self.assertIn("still running", self.train().stdout)
                self.assertEqual(self.merges(), [])

    def test_never_merges_when_a_required_job_did_not_succeed(self):
        for name in REQUIRED_JOBS:
            with self.subTest(job=name):
                self.s.state["jobs"]["1"] = jobs({name: "skipped"})
                self.train()
                self.assertEqual(self.merges(), [])

    def test_takes_a_failed_pull_request_off_the_train(self):
        self.s.state["runs"].append(
            workflow_run(2, "Other", HEAD, "pull_request", "2026-12-02T09:05:00Z", conclusion="failure")
        )
        self.train()
        self.assertEqual(self.merges(), [])
        self.assertIn(["pr", "edit", "4", "-R", "stubbi/qed", "--remove-label", "ship"], self.edits())

    def test_a_ship_label_run_is_not_one_of_the_checks(self):
        # It only wakes the train: cancelled, failed in set-up or waiting for a fork's approval.
        for status, conclusion in (("completed", "cancelled"), ("completed", "failure"),
                                   ("completed", "action_required"), ("waiting", None), ("queued", None)):
            with self.subTest(status=status, conclusion=conclusion):
                self.s.state["runs"] = [
                    workflow_run(1, "CI", HEAD, "pull_request", "2026-12-02T09:00:00Z"),
                    workflow_run(2, "Ship label", HEAD, "pull_request", "2026-12-02T09:05:00Z",
                                 status=status, conclusion=conclusion),
                ]
                self.train()
                self.assertEqual(len(self.merges()), 1)
                self.assertEqual(self.edits(), [])

    def test_takes_a_conflicting_pull_request_off_the_train(self):
        self.pr["mergeable"] = False
        self.train()
        self.assertEqual(self.merges(), [])
        self.assertIn(
            ["pr", "edit", "4", "-R", "stubbi/qed", "--add-label", "conflict", "--remove-label", "ship"], self.edits()
        )

    def test_refuses_to_run_without_required_jobs(self):
        result = self.s.run("merge-train.sh", env={"REQUIRED_JOBS": "[]"})
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
