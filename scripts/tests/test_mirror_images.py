"""No CI or Images job pulls an image anonymously from a registry that limits anonymous pulls.

Every third-party image a job pulls is a byte-for-byte copy in ghcr.io/stubbi/qed-mirror, listed in
scripts/ci/mirrored-images.txt with the digest of its upstream index, and every reference to it
names that digest. The jobs log in to ghcr.io with their own token before they pull. This file
also tests scripts/mirror-images.sh, which makes the copies, against a fake skopeo.
"""

import hashlib
import json
import re
import unittest

import yaml

from support import ROOT, Scratch

WORKFLOW_DIR = ROOT / ".github" / "workflows"
WORKFLOWS = {p.name: yaml.safe_load(p.read_text()) for p in sorted(WORKFLOW_DIR.glob("*.y*ml"))}
LIST = ROOT / "scripts" / "ci" / "mirrored-images.txt"
DOCKERFILES = sorted(ROOT.glob("deploy/*/Dockerfile")) + sorted(ROOT.glob("deploy/*/*.Dockerfile"))
# Scripts no workflow runs: the course check's stack runs on a developer's Mac.
LOCAL_ONLY = {"course-stack.sh"}
SOURCE = re.compile(r"^([a-z0-9.-]+\.[a-z]+/[a-z0-9._/-]+):([A-Za-z0-9._-]+)@sha256:([0-9a-f]{64})$")
COPY = re.compile(r"^(ghcr\.io/stubbi/qed-mirror/[a-z0-9._/-]+):([A-Za-z0-9._-]+)$")
# Registries that refuse anonymous pulls past a limit or a quota. ghcr.io is not among them.
THIRD_PARTY = re.compile(
    r"(?<![\w.-])(docker\.io|registry-1\.docker\.io|index\.docker\.io|public\.ecr\.aws|gcr\.io|[a-z0-9-]+\.gcr\.io|"
    r"quay\.io|mcr\.microsoft\.com|registry\.k8s\.io|[a-z0-9-]+\.pkg\.dev|[0-9]+\.dkr\.ecr\.[a-z0-9-]+\.amazonaws\.com)/"
)
MIRRORED = re.compile(r"ghcr\.io/stubbi/qed-mirror/[a-z0-9._/-]+:[A-Za-z0-9._-]+@sha256:[0-9a-f]{64}")


def entries():
    """(upstream name, tag, digest, copy) for each line of the list."""
    found = []
    for line in LIST.read_text().splitlines():
        if line.strip() and not line.startswith("#"):
            source, copy = line.split()
            name, tag, digest = SOURCE.match(source).groups()
            found.append((name, tag, digest, copy))
    return found


def copies():
    """Each copy as it is pulled: name:tag@sha256:digest."""
    return {f"{copy}@sha256:{digest}" for _, _, digest, copy in entries()}


def on(workflow):
    return workflow.get("on", workflow.get(True))


def jobs():
    for file, workflow in WORKFLOWS.items():
        for name, job in workflow["jobs"].items():
            yield file, name, job


def code(path):
    """The lines of a script or Dockerfile that are not comments, but for a parser directive."""
    return "\n".join(
        line for line in path.read_text().splitlines()
        if not line.strip().startswith("#") or line.startswith("# syntax=")
    )


def pipeline_scripts():
    return [p for p in sorted((ROOT / "scripts").rglob("*.sh")) if p.name not in LOCAL_ONLY]


class Pulls(unittest.TestCase):
    def test_the_list_pins_each_upstream_image_and_keeps_its_tag(self):
        lines = [line for line in LIST.read_text().splitlines() if line.strip() and not line.startswith("#")]
        self.assertGreaterEqual(len(lines), 7)
        for line in lines:
            source, copy = line.split()
            self.assertRegex(source, SOURCE, line)
            self.assertRegex(copy, COPY, line)
            self.assertEqual(COPY.match(copy)[2], SOURCE.match(source)[2], f"{line}: the copy keeps the tag")
        self.assertEqual(len({e[3] for e in entries()}), len(lines), "one upstream image per copy")

    def test_no_job_names_a_third_party_registry(self):
        for file, workflow in WORKFLOWS.items():
            self.assertIsNone(THIRD_PARTY.search(json.dumps(workflow)), file)
        for path in DOCKERFILES + pipeline_scripts():
            self.assertIsNone(THIRD_PARTY.search(code(path)), path)
        for file in WORKFLOWS:
            for name in LOCAL_ONLY:
                self.assertNotIn(name, (WORKFLOW_DIR / file).read_text(), f"{file} runs {name}")

    def test_every_dockerfile_pulls_its_frontend_and_bases_from_ghcr(self):
        for path in DOCKERFILES:
            lines = path.read_text().splitlines()
            syntax = lines[0].removeprefix("# syntax=")
            self.assertIn(syntax, copies(), path)
            stages = set()
            for line in lines:
                match = re.match(r"^FROM\s+(\S+)(?:\s+AS\s+(\S+))?", line)
                if match:
                    base, stage = match.groups()
                    if path == ROOT / "deploy/verify/Dockerfile" and stage == "fc_library":
                        # This read-only first-party input is the FC image, not a third-party base.
                        self.assertEqual(line, "FROM ghcr.io/stubbi/qed-env@sha256:"
                                         "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef AS fc_library")
                    elif base not in stages and base != "scratch" and not base.startswith("${"):
                        self.assertIn(base, copies(), f"{path}: {line}")
                    stages.add(stage)

    def test_fc_table_requires_the_reproduced_digest_and_offline_library_mount(self):
        text = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertIn("RUN --network=none --mount=type=bind,from=fc_library,", text)
        self.assertIn("echo 'f9f1ddd2fb148c85488fd707b68a21b0a413949e97f6e988e08ea546847703fc  table'"
                      " | sha256sum --check", text)
        self.assertIn("COPY --from=fc_table /opt/qed/name-tables /opt/qed/name-tables", text)

    def test_buildkit_runs_from_its_copy(self):
        text = (ROOT / "scripts" / "install-ci-tools.sh").read_text()
        image = re.search(r"^BUILDKIT_IMAGE=(\S+)$", text, re.M)[1]
        self.assertIn(image, copies())
        self.assertIn('--driver-opt "image=$BUILDKIT_IMAGE"', text)

    def test_every_service_and_job_container_is_a_copy_pulled_with_the_jobs_token(self):
        found = 0
        for file, name, job in jobs():
            containers = list((job.get("services") or {}).values())
            if "container" in job:
                containers.append(job["container"])
            for container in containers:
                found += 1
                image = container if isinstance(container, str) else container["image"]
                self.assertIn(image, copies(), f"{file} {name}")
                self.assertEqual(container.get("credentials"),
                                 {"username": "${{ github.actor }}", "password": "${{ github.token }}"},
                                 f"{file} {name}")
                self.assertIn(job["permissions"].get("packages"), ("read", "write"), f"{file} {name}")
            for step in job.get("steps", []):
                if step.get("uses", "").startswith("docker://"):
                    self.assertIn(step["uses"].removeprefix("docker://"), copies(), f"{file} {name}")
        self.assertGreaterEqual(found, 1)

    def test_every_job_logs_in_to_ghcr_before_buildx_pulls(self):
        found = 0
        for file, name, job in jobs():
            runs = [step.get("run", "") for step in job.get("steps", [])]
            for i, run in enumerate(runs):
                if re.search(r"install-ci-tools\.sh [^\n]*\bbuildx\b", run):
                    found += 1
                    login = [r for r in runs[:i] if re.search(r"(docker|skopeo) login ghcr\.io ", r)]
                    self.assertTrue(login, f"{file} {name} pulls BuildKit before it logs in to ghcr.io")
                    self.assertIn(job["permissions"].get("packages"), ("read", "write"), f"{file} {name}")
        self.assertGreaterEqual(found, 5)

    def test_every_job_logs_in_to_ghcr_before_docker_pulls(self):
        # The step memory run unpacks production's verifier image from ghcr.io/stubbi.
        found = 0
        for file, name, job in jobs():
            runs = [step.get("run", "") for step in job.get("steps", [])]
            for i, run in enumerate(runs):
                if re.search(r"\bdocker (create|pull|run)\b", run):
                    found += 1
                    login = [r for r in runs[:i] if re.search(r"docker login ghcr\.io ", r)]
                    self.assertTrue(login, f"{file} {name} pulls with docker before it logs in to ghcr.io")
                    self.assertIn(job["permissions"].get("packages"), ("read", "write"), f"{file} {name}")
        self.assertGreaterEqual(found, 1)

    def test_every_reference_to_a_copy_names_its_pinned_digest(self):
        texts = [json.dumps(w) for w in WORKFLOWS.values()]
        texts += [code(p) for p in DOCKERFILES + pipeline_scripts()]
        used = set()
        for text in texts:
            for ref in MIRRORED.findall(text):
                self.assertIn(ref, copies())
                used.add(ref)
            # A copy named by its tag alone would pull whatever the tag names now.
            self.assertNotRegex(MIRRORED.sub("", text), r"ghcr\.io/stubbi/qed-mirror/[a-z0-9][a-z0-9._/-]*[:@][A-Za-z0-9]")
        self.assertEqual(used, copies(), "every image in the list is pulled somewhere")


class MirrorWorkflow(unittest.TestCase):
    workflow = WORKFLOWS["mirror-images.yaml"]

    def test_copies_on_each_change_of_the_list(self):
        triggers = on(self.workflow)
        self.assertEqual(set(triggers), {"push", "pull_request", "workflow_dispatch"})
        self.assertEqual(triggers["push"]["branches"], ["main"])
        inputs = {"scripts/ci/mirrored-images.txt", "scripts/mirror-images.sh", ".github/workflows/mirror-images.yaml"}
        self.assertEqual(set(triggers["push"]["paths"]), inputs)
        self.assertEqual(set(triggers["pull_request"]["paths"]), inputs)

    def test_pushes_only_the_copies_from_this_repository(self):
        (job,) = self.workflow["jobs"].values()
        self.assertEqual(job["permissions"], {"contents": "read", "packages": "write"})
        self.assertIn("github.event.pull_request.head.repo.full_name == github.repository", job["if"])
        self.assertNotIn("environment", job)
        checkout, login, copy = job["steps"]
        self.assertIs(checkout["with"]["persist-credentials"], False)
        self.assertIn('skopeo login ghcr.io --username "$GITHUB_ACTOR" --password-stdin <<<"$GH_TOKEN"', login["run"])
        self.assertEqual(copy["run"], "scripts/mirror-images.sh")


class Mirror(unittest.TestCase):
    UPSTREAM = "public.ecr.aws/docker/library/postgres"
    COPY = "ghcr.io/stubbi/qed-mirror/postgres"
    INDEX = '{"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": []}\n'

    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.digest = hashlib.sha256(self.INDEX.encode()).hexdigest()
        self.registry = {"manifests": {f"{self.UPSTREAM}@sha256:{self.digest}": self.INDEX}}
        self.list = self.s.dir / "mirrored-images.txt"
        self.lines([f"{self.UPSTREAM}:18.6-trixie@sha256:{self.digest} {self.COPY}:18.6-trixie"])

    def lines(self, lines):
        self.list.write_text("# a comment\n\n" + "\n".join(lines) + "\n")

    def mirror(self):
        state = self.s.dir / "registry.json"
        state.write_text(json.dumps(self.registry))
        log = self.s.dir / "skopeo.log"
        log.write_text("")
        result = self.s.run("mirror-images.sh", str(self.list),
                            env={"FAKE_SKOPEO_STATE": str(state), "FAKE_SKOPEO_LOG": str(log)})
        self.held = json.loads(state.read_text())["manifests"]
        self.copied = [c for c in map(json.loads, log.read_text().splitlines()) if c[0] == "copy"]
        return result

    def test_copies_every_platform_by_digest_and_checks_it(self):
        result = self.mirror()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.copied, [[
            "copy", "--all", "--preserve-digests", "--retry-times", "3",
            f"docker://{self.UPSTREAM}@sha256:{self.digest}", f"docker://{self.COPY}:18.6-trixie",
        ]])
        self.assertEqual(self.held[f"{self.COPY}@sha256:{self.digest}"], self.INDEX)
        self.assertEqual(self.held[f"{self.COPY}:18.6-trixie"], self.INDEX)

    def test_leaves_a_copy_alone_that_holds_the_digest_under_its_tag(self):
        self.registry["manifests"][f"{self.COPY}@sha256:{self.digest}"] = self.INDEX
        self.registry["manifests"][f"{self.COPY}:18.6-trixie"] = self.INDEX
        result = self.mirror()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.copied, [])

    def test_copies_again_when_the_tag_names_other_bytes(self):
        self.registry["manifests"][f"{self.COPY}@sha256:{self.digest}"] = self.INDEX
        self.registry["manifests"][f"{self.COPY}:18.6-trixie"] = "an older pin\n"
        result = self.mirror()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.copied), 1)
        self.assertEqual(self.held[f"{self.COPY}:18.6-trixie"], self.INDEX)

    def test_fails_when_the_copy_does_not_keep_the_digest(self):
        self.registry["rewrite"] = True
        result = self.mirror()
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"has no sha256:{self.digest} after the copy", result.stderr)

    def test_fails_when_upstream_refuses_the_pull(self):
        self.registry["manifests"] = {}
        result = self.mirror()
        self.assertEqual(result.returncode, 1)
        self.assertIn("unable to copy", result.stderr)

    def test_refuses_a_line_that_could_put_other_bytes_behind_a_reference(self):
        pinned = f"{self.UPSTREAM}:18.6-trixie@sha256:{self.digest}"
        for line in (
            f"{self.UPSTREAM}:18.6-trixie {self.COPY}:18.6-trixie",
            f"{self.UPSTREAM}@sha256:{self.digest} {self.COPY}:18.6-trixie",
            f"{pinned} ghcr.io/stubbi/qed-web:18.6-trixie",
            f"{pinned} ghcr.io/stubbi/qed-mirror/postgres:16",
            f"{pinned} {self.COPY}:18.6-trixie@sha256:{self.digest}",
            f"{pinned} {self.COPY}:18.6-trixie extra",
            pinned,
        ):
            with self.subTest(line=line):
                self.lines([line])
                result = self.mirror()
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertEqual(self.copied, [])


if __name__ == "__main__":
    unittest.main()
