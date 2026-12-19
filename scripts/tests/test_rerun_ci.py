"""Behaviour of scripts/rerun-ci.sh, which reruns CI on main once after it failed in set-up."""

import unittest

from support import Scratch

SHA = "a" * 40
RERUN = "repos/stubbi/qed/actions/runs/5/rerun-failed-jobs"
DISPATCH = "repos/stubbi/qed/actions/workflows/images.yaml/dispatches"


def ci_run(attempt, status="completed", conclusion="failure", **fields):
    run = {
        "id": 5,
        "name": "CI",
        "head_sha": SHA,
        "event": "push",
        "head_branch": "main",
        "path": ".github/workflows/ci.yaml",
        "status": status,
        "conclusion": conclusion if status == "completed" else None,
        "run_attempt": attempt,
        "created_at": "2026-12-19T10:29:39Z",
        "run_started_at": "2026-12-19T10:29:39Z" if attempt == 1 else "2026-12-19T10:51:00Z",
        "updated_at": "2026-12-19T10:47:31Z" if attempt == 1 else "2026-12-19T11:12:00Z",
        "html_url": "https://github.com/stubbi/qed/actions/runs/5",
    }
    run.update(fields)
    return run


def images_run(id, event, created_at):
    return {
        "id": id,
        "name": "Images",
        "head_sha": SHA,
        "event": event,
        "path": ".github/workflows/images.yaml",
        "status": "completed",
        "conclusion": "success",
        "created_at": created_at,
        "html_url": f"https://github.com/stubbi/qed/actions/runs/{id}",
    }


class Rerun(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.s.state = {
            "branches": {"main": SHA},
            "writer_runs": {"5": ci_run(1)},
            "after_rerun": {"5": ci_run(2, conclusion="success")},
            # The Images run that asked for the rerun, started when CI first failed.
            "runs": [images_run(900, "workflow_run", "2026-12-19T10:47:33Z")],
        }

    def rerun(self, *args, **env):
        return self.s.run(
            "rerun-ci.sh",
            *(args or ("5", SHA)),
            env={"RERUN_POLL_SECONDS": "0", "RERUN_GRACE_SECONDS": "0", **env},
        )

    def posts(self):
        return [c[3] for c in self.s.calls() if c[:3] == ["api", "-X", "POST"]]

    def test_reruns_the_failed_jobs_once_and_starts_images_when_they_pass(self):
        result = self.rerun()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [RERUN, DISPATCH])
        dispatch = next(c for c in self.s.calls() if DISPATCH in c)
        self.assertEqual(dispatch[dispatch.index("-f") + 1], "ref=main")
        self.assertIn("Started images.yaml on main", self.s.summary.read_text())

    def test_does_not_start_images_twice(self):
        for event in ("workflow_run", "workflow_dispatch"):
            with self.subTest(event=event):
                self.s.state["runs"] = [images_run(901, event, "2026-12-19T11:12:30Z")]
                result = self.rerun()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.posts(), [RERUN])
                self.assertIn("runs/901 publishes it", result.stdout)

    def test_an_images_run_from_before_the_rerun_ended_does_not_count(self):
        self.s.state["runs"] += [
            images_run(902, "workflow_dispatch", "2026-12-19T11:00:00Z"),
            images_run(903, "push", "2026-12-19T11:13:00Z"),
            {**images_run(904, "workflow_run", "2026-12-19T11:13:00Z"), "path": ".github/workflows/other.yaml"},
        ]
        result = self.rerun()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [RERUN, DISPATCH])

    def test_a_rerun_that_failed_publishes_nothing_and_says_how_to_rerun(self):
        self.s.state["after_rerun"]["5"] = ci_run(2, conclusion="failure")
        result = self.rerun()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.posts(), [RERUN])
        self.assertIn("failure on attempt 2 as well", result.stderr)
        self.assertIn("gh run rerun 5 --failed -R stubbi/qed", result.stderr)

    def test_never_reruns_a_later_attempt(self):
        for conclusion in ("failure", "success"):
            with self.subTest(conclusion=conclusion):
                self.s.state["writer_runs"]["5"] = ci_run(2, conclusion=conclusion)
                result = self.rerun()
                self.assertNotIn(RERUN, self.posts())
                self.assertEqual(result.returncode, 0 if conclusion == "success" else 1, result.stderr)
                self.assertEqual(DISPATCH in self.posts(), conclusion == "success")

    def test_starts_nothing_when_main_moved_on_during_the_rerun(self):
        for conclusion in ("success", "failure", "cancelled"):
            with self.subTest(conclusion=conclusion):
                self.s.state["branches_after_rerun"] = {"main": "b" * 40}
                self.s.state["after_rerun"]["5"] = ci_run(2, conclusion=conclusion)
                result = self.rerun()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.posts(), [RERUN])
                self.assertIn("moved on to bbbbbbb", result.stdout)

    def test_does_not_rerun_when_main_moved_on_before(self):
        # A rerun joins CI's concurrency group on main and would cancel CI on the newer commit.
        self.s.state["branches"]["main"] = "b" * 40
        result = self.rerun()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [])
        self.assertIn("moved on to bbbbbbb", result.stdout)
        self.assertIn("is not rerun", self.s.summary.read_text())

    def test_does_not_start_images_beside_one_that_is_queued_or_running(self):
        # Whenever it began: the end of the rerun may have started it before updated_at says so.
        for status in ("queued", "in_progress", "waiting", "pending", "requested"):
            for event in ("workflow_run", "workflow_dispatch"):
                with self.subTest(status=status, event=event):
                    self.s.state["runs"] = [
                        {**images_run(900, "workflow_run", "2026-12-19T10:47:33Z"), "status": "in_progress"},
                        {**images_run(905, event, "2026-12-19T11:11:59Z"), "status": status, "conclusion": None},
                    ]
                    result = self.rerun()
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(self.posts(), [RERUN])
                    self.assertIn("runs/905 publishes it", result.stdout)

    def test_its_own_run_does_not_count(self):
        self.s.state["runs"] = [{**images_run(900, "workflow_run", "2026-12-19T10:47:33Z"), "status": "in_progress"}]
        result = self.rerun()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [RERUN, DISPATCH])

    def test_gives_up_after_the_wait_and_says_how_to_start_images(self):
        del self.s.state["after_rerun"]
        result = self.rerun(RERUN_WAIT_SECONDS="0")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.posts(), [RERUN])
        self.assertIn("gh workflow run images.yaml --ref main -R stubbi/qed", result.stderr)

    def test_fails_when_github_refuses_the_rerun(self):
        self.s.state["refused"] = [RERUN]
        result = self.rerun()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.posts(), [RERUN])
        self.assertIn("unable to rerun", result.stderr)

    def test_reruns_only_ci_on_the_push_of_the_commit_to_main(self):
        for field, value in (
            ("head_sha", "b" * 40),
            ("event", "pull_request"),
            ("head_branch", "other"),
            ("path", ".github/workflows/other.yaml"),
            ("path", ".github/workflows/ci.yaml.old"),
        ):
            with self.subTest(field=field, value=value):
                self.s.state["writer_runs"]["5"] = ci_run(1, **{field: value})
                result = self.rerun()
                self.assertEqual(result.returncode, 1)
                self.assertEqual(self.posts(), [])

    def test_reruns_only_a_failed_first_attempt(self):
        for status, conclusion in (("completed", "success"), ("completed", "cancelled"), ("in_progress", None)):
            with self.subTest(status=status, conclusion=conclusion):
                self.s.state["writer_runs"]["5"] = ci_run(1, status=status, conclusion=conclusion)
                result = self.rerun()
                self.assertEqual(result.returncode, 1)
                self.assertEqual(self.posts(), [])

    def test_refuses_bad_arguments(self):
        for args in (("x", SHA), ("5", "abc"), ("0", SHA), ("5",)):
            with self.subTest(args=args):
                self.assertEqual(self.rerun(*args).returncode, 2)
                self.assertEqual(self.posts(), [])


if __name__ == "__main__":
    unittest.main()
