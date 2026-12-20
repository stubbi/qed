"""Behaviour of scripts/release-images.sh, which chooses the images a release publishes."""

import unittest

import yaml

from support import ROOT, Scratch

IMAGES = "web worker verify"
VERIFY_PATHS = "\n".join(["Cargo.lock", "crates/qed-source/**", "crates/qed-verify/**", "deploy/verify/**", "!**/*.md"])
# The worker's inputs as the Images workflow lists them.
WORKER_PATHS = yaml.safe_load((ROOT / ".github/workflows/images.yaml").read_text())["env"]["WORKER_PATHS"]


class ReleaseImages(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.base = self.s.commit(
            {
                "crates/qed-web/src/main.rs": "a",
                "crates/qed-worker/src/main.rs": "a",
                "crates/qed-review/prompts/review.md": "a",
                "migrations/0001_base.sql": "a",
                "crates/qed-source/src/lib.rs": "a",
                "crates/qed-verify/src/main.rs": "a",
                "deploy/verify/Dockerfile": "a",
                "deploy/verify/README.md": "a",
            },
            "base",
        )
        self.s.state = {"deployments": [], "writer_runs": {}}

    def choose(self, sha, **env):
        return self.s.run(
            "release-images.sh",
            sha,
            env={
                "IMAGES": IMAGES,
                "WORKER_PATHS": WORKER_PATHS,
                "VERIFY_PATHS": VERIFY_PATHS,
                "DEPLOY_WORKFLOW": "images.yaml",
                "DEPLOY_ENVIRONMENT": "image-handoff",
                **env,
            },
        )

    def record(self, sha, state):
        number = len(self.s.state["deployments"]) + 1
        self.s.state["deployments"].insert(
            0,
            {
                "id": number,
                "sha": sha,
                "environment": "image-handoff",
                "statuses": [
                    {
                        "state": state,
                        "log_url": "https://github.com/stubbi/qed/actions/runs/501",
                        "created_at": "2026-12-01T12:00:00Z",
                    }
                ],
            },
        )
        self.s.state["writer_runs"]["501"] = {
            "head_branch": "main",
            "path": ".github/workflows/images.yaml",
            "created_at": "2026-12-01T11:00:00Z",
            "updated_at": "2026-12-01T13:00:00Z",
        }

    def assertChooses(self, result, images):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.s.output.read_text(), f"images={images}\n")

    def test_publishes_every_image_when_no_release_succeeded_yet(self):
        sha = self.s.commit({"crates/qed-web/src/main.rs": "b"})
        self.assertChooses(self.choose(sha), "web worker verify")

    def test_publishes_only_web_when_the_complete_change_is_web(self):
        self.record(self.base, "success")
        sha = self.s.commit({"crates/qed-web/src/main.rs": "b"})
        result = self.choose(sha)
        self.assertChooses(result, "web")

    def test_web_manifest_changes_republish_the_worker(self):
        # --bin selects workspace binaries and can unify dependency features from web's manifest.
        self.record(self.base, "success")
        sha = self.s.commit({"crates/qed-web/Cargo.toml": "changed features"})
        self.assertChooses(self.choose(sha), "web worker")

    def test_publishes_the_verifier_when_one_of_its_inputs_changed(self):
        self.record(self.base, "success")
        for path in ("crates/qed-source/src/lib.rs", "crates/qed-verify/src/main.rs", "deploy/verify/Dockerfile", "Cargo.lock"):
            with self.subTest(path=path):
                sha = self.s.commit({path: f"changed {path}"})
                self.assertChooses(self.choose(sha), "web worker verify")

    def test_a_moved_input_counts_as_changed(self):
        self.record(self.base, "success")
        self.s.git("mv", "deploy/verify/Dockerfile", "deploy/Dockerfile.old")
        sha = self.s.commit({})
        self.assertChooses(self.choose(sha), "web verify")
        self.s.git("mv", "crates/qed-worker/src/main.rs", "crates/qed-worker-old.rs")
        sha = self.s.commit({})
        self.assertChooses(self.choose(sha), "web worker verify")

    def test_markdown_is_no_input(self):
        self.record(self.base, "success")
        sha = self.s.commit({"deploy/verify/README.md": "b", "crates/qed-worker/README.md": "b"})
        self.assertChooses(self.choose(sha), "web")

    def test_keeps_the_worker_when_none_of_its_inputs_changed(self):
        self.record(self.base, "success")
        for path in ("crates/qed-web/src/main.rs", "web/static/site.css", "scripts/ci/check.sh",
                     ".github/workflows/ci.yaml", "crates/qed-cli/src/main.rs", "deploy/web/Dockerfile",
                     "deploy/lean/build.sh", "skill/qed/SKILL.md"):
            with self.subTest(path=path):
                sha = self.s.commit({path: f"changed {path}"})
                self.assertChooses(self.choose(sha), "web")

    def test_publishes_the_worker_when_one_of_its_inputs_changed(self):
        for path in ("crates/qed-worker/src/main.rs", "crates/qed-core/src/run.rs", "crates/qed-core/src/read/feed.rs",
                     "crates/qed-doi/src/lib.rs", "crates/qed-review/src/prompt.rs", "crates/qed-cli/Cargo.toml",
                     "Cargo.toml", "Cargo.lock", "deploy/worker/Dockerfile", "deploy/verify/environments/env.json",
                     ".dockerignore", "scripts/build-image.sh", "crates/qed-review/prompts/review.md"):
            with self.subTest(path=path):
                self.s.git("checkout", "-q", "--detach", self.base)
                self.s.state["deployments"] = []
                self.record(self.base, "success")
                sha = self.s.commit({path: f"changed {path}"})
                result = self.choose(sha)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(" worker", self.s.output.read_text(), path)

    def test_a_migration_alone_publishes_the_worker_that_runs_it(self):
        # The migration Job runs the worker image, and the site waits for every migration it embeds.
        self.record(self.base, "success")
        sha = self.s.commit({"migrations/0002_new.sql": "create table t ();"})
        self.assertChooses(self.choose(sha), "web worker")

    def test_publishes_the_verifier_without_the_worker_when_only_its_own_inputs_changed(self):
        self.record(self.base, "success")
        sha = self.s.commit({"deploy/verify/Dockerfile": "b"})
        self.assertChooses(self.choose(sha), "web verify")

    def test_a_run_again_publishes_the_worker(self):
        self.record(self.base, "success")
        sha = self.s.commit({"crates/qed-web/src/main.rs": "b"})
        self.assertChooses(self.choose(sha, GITHUB_RUN_ATTEMPT="2"), "web worker")

    def test_compares_with_the_newest_successful_release(self):
        # The release of `changed` failed, so its verifier may never have reached stubbi/cloud.
        self.record(self.base, "success")
        changed = self.s.commit({"crates/qed-verify/src/main.rs": "b"})
        self.record(changed, "failure")
        sha = self.s.commit({"crates/qed-web/src/main.rs": "b"})
        self.assertChooses(self.choose(sha), "web worker verify")

    def test_publishes_every_image_when_the_release_is_not_an_ancestor(self):
        self.record("2" * 40, "success")
        sha = self.s.commit({"crates/qed-web/src/main.rs": "b"})
        self.assertChooses(self.choose(sha), "web worker verify")

    def test_publishes_every_image_when_the_records_cannot_be_read(self):
        self.record(self.base, "success")
        # A deployment without an environment makes the fake GitHub fail the listing.
        self.s.state["deployments"].append({"id": 99, "sha": self.base, "statuses": []})
        sha = self.s.commit({"crates/qed-web/src/main.rs": "b"})
        self.assertChooses(self.choose(sha), "web worker verify")

    def test_documentation_changes_do_not_publish_runtime_images(self):
        self.record(self.base, "success")
        sha = self.s.commit({"docs/x.md": "b"})
        self.assertChooses(self.choose(sha), "")

    def test_manual_requests_can_rebuild_unchanged_inputs(self):
        self.record(self.base, "success")
        self.assertChooses(self.choose(self.base, GITHUB_EVENT_NAME="workflow_dispatch"), "web worker")

    def test_refuses_without_its_settings(self):
        sha = self.s.commit({"crates/qed-web/src/main.rs": "b"})
        for name in ("IMAGES", "DEPLOY_WORKFLOW", "DEPLOY_ENVIRONMENT"):
            with self.subTest(missing=name):
                result = self.choose(sha, **{name: ""})
                self.assertEqual(result.returncode, 2, result.stdout)
                self.assertEqual(self.s.output.read_text(), "")
        self.assertEqual(self.choose("main").returncode, 2)


if __name__ == "__main__":
    unittest.main()
