"""Behaviour of scripts/check-merged-pr.sh, the gate between main and the published images."""

import json
import unittest

from support import REQUIRED_JOBS, Scratch, jobs, workflow_run

HEAD = "1" * 40
MERGED_AT = "2026-12-02T10:00:00Z"
DEPLOY_PATHS = "\n".join(
    [
        "Cargo.toml",
        "Cargo.lock",
        "crates/**",
        "deploy/**",
        ".github/workflows/images.yaml",
        "!**/*.md",
    ]
)


class Gate(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.base = self.s.commit({"crates/qed-web/src/main.rs": "a", "docs/x.md": "a"}, "base")
        self.merge = self.s.commit({"crates/qed-web/src/main.rs": "b"}, "the merge")
        self.s.state = {
            "branches": {"main": self.merge},
            "pulls_of_commit": {
                self.merge: [
                    {
                        "number": 7,
                        "head": {"sha": HEAD},
                        "merged_at": MERGED_AT,
                        "merge_commit_sha": self.merge,
                        "base": {"ref": "main"},
                    }
                ]
            },
            "runs": [
                workflow_run(1, "CI", HEAD, "pull_request", "2026-12-02T09:00:00Z"),
                self.push_ci(),
            ],
            "jobs": {"1": jobs(), "5": jobs()},
            "trees": {self.merge: "tree-b", HEAD: "tree-b"},
            "deployments": [],
            "writer_runs": {},
        }
        self.event = "workflow_run"

    def gate(self, sha=None, **env):
        return self.s.run(
            "check-merged-pr.sh",
            sha or self.merge,
            env={
                "GITHUB_EVENT_NAME": self.event,
                "REQUIRED_JOBS": json.dumps(REQUIRED_JOBS),
                "DEPLOY_PATHS": DEPLOY_PATHS,
                "DEPLOY_WORKFLOW": "images.yaml",
                "DEPLOY_ENVIRONMENT": "image-handoff",
                "PR_LOOKUP_ATTEMPTS": "1",
                **env,
            },
        )

    def assertPublishes(self, result, value):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.s.output.read_text(), f"publish={value}\n")

    def assertRefuses(self, result):
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertNotIn("publish=true", self.s.output.read_text())

    def record(self, sha, state, path=".github/workflows/images.yaml", branch="main", written="2026-12-01T12:00:00Z"):
        self.s.state["deployments"].insert(
            0,
            {
                "id": len(self.s.state["deployments"]) + 1,
                "sha": sha,
                "environment": "image-handoff",
                "statuses": [
                    {
                        "state": state,
                        "log_url": "https://github.com/stubbi/qed/actions/runs/501",
                        "created_at": written,
                    }
                ],
            },
        )
        self.s.state["writer_runs"]["501"] = {
            "head_branch": branch,
            "path": path,
            "created_at": "2026-12-01T11:00:00Z",
            "updated_at": "2026-12-01T13:00:00Z",
        }

    # A green PR head alone never proves which tree it tested.

    def test_publishes_a_merge_with_green_pr_and_exact_push_checks(self):
        self.assertPublishes(self.gate(), "true")

    def test_refuses_a_commit_that_no_pull_request_merged(self):
        self.s.state["pulls_of_commit"] = {}
        self.assertRefuses(self.gate())

    def test_refuses_a_pull_request_merged_into_another_branch(self):
        self.s.state["pulls_of_commit"][self.merge][0]["base"]["ref"] = "other"
        self.assertRefuses(self.gate())

    def test_refuses_a_pull_request_merged_without_ci(self):
        self.s.state["runs"] = []
        self.assertRefuses(self.gate())

    def test_refuses_each_required_job_that_did_not_succeed(self):
        for name in REQUIRED_JOBS:
            for conclusion in ("skipped", "failure", "cancelled"):
                with self.subTest(job=name, conclusion=conclusion):
                    self.s.state["jobs"]["1"] = jobs({name: conclusion})
                    self.assertRefuses(self.gate())

    def test_refuses_a_ci_run_without_a_required_job(self):
        self.s.state["jobs"]["1"] = [j for j in jobs() if j["name"] != "rust"]
        self.assertRefuses(self.gate())

    def test_refuses_any_other_failed_workflow_on_the_head(self):
        self.s.state["runs"].append(
            workflow_run(2, "Other", HEAD, "pull_request", "2026-12-02T09:10:00Z", conclusion="failure")
        )
        self.assertRefuses(self.gate())

    def test_refuses_a_merge_before_ci_finished(self):
        self.s.state["runs"] = [
            workflow_run(1, "CI", HEAD, "pull_request", "2026-12-02T09:00:00Z", status="in_progress")
        ]
        self.assertRefuses(self.gate())

    def test_ignores_runs_started_after_the_merge(self):
        self.s.state["runs"].append(
            workflow_run(3, "Other", HEAD, "pull_request", "2026-12-02T11:00:00Z", conclusion="failure")
        )
        self.assertPublishes(self.gate(), "true")

    def test_refuses_ci_that_started_only_after_the_merge(self):
        self.s.state["runs"] = [workflow_run(1, "CI", HEAD, "pull_request", "2026-12-02T11:00:00Z")]
        self.assertRefuses(self.gate())

    def test_refuses_bad_arguments(self):
        self.assertEqual(self.gate(sha="abc").returncode, 2)
        self.assertEqual(self.gate(REQUIRED_JOBS="[]").returncode, 2)
        self.assertEqual(self.gate(DEPLOY_PATHS="").returncode, 2)

    # Only the tip of main, and only the commit the run is about.

    def test_skips_a_commit_that_is_not_the_tip(self):
        newer = self.s.commit({"crates/qed-web/src/main.rs": "c"})
        self.s.state["branches"]["main"] = newer
        self.assertPublishes(self.gate(), "false")
        self.assertIn("not the tip", self.s.summary.read_text())

    def test_a_manual_run_of_a_commit_that_is_not_the_tip_fails(self):
        self.s.state["branches"]["main"] = self.s.commit({"crates/qed-web/src/main.rs": "c"})
        self.event = "workflow_dispatch"
        self.assertRefuses(self.gate())

    def test_a_rerun_of_an_older_run_fails_and_never_publishes_the_tip(self):
        self.s.state["branches"]["main"] = self.s.commit({"crates/qed-web/src/main.rs": "c"})
        self.assertRefuses(self.gate(GITHUB_RUN_ATTEMPT="2"))

    # Exact main CI applies even when the PR head and published tree match.

    def push_ci(self, *, branch="main", path=".github/workflows/ci.yaml", **kwargs):
        return {
            **workflow_run(5, "CI", self.merge, "push", "2026-12-02T10:01:00Z", **kwargs),
            "head_branch": branch,
            "path": path,
        }

    def without_push_ci(self):
        self.s.state["runs"] = self.s.state["runs"][:1]

    def test_defers_publication_from_the_push_trigger_even_when_ci_passed(self):
        self.event = "push"
        self.assertPublishes(self.gate(), "false")
        query = f"head_sha={self.merge}&per_page=100"
        self.assertFalse(any(query in " ".join(c) for c in self.s.calls()))

    def test_explicit_rerun_from_the_push_trigger_can_publish_after_ci_passed(self):
        self.event = "push"
        self.assertPublishes(self.gate(GITHUB_RUN_ATTEMPT="2"), "true")

    def test_waits_for_push_ci_even_when_the_pr_head_tree_matches(self):
        self.without_push_ci()
        self.assertPublishes(self.gate(), "false")
        query = f"head_sha={self.merge}&per_page=100"
        self.assertTrue(any(query in " ".join(c) for c in self.s.calls()))

    # Pull request CI that names this exact tree publishes at once.

    def tested(self, tree=None, conclusion="success"):
        tree = tree or self.s.git("rev-parse", f"{self.merge}^{{tree}}").strip()
        self.s.state["jobs"]["1"] = jobs() + [{"name": f"tested {tree}", "conclusion": conclusion}]

    def test_publishes_at_the_merge_when_pull_request_ci_tested_its_tree(self):
        self.without_push_ci()
        self.tested()
        for event in ("push", "workflow_run"):
            with self.subTest(event=event):
                self.event = event
                self.assertPublishes(self.gate(), "true")

    def test_waits_when_pull_request_ci_tested_another_tree(self):
        self.without_push_ci()
        self.tested(tree="0" * 40)
        self.event = "push"
        self.assertPublishes(self.gate(), "false")
        self.event = "workflow_run"
        self.assertPublishes(self.gate(), "false")

    def test_waits_when_the_tested_job_did_not_succeed(self):
        self.without_push_ci()
        for conclusion in ("failure", "skipped", "cancelled"):
            with self.subTest(conclusion=conclusion):
                self.tested(conclusion=conclusion)
                self.assertPublishes(self.gate(), "false")

    def test_a_tested_tree_does_not_excuse_a_failed_required_job(self):
        self.without_push_ci()
        self.tested()
        self.s.state["jobs"]["1"][0]["conclusion"] = "failure"
        self.assertRefuses(self.gate())

    def test_waits_when_same_sha_only_passed_ci_on_another_branch(self):
        self.without_push_ci()
        self.s.state["runs"].append(self.push_ci(branch="another-branch"))
        self.s.state["jobs"]["5"] = jobs()
        self.assertPublishes(self.gate(), "false")

    def test_waits_when_same_sha_only_passed_a_pull_request_run(self):
        self.without_push_ci()
        self.s.state["runs"].append({**self.push_ci(), "event": "pull_request"})
        self.s.state["jobs"]["5"] = jobs()
        self.assertPublishes(self.gate(), "false")

    def test_waits_when_same_sha_only_passed_a_different_workflow_file(self):
        self.without_push_ci()
        for path in (".github/workflows/other.yaml", ".github/workflows/ci.yaml@shadow.yaml"):
            with self.subTest(path=path):
                self.s.state["runs"] = self.s.state["runs"][:1] + [self.push_ci(path=path)]
                self.assertPublishes(self.gate(), "false")

    def test_accepts_the_ci_workflow_path_with_a_ref_suffix(self):
        self.without_push_ci()
        for ref in ("main", "refs/heads/main"):
            with self.subTest(ref=ref):
                self.s.state["runs"] = self.s.state["runs"][:1] + [
                    self.push_ci(path=f".github/workflows/ci.yaml@{ref}")
                ]
                self.assertPublishes(self.gate(), "true")

    def test_waits_while_ci_on_the_merge_runs(self):
        self.without_push_ci()
        self.s.state["runs"].append(
            self.push_ci(status="in_progress")
        )
        self.assertPublishes(self.gate(), "false")

    def test_publishes_when_ci_on_the_merge_passed(self):
        self.without_push_ci()
        self.s.state["runs"].append(self.push_ci())
        self.s.state["jobs"]["5"] = jobs()
        self.assertPublishes(self.gate(), "true")

    def test_refuses_when_ci_on_the_merge_failed(self):
        self.without_push_ci()
        self.s.state["runs"].append(
            self.push_ci(conclusion="failure")
        )
        self.s.state["jobs"]["5"] = jobs(conclusion="failure")
        self.assertRefuses(self.gate())

    def test_refuses_ci_on_the_merge_that_did_not_succeed_whatever_its_jobs_say(self):
        self.without_push_ci()
        for conclusion in ("cancelled", "timed_out", "action_required"):
            with self.subTest(conclusion=conclusion):
                self.s.state["runs"] = self.s.state["runs"][:1] + [
                    self.push_ci(conclusion=conclusion)
                ]
                self.s.state["jobs"]["5"] = jobs()
                self.assertRefuses(self.gate())

    def test_refuses_ci_on_the_merge_that_skipped_a_required_job(self):
        self.without_push_ci()
        self.s.state["runs"].append(self.push_ci())
        self.s.state["jobs"]["5"] = jobs({"image (worker)": "skipped"})
        self.assertRefuses(self.gate())

    # What was handed off already.

    def test_skips_when_nothing_that_is_published_changed_since_the_last_release(self):
        self.record(self.base, "success")
        self.s.state["branches"]["main"] = tip = self.s.commit({"docs/x.md": "b", "crates/README.md": "b"})
        self.s.state["pulls_of_commit"][tip] = self.s.state["pulls_of_commit"].pop(self.merge)
        self.s.state["trees"][tip] = "tree-b"
        self.record(self.merge, "success")
        self.assertPublishes(self.gate(sha=tip), "false")
        self.assertFalse(any("/pulls" in " ".join(c) for c in self.s.calls()))

    def test_publishes_a_change_since_the_last_release(self):
        self.record(self.base, "success")
        self.assertPublishes(self.gate(), "true")

    def test_does_not_retry_a_failed_release_on_its_own(self):
        self.record(self.merge, "failure")
        self.assertPublishes(self.gate(), "false")

    def test_a_manual_run_retries_a_failed_release(self):
        self.record(self.merge, "failure")
        self.event = "workflow_dispatch"
        self.assertPublishes(self.gate(), "true")

    def test_ignores_records_that_another_workflow_or_branch_wrote(self):
        for path, branch in ((".github/workflows/other.yaml", "main"), (".github/workflows/images.yaml", "fork")):
            with self.subTest(path=path, branch=branch):
                self.s.state["deployments"] = []
                self.record(self.merge, "success", path=path, branch=branch)
                self.assertPublishes(self.gate(), "true")

    def test_ignores_a_record_written_outside_its_run(self):
        self.record(self.merge, "success", written="2026-12-01T14:00:00Z")
        self.assertPublishes(self.gate(), "true")


if __name__ == "__main__":
    unittest.main()
