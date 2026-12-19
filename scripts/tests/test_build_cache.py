"""Exercise build cache boundaries without a Docker daemon or real credentials."""
import json
import os
import subprocess
import unittest

import yaml

from support import ROOT, Scratch


class BuildCache(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.head = self.s.commit({f"deploy/{image}/Dockerfile": "FROM scratch" for image in ("web", "worker", "verify")})
        self.tag = f"main-20261205000000-{self.head[:7]}"
        self.bin = self.s.dir / "bin"
        self.bin.mkdir()
        docker = self.bin / "docker"
        docker.write_text('#!/usr/bin/env python3\nimport json,os,sys\n'
                          'with open(os.environ["DOCKER_LOG"], "a") as f: f.write(json.dumps(sys.argv[1:])+"\\n")\n'
                          'sys.exit(int(os.environ.get("DOCKER_EXIT", "0")))\n')
        docker.chmod(0o755)
        self.log = self.s.dir / "docker.log"
        self.env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}",
                    "DOCKER_LOG": str(self.log), "GITHUB_ACTIONS": "true",
                    "GITHUB_REPOSITORY": "stubbi/qed", "GITHUB_REF": "refs/heads/main",
                    "GITHUB_EVENT_NAME": "push", "ACTIONS_RUNTIME_TOKEN": "synthetic-token",
                    "ACTIONS_RESULTS_URL": "https://results-receiver.actions.githubusercontent.com/"}

    def build(self, mode="load", image="web", **env):
        self.log.write_text("")
        result = subprocess.run(["bash", str(ROOT / "scripts/build-image.sh"), image, self.head, self.tag, mode],
                                cwd=self.s.repo, env={**self.env, **env}, capture_output=True, text=True)
        return result, [json.loads(line) for line in self.log.read_text().splitlines()]

    def test_image_build_imports_a_scoped_cache_without_exporting(self):
        result, calls = self.build()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(calls), 1)
        self.assertIn("--cache-from", calls[0])
        self.assertIn("type=gha,scope=qed-web-v1,version=2,timeout=1m", calls[0])
        self.assertNotIn("--cache-to", calls[0])
        self.assertNotIn("synthetic-token", json.dumps(calls) + result.stdout + result.stderr)

    def test_missing_runtime_credentials_use_a_cold_build(self):
        for missing in ("ACTIONS_RUNTIME_TOKEN", "ACTIONS_RESULTS_URL", "GITHUB_ACTIONS"):
            result, calls = self.build(**{missing: ""})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("--cache-from", calls[0])

    def test_cached_runtime_epoch_is_fixed_across_source_revisions(self):
        for change in ("first", "second"):
            self.head = self.s.commit({"web/style.css": change})
            self.tag = f"main-20261205000000-{self.head[:7]}"
            for image in ("web", "worker", "verify"):
                result, calls = self.build(image=image)
                self.assertEqual(result.returncode, 0, result.stderr)
                epochs = [arg for arg in calls[0] if arg.startswith("SOURCE_DATE_EPOCH=")]
                self.assertEqual(epochs, ["SOURCE_DATE_EPOCH=0"], "A per-commit epoch invalidates Docker WORKDIR and dependency layers")

    def test_large_verifier_does_not_displace_other_gha_caches(self):
        result, calls = self.build(image="verify")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("SOURCE_DATE_EPOCH=0", calls[0])
        self.assertNotIn("--cache-from", calls[0])

    def test_verifier_toolchains_are_separate_runtime_layers(self):
        text = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertNotIn("COPY --from=lean /opt/lean /opt/lean", text)
        for toolchain in ("v4.33.1", "v4.35.0", "v4.36.0", "v4.37.1"):
            self.assertIn(f"COPY --from=lean /opt/lean/{toolchain} /opt/lean/{toolchain}", text)

    def test_only_a_main_push_in_this_repository_can_export(self):
        for changed in ({"GITHUB_EVENT_NAME": "pull_request"}, {"GITHUB_EVENT_NAME": "workflow_run"},
                        {"GITHUB_REF": "refs/pull/12/merge"}, {"GITHUB_REPOSITORY": "other/qed"},
                        {"GITHUB_ACTIONS": ""}):
            with self.subTest(changed=changed):
                result, calls = self.build("cache", **changed)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [])

    def test_trusted_cache_export_is_bounded_and_never_pushes_an_image(self):
        result, calls = self.build("cache")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--cache-to", calls[0])
        self.assertIn("type=gha,scope=qed-web-v1,mode=max,version=2,ignore-error=true,timeout=2m", calls[0])
        self.assertIn("type=cacheonly", calls[0])
        self.assertNotIn("push=true", json.dumps(calls))
        result, _ = self.build("cache", DOCKER_EXIT="1")
        self.assertEqual(result.returncode, 0, "cache service loss must not fail validated CI")


class RuntimeAction(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)

    def action(self, **env):
        self.s.output.write_text("")
        result = subprocess.run(["node", str(ROOT / ".github/actions/build-runtime/index.cjs")],
                                env={"PATH": os.environ["PATH"], "GITHUB_ENV": str(self.s.output), **env},
                                capture_output=True, text=True)
        return result, self.s.output.read_text()

    def test_exports_only_the_cache_runtime_and_masks_the_token_first(self):
        result, output = self.action(ACTIONS_RUNTIME_TOKEN="synthetic-token", ACTIONS_RESULTS_URL="https://cache.example/",
                                     UNRELATED_SECRET="keep-out")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "ACTIONS_RUNTIME_TOKEN=synthetic-token\nACTIONS_RESULTS_URL=https://cache.example/\n")
        self.assertEqual(result.stdout, "::add-mask::synthetic-token\n")
        self.assertNotIn("keep-out", output + result.stdout + result.stderr)

    def test_unavailable_credentials_leave_the_environment_empty(self):
        result, output = self.action()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "")

    def test_rejects_environment_and_command_injection_without_echoing_values(self):
        for token, url in (("bad\nINJECTED=yes", "https://cache.example/"),
                           ("bad\r::error::", "https://cache.example/"),
                           ("token", "https://cache.example/\nINJECTED=yes"),
                           ("token", "http://cache.example/")):
            result, output = self.action(ACTIONS_RUNTIME_TOKEN=token, ACTIONS_RESULTS_URL=url)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(output, "")
            self.assertNotIn("INJECTED", result.stdout + result.stderr)


class WorkflowCache(unittest.TestCase):
    def test_runtime_action_comes_from_the_exact_run_checkout(self):
        images = yaml.safe_load((ROOT / ".github/workflows/images.yaml").read_text())["env"]["IMAGES"].split()
        for file, job_name in (("ci", "image"), *(("images", f"publish-{n}") for n in images)):
            workflow = yaml.safe_load((ROOT / f".github/workflows/{file}.yaml").read_text())
            steps = workflow["jobs"][job_name]["steps"]
            checkout = next(s for s in steps if s.get("uses", "").startswith("actions/checkout@"))
            self.assertEqual(checkout["with"]["ref"], "${{ github.sha }}")
            runtime = next(s for s in steps if "build-runtime" in s.get("uses", ""))
            self.assertEqual(runtime["uses"], "./.github/actions/build-runtime")
            self.assertLess(steps.index(checkout), steps.index(runtime))

    def test_image_cache_export_follows_successful_smoke_on_main_only(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci.yaml").read_text())
        steps = workflow["jobs"]["image"]["steps"]
        smoke_index = next(i for i, s in enumerate(steps) if "scripts/smoke-image.sh" in s.get("run", ""))
        exports = [(i, s) for i, s in enumerate(steps) if '"$TAG" cache' in s.get("run", "")]
        self.assertEqual(len(exports), 1)
        index, step = exports[0]
        self.assertGreater(index, smoke_index)
        self.assertIn("github.event_name == 'push'", step["if"])
        self.assertIn("github.ref == 'refs/heads/main'", step["if"])
        self.assertIn("matrix.image != 'verify'", step["if"])
        for unsafe in ("always()", "failure()", "cancelled()"):
            self.assertNotIn(unsafe, step["if"])

    def test_dependency_recipe_is_cooked_before_sources_and_release_metadata(self):
        for image in ("web", "worker"):
            text = (ROOT / f"deploy/{image}/Dockerfile").read_text()
            self.assertIn("cargo install --locked --version 0.1.78 cargo-chef", text)
            cook = text.index("cargo chef cook --locked --release")
            self.assertGreater(text.index("COPY . .", cook), cook)
            self.assertGreater(text.index("ARG QED_COMMIT"), cook)
            self.assertIn(f"--bin qed-{image}", text[cook:text.index("COPY . .", cook)])
