"""Invariants of the workflows, scripts and Dockerfiles that take a change to production.

Each test names the protection it keeps; each fails when that protection is removed. The
behaviour of the scripts is tested in the other files of this directory.
"""

import json
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

import yaml

from support import ROOT

WORKFLOW_DIR = ROOT / ".github" / "workflows"
WORKFLOWS = {p.name: yaml.safe_load(p.read_text()) for p in sorted(WORKFLOW_DIR.glob("*.y*ml"))}
IDENTITY = "https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main"
# stubbi/cloud scripts/image-handoff.json, the identity of each qed image.
CLOUD_IDENTITY = r"^https://github\.com/stubbi/qed/\.github/workflows/images\.yaml@refs/heads/main$"
# Images whose final stage departs from distroless as uid 65532, each with the user it runs as and
# the decision that says why.
RUNTIMES = {"verify": ("65534:65534", "docs/decisions/0007-verify-image-runtime.md")}
# Images published only when one of their own inputs changed, with the variable of images.yaml
# that lists those inputs, what each must cover, and the paths it takes back after leaving out
# Markdown (files a crate compiles in). scripts/tests/test_image_inputs.py checks each list against
# the crate graph and the files the crates include.
OWN_INPUTS = {
    "worker": (
        "WORKER_PATHS",
        {
            "Cargo.toml",
            "Cargo.lock",
            "crates/*/Cargo.toml",
            "crates/qed-core/**",
            "crates/qed-doi/**",
            "crates/qed-learn/**",
            "crates/qed-review/**",
            "crates/qed-source/**",
            "crates/qed-verify/**",
            "crates/qed-worker/**",
            "migrations/**",
            "deploy/worker/**",
            ".dockerignore",
            "scripts/build-image.sh",
        },
        ["crates/qed-review/prompts/**"],
    ),
    "verify": (
        "VERIFY_PATHS",
        {
            "Cargo.toml",
            "Cargo.lock",
            "crates/qed-core/**",
            "crates/qed-learn/**",
            "crates/qed-source/**",
            "crates/qed-verify/**",
            "deploy/verify/**",
            "deploy/lean/**",
            ".dockerignore",
            "scripts/build-image.sh",
        },
        [],
    ),
}
PIN = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")
DIGEST = re.compile(r"@sha256:[0-9a-f]{64}$")
SECRET = re.compile(r"secrets\s*(?:\.\s*([A-Za-z0-9_]+)|\[\s*['\"]([A-Za-z0-9_]+)['\"]\s*\])|toJSON\(\s*secrets\s*\)|secrets:\s*inherit")
# Which environment may hold each secret. Any other secret fails the tests.
SECRET_ENVIRONMENT = {
    "DISPATCH_APP_PRIVATE_KEY": "production",
    "MERGE_TRAIN_APP_PRIVATE_KEY": "merge-train",
}


def on(workflow):
    # PyYAML reads the key `on` as the boolean true.
    return workflow.get("on", workflow.get(True))


def jobs():
    for file, workflow in WORKFLOWS.items():
        for name, job in workflow["jobs"].items():
            yield file, name, job


def steps(job):
    return job.get("steps", [])


def expression(condition):
    text = " ".join(str(condition).split())
    if text.startswith("${{") and text.endswith("}}"):
        text = text[3:-2].strip()
    return text


def top_level_or(text):
    depth = 0
    for i, c in enumerate(text):
        depth += c == "("
        depth -= c == ")"
        if depth == 0 and text.startswith("||", i):
            return True
    return False


def only_on_main(condition):
    """True when `condition` cannot hold off main: it is `github.ref == 'refs/heads/main'` joined
    to the rest by a top-level &&."""
    text = expression(condition or "")
    first = "github.ref == 'refs/heads/main'"
    return text.startswith(first) and (text == first or text[len(first) :].lstrip().startswith("&&")) and not top_level_or(text)


def glob_regex(glob):
    """A path filter of a workflow trigger as a regular expression, as scripts/paths.sh reads it."""
    out, i = "", 0
    while i < len(glob):
        if glob.startswith("**/", i):
            out, i = out + "(.*/)?", i + 3
        elif glob.startswith("**", i):
            out, i = out + ".*", i + 2
        else:
            out += {"*": "[^/]*", "?": "[^/]"}.get(glob[i], re.escape(glob[i]))
            i += 1
    return re.compile(f"^{out}$")


def filtered_in(filters, path):
    """Whether a workflow's paths filter takes `path`: the last filter that matches decides."""
    taken = False
    for f in filters:
        if glob_regex(f.removeprefix("!")).match(path):
            taken = not f.startswith("!")
    return taken


def commands(path):
    """The lines of a shell script that are not comments."""
    return [line for line in path.read_text().splitlines() if line.strip() and not line.strip().startswith("#")]


# Jobs of CI that check nothing themselves: `tree` names the tested tree, `tested` repeats it once
# every checking job passed (scripts/check-merged-pr.sh, rule 4).
TREE_JOBS = {"tree", "tested"}


def needs(job):
    value = job.get("needs", [])
    return [value] if isinstance(value, str) else value


def ci_job_names():
    """The names of the jobs of CI that the gates require: every checking job that no other checking
    job needs. A job that another needs is covered by it: when the needed job fails, the other is
    skipped, and a skipped job is not successful (no job of CI has an `if`)."""
    jobs = WORKFLOWS["ci.yaml"]["jobs"]
    needed = {need for key, job in jobs.items() if key not in TREE_JOBS for need in needs(job)}
    names = set()
    for key, job in jobs.items():
        if key in TREE_JOBS or key in needed:
            continue
        matrix = job.get("strategy", {}).get("matrix", {})
        if matrix:
            ((key, values),) = matrix.items()
            names |= {job["name"].replace("${{ matrix.%s }}" % key, v) for v in values}
        else:
            names.add(job["name"])
    return names


# The images are built independently but handed off as one compatible release.
IMAGES = WORKFLOWS["images.yaml"]["env"]["IMAGES"].split()
PUBLISH = {name: WORKFLOWS["images.yaml"]["jobs"][f"publish-{name}"] for name in IMAGES}
HAND_OFF = WORKFLOWS["images.yaml"]["jobs"].get("hand-off-release")


def gate_steps():
    for name in ["gate", *(f"publish-{n}" for n in IMAGES)]:
        for step in steps(WORKFLOWS["images.yaml"]["jobs"][name]):
            if "check-merged-pr.sh" in step.get("run", ""):
                yield name, step


class Actions(unittest.TestCase):
    def test_the_pipeline_has_time_to_run_every_mutation(self):
        self.assertEqual(WORKFLOWS["ci.yaml"]["jobs"]["pipeline"]["timeout-minutes"], 40)

    def test_every_action_is_pinned_to_a_commit(self):
        for file, name, job in jobs():
            uses = [job["uses"]] if "uses" in job else [s["uses"] for s in steps(job) if "uses" in s]
            for use in uses:
                if use.startswith("docker://"):
                    self.assertRegex(use, DIGEST, f"{file} {name}")
                elif not use.startswith("./"):
                    self.assertRegex(use, PIN, f"{file} {name}: {use}")

    def test_every_checkout_keeps_no_credentials(self):
        for file, name, job in jobs():
            for step in steps(job):
                if step.get("uses", "").startswith("actions/checkout@"):
                    self.assertIs(step.get("with", {}).get("persist-credentials"), False, f"{file} {name}")

    def test_no_workflow_grants_permissions_to_all_its_jobs(self):
        for file, workflow in WORKFLOWS.items():
            self.assertEqual(workflow.get("permissions"), {}, file)
        for file, name, job in jobs():
            self.assertIn("permissions", job, f"{file} {name} must state its permissions")
            self.assertNotIn(job["permissions"], ("write-all", "read-all"), f"{file} {name}")
            if job["permissions"].get("contents") == "write":
                self.assertEqual((file, name), ("cli-release.yaml", "publish"))

    def test_only_publish_jobs_can_sign_and_push(self):
        publishers = {("images.yaml", f"publish-{n}") for n in IMAGES} | {("library-images.yaml", "publish")}
        # The mirror pushes only copies of pinned third-party images, and signs nothing.
        mirror = ("mirror-images.yaml", "mirror")
        for file, name, job in jobs():
            if job["permissions"].get("packages") == "write":
                self.assertIn((file, name), publishers | {mirror})
            if job["permissions"].get("id-token") == "write":
                self.assertIn((file, name), publishers | {("cli-release.yaml", "publish")})

    def test_library_publishes_only_from_reviewed_main_and_a_signed_verifier(self):
        workflow = WORKFLOWS["library-images.yaml"]
        self.assertEqual(set(on(workflow)), {"workflow_dispatch"})
        self.assertEqual(set(workflow["jobs"]), {"publish"})
        publish = workflow["jobs"]["publish"]
        self.assertTrue(only_on_main(publish["if"]))
        self.assertIn("github.event_name == 'workflow_dispatch'", publish["if"])
        self.assertIn("github.repository == 'stubbi/qed'", publish["if"])
        self.assertEqual(publish["runs-on"], "ubuntu-24.04")
        self.assertEqual(publish["permissions"], {
            "contents": "read", "actions": "read", "pull-requests": "read",
            "deployments": "read", "packages": "write", "id-token": "write",
        })
        checkout, gate, *later = steps(publish)
        self.assertEqual(checkout["with"]["ref"], "${{ github.sha }}")
        self.assertIn("scripts/check-merged-pr.sh", gate["run"])
        self.assertEqual(set(json.loads(gate["env"]["REQUIRED_JOBS"])), ci_job_names())
        self.assertTrue(all(step["if"] == "steps.gate.outputs.publish == 'true'" for step in later))
        build = later[-1]["run"]
        self.assertLess(build.index("scripts/build-library-image.sh"), build.index("scripts/sign-library-image.sh"))
        script = (ROOT / "scripts/build-library-image.sh").read_text()
        self.assertLess(script.index("cosign verify"), script.index("docker buildx build"))
        self.assertIn("ghcr\\.io/stubbi/qed-verify@sha256:[0-9a-f]{64}", script)
        self.assertIn(IDENTITY, script)
        sign = (ROOT / "scripts/sign-library-image.sh").read_text()
        self.assertIn("https://github.com/stubbi/qed/.github/workflows/library-images.yaml@refs/heads/main", sign)
        self.assertIn('--certificate-github-workflow-sha "$commit"', sign)

    def test_cli_publishes_only_from_a_reviewed_main_dispatch(self):
        workflow = WORKFLOWS["cli-release.yaml"]
        self.assertEqual(set(on(workflow)), {"workflow_dispatch"})
        publish = workflow["jobs"]["publish"]
        self.assertTrue(only_on_main(publish["if"]))
        self.assertIn("github.event_name == 'workflow_dispatch'", publish["if"])
        self.assertIn("github.repository == 'stubbi/qed'", publish["if"])
        self.assertEqual(publish["needs"], "package")
        self.assertEqual(publish["permissions"], {
            "contents": "write", "actions": "read", "pull-requests": "read", "id-token": "write",
        })
        checkout = steps(publish)[0]
        self.assertEqual(checkout["with"]["ref"], "${{ github.sha }}")
        gate, download = steps(publish)[1:3]
        self.assertIn("scripts/check-merged-pr.sh", gate["run"])
        self.assertEqual(gate["env"]["SHA"], "${{ github.sha }}")
        self.assertEqual(set(json.loads(gate["env"]["REQUIRED_JOBS"])), ci_job_names())
        self.assertTrue(download["uses"].startswith("actions/download-artifact@"))
        self.assertEqual(steps(publish)[-1]["env"]["QED_CLI_IMMUTABLE_RELEASES"],
                         "${{ vars.QED_CLI_IMMUTABLE_RELEASES }}")

    def test_caches_cannot_be_written_from_a_pull_request(self):
        for file, name, job in jobs():
            for step in steps(job):
                use = step.get("uses", "")
                self.assertFalse(use.startswith("actions/cache@"), f"{file} {name}: use restore and save")
                if use.startswith("actions/cache/"):
                    # export-delta.yaml gates nothing and releases nothing.
                    self.assertIn(file, {"ci.yaml", "export-delta.yaml"}, "the release workflows restore no cache")
                if use.startswith("actions/cache/save@"):
                    self.assertTrue(only_on_main(step.get("if", "").replace("github.event_name == 'push' && ", "", 1)), f"{file} {name}")
                    self.assertIn("github.event_name == 'push'", step["if"])

    def test_cargo_cache_contains_compilation_and_is_bound_to_the_toolchain(self):
        # Every Rust job restores the compilation that `rust checks` alone saves on main, after it
        # compiled the test binaries that the shards build as well.
        jobs = WORKFLOWS["ci.yaml"]["jobs"]
        found = {"restore": [], "save": []}
        for key, job in jobs.items():
            for step in steps(job):
                for operation in found:
                    if not step.get("uses", "").startswith(f"actions/cache/{operation}@"):
                        continue
                    found[operation].append(key)
                    self.assertEqual(
                        set(step["with"]["path"].splitlines()),
                        {"~/.cargo/registry/index", "~/.cargo/registry/cache", "~/.cargo/git/db", "target"},
                        f"{key} {operation}",
                    )
                    if operation == "restore":
                        for part in ("env.RUST_VERSION", "'Cargo.lock'", "'**/Cargo.toml'"):
                            self.assertIn(part, step["with"]["key"], key)
        self.assertEqual(sorted(found["restore"]), ["rust-checks", "rust-test"])
        self.assertEqual(found["save"], ["rust-checks"])
        checks = steps(jobs["rust-checks"])
        save = next(i for i, s in enumerate(checks) if s.get("uses", "").startswith("actions/cache/save@"))
        built = next(i for i, s in enumerate(checks) if s.get("run") == "cargo test --workspace --locked --no-run")
        self.assertLess(built, save)

    def test_the_rust_test_shards_run_every_test_once(self):
        # cargo-nextest deals the tests into the shards round-robin; each shard runs its own slice,
        # and the matrix holds every slice. The documentation tests, which nextest does not run,
        # run in one shard.
        job = WORKFLOWS["ci.yaml"]["jobs"]["rust-test"]
        shards = job["strategy"]["matrix"]["shard"]
        self.assertEqual(shards, list(range(1, len(shards) + 1)))
        self.assertFalse(job["strategy"]["fail-fast"])
        self.assertEqual(job["name"], f"rust test (${{{{ matrix.shard }}}}/{len(shards)})")
        test = next(s for s in steps(job) if "cargo nextest run" in s.get("run", ""))
        self.assertEqual(test["env"]["SHARD"], "${{ matrix.shard }}")
        self.assertEqual(test["run"], f'cargo nextest run --workspace --locked --profile ci --partition "slice:$SHARD/{len(shards)}"')
        self.assertNotIn("if", test)
        doc = [s for s in steps(job) if s.get("run") == "cargo test --workspace --locked --doc"]
        self.assertEqual(len(doc), 1)
        self.assertEqual(expression(doc[0]["if"]), "!cancelled() && matrix.shard == 1")
        # A failing test stops no other test: nextest runs the rest of the shard.
        nextest = tomllib.loads((ROOT / ".config" / "nextest.toml").read_text())
        self.assertIs(nextest["profile"]["ci"]["fail-fast"], False)
        self.assertEqual(job["env"]["DATABASE_URL"], "postgres://qed:qed@localhost:5432/qed")
        self.assertIn("postgres", job["services"])

    def test_rust_requires_its_checks_and_every_test_shard(self):
        rust = WORKFLOWS["ci.yaml"]["jobs"]["rust"]
        self.assertEqual(rust["name"], "rust")
        self.assertEqual(set(needs(rust)), {"rust-checks", "rust-test"})
        self.assertNotIn("if", rust)


class Secrets(unittest.TestCase):
    def test_secrets_reach_only_jobs_on_main_in_their_environment(self):
        for file, name, job in jobs():
            found = SECRET.findall(json.dumps(job)) + SECRET.findall(yaml.safe_dump(job))
            secrets = {a or b for a, b in found if (a or b) != "GITHUB_TOKEN"}
            if any(not (a or b) for a, b in found):
                self.fail(f"{file} {name} passes every secret on")
            for secret in secrets:
                self.assertIn(secret, SECRET_ENVIRONMENT, f"{file} {name} reads {secret}")
                self.assertEqual(job.get("environment"), SECRET_ENVIRONMENT[secret], f"{file} {name}")
                self.assertTrue(only_on_main(job.get("if")), f"{file} {name} must run on main only: {job.get('if')}")

    def test_only_the_dispatch_checks_and_merge_train_reach_secret_environments(self):
        users = {}
        for file, name, job in jobs():
            if "environment" in job:
                env = job["environment"]
                users.setdefault(env if isinstance(env, str) else env["name"], []).append((file, name))
        self.assertEqual(users, {"production": [("images.yaml", "preflight"),
                                                ("images.yaml", "hand-off-release")],
                                 "merge-train": [("merge-train.yaml", "train")]})

    def test_the_production_environment_is_reached_only_from_main(self):
        triggers = set(on(WORKFLOWS["images.yaml"]))
        self.assertEqual(triggers, {"push", "workflow_run", "workflow_dispatch"})
        self.assertEqual(on(WORKFLOWS["images.yaml"])["push"]["branches"], ["main"])
        self.assertEqual(on(WORKFLOWS["images.yaml"])["workflow_run"]["branches"], ["main"])


class HandOff(unittest.TestCase):
    def test_only_one_compatible_pin_handoff(self):
        self.assertIsNotNone(HAND_OFF)
        jobs = WORKFLOWS["images.yaml"]["jobs"]
        self.assertEqual([name for name in jobs if name.startswith("hand-off-")], ["hand-off-release"])
        self.assertEqual(set(HAND_OFF["needs"]), {"release", *(f"publish-{n}" for n in IMAGES)})
        self.assertTrue(only_on_main(HAND_OFF["if"]))
        self.assertIn("always()", HAND_OFF["if"])
        self.assertIn("needs.release.result == 'success'", HAND_OFF["if"])
        self.assertIn("!contains(needs.*.result, 'failure')", HAND_OFF["if"])
        self.assertIn("!contains(needs.*.result, 'cancelled')", HAND_OFF["if"])
        self.assertEqual(HAND_OFF["concurrency"], {"group": "images-handoff-qed", "cancel-in-progress": False})
        self.assertEqual(HAND_OFF["outputs"], {"confirmed": "${{ steps.handoff.outputs.confirmed }}"})

    def test_runs_nothing_from_the_repository(self):
        for job in (HAND_OFF, WORKFLOWS["images.yaml"]["jobs"]["preflight"]):
            uses = [s["uses"].split("@")[0] for s in steps(job) if "uses" in s]
            self.assertEqual(uses, ["actions/create-github-app-token"])
            for step in steps(job):
                self.assertNotIn("scripts/", step.get("run", ""))
            self.assertEqual(job["permissions"], {})

    def test_its_token_has_only_actions_write_on_stubbi_cloud(self):
        for job in (HAND_OFF, WORKFLOWS["images.yaml"]["jobs"]["preflight"]):
            token = steps(job)[0]["with"]
            self.assertEqual(token["owner"], "stubbi")
            self.assertEqual(token["repositories"], "cloud")
            self.assertEqual({k: v for k, v in token.items() if k.startswith("permission-")}, {"permission-actions": "write"})
            self.assertEqual(token["private-key"], "${{ secrets.DISPATCH_APP_PRIVATE_KEY }}")

    def test_dispatches_the_cloud_workflow_on_main_with_its_required_inputs(self):
        step = steps(HAND_OFF)[1]
        run = step["run"]
        self.assertIn("gh api --method POST repos/stubbi/cloud/actions/workflows/qed-release-handoff.yaml/dispatches", run)
        self.assertIn("-f ref=main ", run)
        self.assertEqual(set(re.findall(r"inputs\[(\w+)\]", run)), {"tag", "images_json"})
        self.assertEqual(step["env"]["PLANNED"], "${{ needs.release.outputs.images }}")
        self.assertEqual(step["env"]["TAG"], "${{ needs.release.outputs.tag }}")
        for name in IMAGES:
            self.assertEqual(step["env"][f"{name.upper()}_DIGESTS"], f"${{{{ needs.publish-{name}.outputs.digests }}}}")
            self.assertEqual(step["env"][f"{name.upper()}_RESULT"], f"${{{{ needs.publish-{name}.result }}}}")

    def execute(self, plan, payloads, results=None, conclusion="success"):
        fake = """\
gh() {
  case "$*" in
    *'/dispatches '*'-F return_run_details=true'*)
      printf '%s\n' "$@" >>"$FAKE_RECEIPT"
      echo 817 ;;
    'api repos/stubbi/cloud/actions/runs/817')
      printf '{"status":"completed","conclusion":"%s"}\n' "$CLOUD_CONCLUSION" ;;
    *) return 1 ;;
  esac
}
sleep() { exit 73; }
"""
        with tempfile.TemporaryDirectory() as root:
            dispatch = Path(root) / "dispatch"
            confirmed = Path(root) / "confirmed"
            env = {**os.environ, "PLANNED": plan, "TAG": "main-20261204000000-abcdef0",
                   "CLOUD_CONCLUSION": conclusion, "GITHUB_STEP_SUMMARY": os.devnull,
                   "GITHUB_OUTPUT": str(confirmed), "FAKE_RECEIPT": str(dispatch)}
            for name in IMAGES:
                value = payloads.get(name, "")
                env[f"{name.upper()}_DIGESTS"] = json.dumps(value) if isinstance(value, dict) else value
                env[f"{name.upper()}_RESULT"] = (results or {}).get(name, "success" if name in plan.split() else "skipped")
            result = subprocess.run(["bash", "-c", fake + steps(HAND_OFF)[1]["run"]],
                                    env=env, capture_output=True, text=True, timeout=10)
            lines = dispatch.read_text().splitlines() if dispatch.exists() else []
            confirmation = confirmed.read_text() if confirmed.exists() else ""
            return result, lines, confirmation

    def test_dispatches_one_complete_exact_set_and_confirms_only_success(self):
        for names in (["web"], ["web", "worker"], ["web", "verify"], IMAGES):
            digests = {n: "sha256:" + str(i) * 64 for i, n in enumerate(names, 1)}
            payloads = {n: {n: d} for n, d in digests.items()}
            for conclusion in ("success", "failure", "cancelled"):
                with self.subTest(names=names, conclusion=conclusion):
                    result, args, confirmation = self.execute(" ".join(names), payloads, conclusion=conclusion)
                    self.assertEqual(result.returncode, 0 if conclusion == "success" else 1, result.stdout + result.stderr)
                    self.assertEqual(args.count("ref=main"), 1)
                    self.assertEqual(args.count("inputs[tag]=main-20261204000000-abcdef0"), 1)
                    groups = [json.loads(a.split("=",1)[1]) for a in args if a.startswith("inputs[images_json]=")]
                    self.assertEqual(groups, [digests])
                    self.assertEqual(confirmation, "confirmed=true\n" if conclusion == "success" else "")

    def test_never_dispatches_partial_unplanned_mismatched_or_failed_release(self):
        valid = {"web": "sha256:" + "a"*64}
        worker = {"worker": "sha256:" + "b"*64}
        verify = {"verify": "sha256:" + "c"*64}
        cases = [
            ("web worker", {"web":valid}, None),
            ("web worker", {"web":valid,"worker":valid}, None),
            ("web", {"web":valid,"worker":worker}, None),
            ("web worker verify", {"web":valid,"worker":worker,"verify":verify}, {"verify":"failure"}),
            ("web worker", {"web":valid,"worker":worker}, {"worker":"cancelled"}),
            ("web", {"web":{"web":"sha256:"+"A"*64}}, None),
            ("web", {"web":{"web":"sha256:"+"a"*64,"worker":"sha256:"+"b"*64}}, None),
            ("worker", {"worker":worker}, None),
            ("web verify", {"web":valid}, None),
            ("verify web", {"web":valid,"verify":verify}, None),
            ("web web", {"web":valid}, None),
            ("web", {"web":"[]"}, None),
            ("web", {"web":'{"web":"sha256:' + "a"*64 + '","web":"sha256:' + "b"*64 + '"}'}, None),
        ]
        for plan, payloads, results in cases:
            with self.subTest(plan=plan, payloads=list(payloads), results=results):
                result, args, confirmation = self.execute(plan, payloads, results)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(args, [])
                self.assertEqual(confirmation, "")

    def test_obsolete_all_empty_outputs_neither_dispatch_nor_confirm(self):
        for plan in ("web","web worker","web verify","web worker verify"):
            result, args, confirmation = self.execute(plan, {})
            self.assertEqual(result.returncode, 0, result.stdout+result.stderr)
            self.assertEqual(args, [])
            self.assertEqual(confirmation, "")


class Publishing(unittest.TestCase):
    workflow = WORKFLOWS["images.yaml"]

    def test_only_eligible_runs_share_a_queue_until_the_release_is_recorded(self):
        # A skipped run must not displace a pending release. Both automatic
        # triggers sign github.sha, even when the CI event names another SHA.
        eligible = self.workflow["jobs"]["gate"]["if"]
        self.assertEqual(self.workflow.get("concurrency"), {
            "group": "images-release-${{ (" + eligible + ") && github.sha || github.run_id }}",
            "cancel-in-progress": False,
        })

    def test_publishes_only_from_main_after_the_gate(self):
        gate = self.workflow["jobs"]["gate"]
        self.assertTrue(only_on_main(gate["if"]))
        for name, publish in PUBLISH.items():
            self.assertEqual(publish["needs"], ["gate", "preflight", "release"])
            self.assertEqual(publish["if"], "needs.gate.outputs.publish == 'true' && "
                             f"contains(format(' {{0}} ', needs.release.outputs.images), ' {name} ')")
            self.assertEqual(publish["concurrency"], {"group": f"images-publish-{name}", "cancel-in-progress": False})
            self.assertEqual(publish["env"], {"IMAGE": name})
            runs = [s.get("run", "") for s in steps(publish)]
            first_build = next(i for i, r in enumerate(runs) if "build-image.sh" in r)
            second_gate = [s for s in steps(publish)[:first_build] if "check-merged-pr.sh" in s.get("run", "")]
            self.assertEqual(len(second_gate), 1, "the gate runs again before the build")
            self.assertEqual(second_gate[0].get("id"), "gate")
            self.assertNotIn("if", second_gate[0], "the second gate always runs")
            for step in steps(publish)[first_build:]:
                if "run" in step:
                    self.assertEqual(step.get("if"), "steps.gate.outputs.publish == 'true'", step.get("name"))

    def test_each_image_is_published_by_a_job_identical_but_for_its_name(self):
        def shape(name, job):
            job = {k: v for k, v in job.items() if k not in ("timeout-minutes",)}
            text = yaml.safe_dump(job, width=1 << 20)
            for word in (f"publish-{name}", f"qed-{name},", f"' {name} '", f"attest {name}", f"IMAGE: {name}"):
                text = text.replace(word, word.replace(name, "X"))
            return text
        shapes = {name: shape(name, job) for name, job in PUBLISH.items()}
        self.assertEqual(len(set(shapes.values())), 1, "the publish jobs differ in more than the image")

    def test_the_release_is_named_once_for_all_its_images(self):
        release = self.workflow["jobs"]["release"]
        self.assertEqual(release["needs"], "gate")
        self.assertEqual(release["if"], "needs.gate.outputs.publish == 'true'")
        self.assertEqual(release["permissions"], {"contents": "read", "actions": "read", "deployments": "read"})
        self.assertEqual(steps(release)[0]["with"]["ref"], "${{ github.sha }}")
        for publish in PUBLISH.values():
            build = next(s for s in steps(publish) if s.get("id") == "publish")
            self.assertEqual(build["env"]["TAG"], "${{ needs.release.outputs.tag }}")

    def test_the_gate_judges_the_commit_the_certificate_names(self):
        for job in ["gate", *(f"publish-{n}" for n in IMAGES)]:
            checkout = steps(self.workflow["jobs"][job])[0]
            self.assertEqual(checkout["with"]["ref"], "${{ github.sha }}")
        for job, step in gate_steps():
            self.assertEqual(step["env"]["SHA"], "${{ github.sha }}", job)
        for publish in PUBLISH.values():
            self.assertTrue(all(s.get("env", {}).get("SHA", "${{ github.sha }}") == "${{ github.sha }}" for s in steps(publish)))

    def test_the_gate_requires_every_ci_job(self):
        for file in ("images.yaml", "merge-train.yaml"):
            self.assertEqual(set(json.loads(WORKFLOWS[file]["env"]["REQUIRED_JOBS"])), ci_job_names(), file)

    def test_ci_names_the_tested_tree_only_after_every_job_passed(self):
        jobs = WORKFLOWS["ci.yaml"]["jobs"]
        tested = jobs["tested"]
        self.assertEqual(tested["name"], "tested ${{ needs.tree.outputs.tree }}")
        self.assertEqual(set(tested["needs"]), set(jobs) - {"tested"})
        self.assertEqual(tested["permissions"], {})
        tree = jobs["tree"]
        self.assertEqual(steps(tree)[0]["with"]["ref"], "${{ github.sha }}")
        self.assertIn("git rev-parse 'HEAD^{tree}'", steps(tree)[1]["run"])

    def test_ci_runs_on_every_pull_request_and_push_to_main(self):
        triggers = on(WORKFLOWS["ci.yaml"])
        self.assertEqual(set(triggers), {"pull_request", "push"})
        self.assertEqual(triggers["push"], {"branches": ["main"]})
        self.assertEqual(set(triggers["pull_request"]["types"]), {"opened", "reopened", "synchronize"})
        for trigger in triggers.values():
            self.assertFalse({"paths", "paths-ignore", "branches-ignore"} & set(trigger or {}))
        self.assertNotIn("branches", triggers["pull_request"])
        for name, job in WORKFLOWS["ci.yaml"]["jobs"].items():
            self.assertNotIn("if", job, f"a skipped {name} tests nothing")

    def test_the_gate_reads_the_paths_of_the_push_trigger(self):
        paths = on(self.workflow)["push"]["paths"]
        for job, step in gate_steps():
            self.assertEqual(step["env"]["DEPLOY_PATHS"].split(), paths, job)
            self.assertEqual(step["env"]["DEPLOY_WORKFLOW"], "images.yaml")
            self.assertEqual(step["env"]["DEPLOY_ENVIRONMENT"], "image-handoff")
        record = steps(self.workflow["jobs"]["record"])[1]
        self.assertEqual(record["env"]["DEPLOY_ENVIRONMENT"], "image-handoff")
        for script in ("build-image.sh", "smoke-image.sh", "sign-image.sh", "check-merged-pr.sh"):
            self.assertIn(f"scripts/{script}", paths)

    def test_each_image_is_pushed_smoke_tested_and_signed_before_it_is_handed_off(self):
        for publish in PUBLISH.values():
            run = next(s["run"] for s in steps(publish) if s.get("id") == "publish")
            order = [run.index(f"scripts/{s}") for s in ("build-image.sh", "smoke-image.sh", "sign-image.sh")]
            self.assertEqual(order, sorted(order))
            self.assertIn('"$TAG" push', run)
            self.assertIn('"$image@$digest"', run.split("smoke-image.sh", 1)[1].split("\n", 1)[0])
            self.assertLess(order[-1], run.index("digests=$digests"))
            self.assertEqual(publish["outputs"]["digests"], "${{ steps.publish.outputs.digests }}")

    def test_signing_checks_the_identity_and_commit_stubbi_cloud_requires(self):
        script = ROOT / "scripts" / "sign-image.sh"
        lines = commands(script)
        self.assertIn(f"IDENTITY={IDENTITY}", lines)
        self.assertRegex(IDENTITY, CLOUD_IDENTITY)
        self.assertTrue((WORKFLOW_DIR / "images.yaml").exists())
        sequence = ["cosign sign --yes", "cosign verify ", "syft scan", "cosign attest --yes --type spdxjson", "cosign verify-attestation"]
        positions = [next(i for i, line in enumerate(lines) if s in line) for s in sequence]
        self.assertEqual(positions, sorted(positions))
        text = "\n".join(lines)
        for flag in ('--certificate-identity "$IDENTITY"', '--certificate-github-workflow-sha "$commit"', "--certificate-github-workflow-ref refs/heads/main"):
            self.assertIn(flag, text)
        for verify in (lines[positions[1]], lines[positions[4]]):
            self.assertIn('"${expected[@]}"', verify)

    def test_every_image_is_built_by_ci_and_published(self):
        dockerfiles = {p.parent.name for p in (ROOT / "deploy").glob("*/Dockerfile")} - {"environment"}
        self.assertEqual(set(self.workflow["env"]["IMAGES"].split()), dockerfiles)
        self.assertEqual(set(WORKFLOWS["ci.yaml"]["jobs"]["image"]["strategy"]["matrix"]["image"]), dockerfiles)
        smoke = (ROOT / "scripts" / "smoke-image.sh").read_text()
        for name in dockerfiles:
            self.assertRegex(smoke, rf"\n{name}\) binaries=", name)

    def test_fast_image_compression_only_applies_to_local_loads(self):
        script = (ROOT / "scripts" / "build-image.sh").read_text()
        load, push = script.split('if [[ "$mode" == load ]]; then\n', 1)[1].split("\nfi\n", 1)
        self.assertIn("type=docker,compression=gzip,compression-level=1", load)
        self.assertIn('type=image,name=$image:$tag,push=true,rewrite-timestamp=true', push)
        self.assertNotIn("compression", push)

    def test_each_publish_job_builds_its_image_only_when_the_release_chose_it(self):
        for name, job in PUBLISH.items():
            publish = steps(job)
            chooser = [i for i, s in enumerate(publish) if "scripts/release-images.sh" in s.get("run", "")]
            builder = [i for i, s in enumerate(publish) if s.get("id") == "publish"]
            self.assertEqual(len(chooser), 1)
            self.assertLess(chooser[0], builder[0])
            choose, build = publish[chooser[0]], publish[builder[0]]
            self.assertEqual(choose.get("id"), "images")
            self.assertEqual(choose.get("if"), "steps.gate.outputs.publish == 'true'")
            self.assertEqual(choose["env"]["SHA"], "${{ github.sha }}")
            self.assertEqual(choose["env"]["DEPLOY_WORKFLOW"], "images.yaml")
            self.assertEqual(choose["env"]["DEPLOY_ENVIRONMENT"], "image-handoff")
            self.assertEqual(build["env"]["RELEASE_IMAGES"], "${{ steps.images.outputs.images }}")
            self.assertIn("for name in $RELEASE_IMAGES; do", build["run"])
            self.assertIn('[[ "$name" == "$IMAGE" ]] || continue', build["run"])
            self.assertNotIn("$IMAGES", build["run"])
        release = steps(self.workflow["jobs"]["release"])
        chosen = next(s for s in release if s.get("id") == "images")
        self.assertEqual(chosen["run"], 'scripts/release-images.sh "$SHA"')

    def test_the_record_says_success_only_when_every_job_of_the_release_succeeded_or_skipped(self):
        record = self.workflow["jobs"]["record"]
        self.assertEqual(set(record["needs"]), {"release", *(f"publish-{n}" for n in IMAGES), "hand-off-release"})
        state = next(s for s in steps(record) if "record-deploy.sh" in s.get("run", ""))["env"]["STATE"]
        self.assertEqual(state, "${{ !contains(needs.*.result, 'failure') && !contains(needs.*.result, 'cancelled') && (needs.release.outputs.images == '' || (needs.hand-off-release.result == 'success' && needs.hand-off-release.outputs.confirmed == 'true')) && 'success' || 'failure' }}")
        self.assertIn("needs.release.outputs.images == ''", record["if"], "a release that chose nothing is recorded")
        for name in IMAGES:
            self.assertIn(f"needs.publish-{name}.outputs.digests != '{{}}'", record["if"])

    def test_an_image_with_inputs_of_its_own_is_published_only_when_they_change(self):
        push = on(self.workflow)["push"]["paths"]
        images = self.workflow["env"]["IMAGES"].split()
        for name, (variable, required, compiled_markdown) in OWN_INPUTS.items():
            self.assertIn(name, images)
            self.assertEqual(variable, f"{name.upper()}_PATHS")
            paths = self.workflow["env"][variable].split()
            self.assertLessEqual(required, set(paths), name)
            self.assertEqual(paths[-1 - len(compiled_markdown)], "!**/*.md", name)
            self.assertEqual(paths[len(paths) - len(compiled_markdown):], compiled_markdown, name)
            # A change to one of its inputs must start the workflow at all.
            for path in paths:
                if not path.startswith("!"):
                    examples = [path.replace("**", "a/b").replace("*", "a")]
                    if path in compiled_markdown:
                        examples.append(path.replace("**", "a/b.md"))
                    for example in examples:
                        self.assertTrue(filtered_in(push, example), f"{name}: {example} does not start the workflow")
            others = ["crates/**", "crates/qed-web/**", "web/**", "deploy/**"]
            if name != "worker":
                others.append("crates/qed-worker/**")
            for other in others:
                self.assertNotIn(other, paths, f"{name}: {other} is not an input of the image alone")

    def test_the_verifier_inputs_leave_out_only_code_it_builds_without(self):
        paths = self.workflow["env"]["VERIFY_PATHS"].split()
        self.assertEqual(WORKFLOWS["ci.yaml"]["env"]["VERIFY_PATHS"], self.workflow["env"]["VERIFY_PATHS"],
                         "CI and Images read the same verify inputs")
        left_out = [p for p in paths if p.startswith("!crates/")]
        modules = [re.fullmatch(r"!crates/qed-core/src/([a-z_]+)/\*\*", p) for p in left_out]
        self.assertTrue(all(modules), left_out)
        modules = {m.group(1) for m in modules}
        self.assertEqual(modules, {"db", "read"})
        # Each module left out compiles only with qed-core's feature `db`, which qed-verify does not
        # turn on: a module the verifier builds cannot use them, or its image build fails.
        lib = (ROOT / "crates/qed-core/src/lib.rs").read_text()
        self.assertEqual(set(re.findall(r'#\[cfg\(feature = "db"\)\]\npub mod ([a-z_]+);', lib)), modules)
        for module in modules:
            self.assertEqual(len(re.findall(rf"^\s*(pub )?mod {module}\b", lib, re.M)), 1, module)
        core = tomllib.loads((ROOT / "crates/qed-core/Cargo.toml").read_text())
        self.assertEqual(core["features"]["db"], ["dep:sqlx", "dep:libc"])
        self.assertTrue(core["dependencies"]["libc"]["optional"])
        self.assertIn("db", core["features"]["default"])
        self.assertTrue(core["dependencies"]["sqlx"]["optional"])
        for feature, enables in core["features"].items():
            if feature not in ("db", "default"):
                self.assertNotIn("db", enables, feature)
        verify = tomllib.loads((ROOT / "crates/qed-verify/Cargo.toml").read_text())
        for section in ("dependencies", "build-dependencies"):
            dependency = verify.get(section, {}).get("qed-core")
            if dependency is not None:
                self.assertIs(dependency.get("default-features"), False, section)
                self.assertNotIn("db", dependency.get("features", []), section)
                self.assertNotIn("workspace", dependency, "a workspace dependency keeps its default features")
        source = tomllib.loads((ROOT / "crates/qed-source/Cargo.toml").read_text())
        self.assertNotIn("qed-core", source.get("dependencies", {}))
        # The image builds qed-verify alone, so no other crate unifies `db` into its qed-core.
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        builds = re.findall(r"cargo build [^;\n]*", dockerfile)
        self.assertEqual(builds, ["cargo build --locked --release -p qed-verify"])
        # The migrations leave the inputs because only the database code embeds them.
        self.assertNotIn("migrations/**", paths)
        for path in (ROOT / "crates/qed-core/src").rglob("*.rs"):
            if "sqlx" in path.read_text():
                self.assertIn(path.relative_to(ROOT / "crates/qed-core/src").parts[0], modules, path)

    def test_verifier_workspace_dependencies_are_covered_by_the_rebuild_filter(self):
        # Adding another dependency can change the image without triggering a rebuild.
        dependencies = {
            "qed-verify": {"qed-core", "qed-learn", "qed-source"},
            "qed-core": {"qed-learn", "qed-source"},
            "qed-learn": set(),
            "qed-source": set(),
        }
        for crate, allowed in dependencies.items():
            manifest = tomllib.loads((ROOT / "crates" / crate / "Cargo.toml").read_text())
            sections = [manifest.get("dependencies", {}), manifest.get("build-dependencies", {})]
            local = {d for s in sections for d in s if d.startswith("qed-")}
            self.assertLessEqual(local, allowed, crate)
            self.assertFalse((ROOT / "crates" / crate / "build.rs").exists(), crate)


class SetUpFailures(unittest.TestCase):
    """CI on main that failed in GitHub's set-up of its jobs is rerun once (scripts/rerun-ci.sh)."""

    workflow = WORKFLOWS["images.yaml"]

    def test_only_the_rerun_job_may_rerun_ci_and_only_when_the_gate_asks(self):
        writers = [(file, name) for file, name, job in jobs() if job["permissions"].get("actions") == "write"]
        self.assertEqual(writers, [("images.yaml", "rerun-ci")])
        job = self.workflow["jobs"]["rerun-ci"]
        self.assertEqual(job["needs"], "gate")
        self.assertTrue(only_on_main(job["if"]))
        self.assertIn("needs.gate.outputs.rerun != ''", job["if"])
        self.assertEqual(job["permissions"], {"contents": "read", "actions": "write"})
        self.assertNotIn("environment", job)
        checkout, rerun = steps(job)
        self.assertEqual(checkout["with"]["ref"], "${{ github.sha }}")
        self.assertEqual(rerun["env"], {"GH_TOKEN": "${{ github.token }}", "RUN": "${{ needs.gate.outputs.rerun }}",
                                        "SHA": "${{ github.sha }}"})
        self.assertEqual(rerun["run"], 'scripts/rerun-ci.sh "$RUN" "$SHA"')
        self.assertEqual(self.workflow["jobs"]["gate"]["outputs"]["rerun"], "${{ steps.gate.outputs.rerun }}")

    def test_only_the_first_gate_asks_for_a_rerun(self):
        # The second gate of a publish job, and the gates of the other releases, fail and say how.
        asking = [job for job, step in gate_steps() if step["env"].get("RERUN_SETUP_FAILURES") == "true"]
        self.assertEqual(asking, ["gate"])
        for file, name, job in jobs():
            if (file, name) != ("images.yaml", "gate"):
                for step in steps(job):
                    self.assertNotIn("RERUN_SETUP_FAILURES", step.get("env", {}), f"{file} {name}")

    def test_the_rerun_waits_for_the_slowest_ci_job_within_its_timeout(self):
        script = (ROOT / "scripts" / "rerun-ci.sh").read_text()
        wait = int(re.search(r'^wait="\$\{RERUN_WAIT_SECONDS:-([0-9]+)\}"$', script, re.M)[1]) / 60
        ci = WORKFLOWS["ci.yaml"]["jobs"]
        longest = max(max(map(int, re.findall(r"[0-9]+", str(job["timeout-minutes"])))) for job in ci.values())
        self.assertGreaterEqual(wait, longest + ci["tested"]["timeout-minutes"])
        self.assertLess(wait, self.workflow["jobs"]["rerun-ci"]["timeout-minutes"])


# The Dockerfile frontend, from its copy in ghcr.io/stubbi/qed-mirror (scripts/ci/mirrored-images.txt).
SYNTAX = r"^# syntax=ghcr\.io/stubbi/qed-mirror/docker/dockerfile:[0-9.]+@sha256:[0-9a-f]{64}$"


class Dockerfiles(unittest.TestCase):
    # The data-only library is built and signed in its separate workflow.
    files = sorted(p for p in (ROOT / "deploy").glob("*/Dockerfile") if p.parent.name != "environment")

    def test_bases_are_pinned_by_digest(self):
        for path in self.files:
            lines = path.read_text().splitlines()
            self.assertRegex(lines[0], SYNTAX, path)
            stages = set()
            for line in lines:
                match = re.match(r"^FROM\s+(\S+)(?:\s+AS\s+(\S+))?", line)
                if match:
                    base, stage = match.groups()
                    if base not in stages:
                        self.assertRegex(base, r"@sha256:[0-9a-f]{64}$", f"{path}: {line}")
                    stages.add(stage)

    def test_library_image_builds_offline_and_contains_no_runtime(self):
        path = ROOT / "deploy/environment/Dockerfile"
        text = path.read_text()
        self.assertRegex(text.splitlines()[0], SYNTAX)
        self.assertIn("FROM ${QED_VERIFY_IMAGE} AS library", text)
        self.assertLess(text.index("RUN /bin/sh /recipe/fetch.sh"), text.index("RUN --network=none /bin/sh /recipe/build.sh"))
        final = text[text.index("FROM scratch"):]
        self.assertNotRegex(final, r"(?m)^(RUN|ENTRYPOINT|CMD|ADD) ")
        self.assertIn("COPY --from=library /opt/env/", final)

    def test_the_image_runs_as_uid_65532_on_a_base_without_a_shell(self):
        for path in self.files:
            text = path.read_text()
            final = text[text.rindex("\nFROM ") :]
            users = re.findall(r"^USER\s+(\S+)", final, re.M)
            if path.parent.name in RUNTIMES:
                continue
            self.assertIn("FROM ghcr.io/stubbi/qed-mirror/distroless/", final, path)
            self.assertEqual(users[-1:], ["65532:65532"], path)

    def test_a_departure_from_the_runtime_rule_is_recorded_and_runs_as_its_user(self):
        smoke = (ROOT / "scripts" / "smoke-image.sh").read_text()
        for name, (user, decision) in RUNTIMES.items():
            text = (ROOT / "deploy" / name / "Dockerfile").read_text()
            final = text[text.rindex("\nFROM ") :]
            self.assertEqual(re.findall(r"^USER\s+(\S+)", final, re.M)[-1:], [user], name)
            self.assertNotIn(user.split(":")[0], ("0", "root"), name)
            record = (ROOT / decision).read_text()
            self.assertIn(f"`{user}`", record, decision)
            self.assertIn(f"deploy/{name}/Dockerfile", record, decision)
            self.assertRegex(smoke, rf"\n{name}\) binaries=\([^)]*\); user={user};", name)

    def test_the_build_uses_the_lock_file_and_names_its_commit(self):
        for path in self.files:
            text = path.read_text()
            self.assertIn("cargo build --locked", text, path)
            for arg in ("ARG QED_COMMIT", "ARG QED_TAG"):
                self.assertIn(arg, text, path)

    def test_ci_tests_with_the_compiler_the_images_use(self):
        version = WORKFLOWS["ci.yaml"]["env"]["RUST_VERSION"]
        for path in self.files:
            self.assertIn(f"/rust:{version}-", path.read_text(), path)

    def test_local_builds_use_the_compiler_ci_uses(self):
        toolchain = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]
        self.assertEqual(toolchain["channel"], WORKFLOWS["ci.yaml"]["env"]["RUST_VERSION"])
        self.assertLessEqual({"rustfmt", "clippy"}, set(toolchain["components"]))


class Tools(unittest.TestCase):
    def test_every_tool_is_pinned_by_version_and_checksum(self):
        text = (ROOT / "scripts" / "install-ci-tools.sh").read_text()
        versions = re.findall(r"^([A-Z_]+)=([0-9][0-9.]*)$", text, re.M)
        self.assertGreaterEqual(len(versions), 7)
        for name, _ in versions:
            self.assertRegex(text, rf"\n{name}_SHA256=[0-9a-f]{{64}}\n", name)
            self.assertIn(f'"${name}_SHA256"', text, f"{name} is checked")
        self.assertRegex(text, r"\nBUILDKIT_IMAGE=ghcr\.io/stubbi/qed-mirror/moby/buildkit:v[0-9.]+@sha256:[0-9a-f]{64}\n")
        fetch = text[text.index("fetch() {") : text.index("\n}\n", text.index("fetch() {"))]
        self.assertRegex(fetch, r'echo "\$3  \$work/\$1" \| sha256sum --check --quiet - \|\| \{\n\s+echo "FAIL')
        requirements = (ROOT / "scripts" / "ci" / "requirements.txt").read_text()
        packages = re.findall(r"^([a-z0-9-]+)==\S+ \\\n((?:\s+--hash=sha256:[0-9a-f]{64}(?: \\)?\n)+)", requirements, re.M)
        self.assertEqual({p for p, _ in packages}, {"pyyaml", "zizmor"})
        self.assertIn("--require-hashes", text)

    def test_the_batch_sandbox_tests_use_the_verifier_images_bubblewrap(self):
        script = (ROOT / "scripts" / "install-ci-tools.sh").read_text()
        dockerfile = (ROOT / "deploy" / "verify" / "Dockerfile").read_text()
        for name in ("BUBBLEWRAP_VERSION", "BUBBLEWRAP_SHA256", "DEBIAN_SNAPSHOT"):
            pinned = re.search(rf"^ARG {name}=(\S+)$", dockerfile, re.M)
            installed = re.search(rf"^{name}=(\S+)$", script, re.M)
            self.assertIsNotNone(pinned, name)
            self.assertIsNotNone(installed, name)
            self.assertEqual(installed[1], pinned[1], name)
        self.assertRegex(dockerfile, r"\nARG BUBBLEWRAP_SHA256=[0-9a-f]{64}\n")
        install = script[script.index("  bubblewrap)\n") : script.index("\n    ;;\n", script.index("  bubblewrap)\n"))]
        self.assertIn("https://snapshot.debian.org/archive/debian/$DEBIAN_SNAPSHOT/pool/main/b/bubblewrap/"
                      "bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb", install)
        self.assertIn('"$BUBBLEWRAP_SHA256"', install)
        self.assertIn('sudo dpkg -i "$work/bubblewrap.deb"', install)
        self.assertIn('echo "${BUBBLEWRAP_SHA256}  bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb" | sha256sum -c -',
                      dockerfile)

    def test_bubblewrap_installs_only_on_a_ci_runner(self):
        # It runs sudo dpkg and may load an unconfined AppArmor profile for /usr/bin/bwrap.
        with tempfile.TemporaryDirectory() as tmp:
            fakes = Path(tmp) / "bin"
            fakes.mkdir()
            calls = Path(tmp) / "calls"
            for name in ("sudo", "curl", "dpkg", "apparmor_parser"):
                fake = fakes / name
                fake.write_text(f'#!/bin/sh\necho {name} "$@" >>"{calls}"\nexit 1\n')
                fake.chmod(0o755)
            env = {k: v for k, v in os.environ.items() if k != "GITHUB_ACTIONS"}
            env.update(PATH=f"{fakes}:{os.environ['PATH']}", TOOLS_DIR=str(Path(tmp) / "tools"))
            result = subprocess.run(["bash", "scripts/install-ci-tools.sh", "bubblewrap"], cwd=ROOT, env=env,
                                    capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("only on a GitHub Actions runner", result.stderr)
            self.assertFalse(calls.exists(), calls.read_text() if calls.exists() else "")

    def test_bubblewrap_is_installed_in_the_final_stage_only(self):
        # The stages before it build the kernels and qed-modcheck, whose SHA-256 key the library
        # replay (docs/decisions/0048-library-environment-replay.md).
        dockerfile = (ROOT / "deploy" / "verify" / "Dockerfile").read_text()
        final = dockerfile.rindex("\nFROM ")
        self.assertNotIn("bubblewrap", dockerfile[:final].lower())
        self.assertNotIn("bwrap", dockerfile[:final].lower())
        self.assertIn('dpkg -i "bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb"', dockerfile[final:])

    def test_ci_requires_the_batch_sandbox_tests_as_a_user_other_than_root(self):
        steps = WORKFLOWS["ci.yaml"]["jobs"]["rust-checks"]["steps"]
        runs = [step.get("run", "") for step in steps]
        install = runs.index("scripts/install-ci-tools.sh bubblewrap")
        tests = [i for i, run in enumerate(runs) if "cargo test -p qed-verify --test batch --locked" in run]
        self.assertEqual(len(tests), 1)
        step = steps[tests[0]]
        self.assertLess(install, tests[0])
        self.assertEqual(step.get("env", {}).get("QED_REQUIRE_SANDBOX_TESTS"), "1")
        lines = step["run"].splitlines()
        self.assertEqual(lines[0], '[[ "$(id -u)" != 0 ]]')
        test_line = next(line for line in lines if "cargo test" in line)
        self.assertNotIn("sudo", test_line)
        root = re.search(r"QED_BATCH_TEST_ROOT=(\S+) cargo test", test_line)
        self.assertIsNotNone(root, "the batch root is outside the directories every sandbox covers")
        self.assertFalse(root[1].startswith(("/home", "/root", "/tmp", "/run", "/var/tmp")), root[1])

    def test_workflows_install_nothing_unpinned(self):
        for file in WORKFLOWS:
            text = (WORKFLOW_DIR / file).read_text()
            for pattern in (r"curl[^\n]*\|\s*(ba)?sh", r"pip3? install", r"cargo install", r"go install", r"npm install", r"apt-get install"):
                self.assertNotRegex(text, pattern, file)


class MergeTrain(unittest.TestCase):
    workflow = WORKFLOWS["merge-train.yaml"]

    def test_runs_mains_script_and_never_the_pull_requests_code(self):
        job = self.workflow["jobs"]["train"]
        self.assertTrue(only_on_main(job["if"]))
        checkout = steps(job)[0]
        self.assertEqual(checkout["with"]["ref"], "main")

    def test_no_workflow_listens_to_pull_request_target(self):
        # GitHub blocks it in public repositories unless an Actions event policy allows it: every
        # run of the train it started ended in startup_failure, and a `ship` label started nothing.
        for file, workflow in WORKFLOWS.items():
            self.assertNotIn("pull_request_target", on(workflow), file)

    # Every change that can let the train merge a pull request, take one off, or show a conflict,
    # the workflow whose event sees it, and the event. The schedule used to find these every ten
    # minutes; now it only catches up after an event GitHub dropped.
    STARTS = {
        "a pull request is labelled ship": ("ship-label.yaml", "pull_request", "labeled"),
        "a ship pull request is marked ready (the train skips drafts)":
            ("ship-label.yaml", "pull_request", "ready_for_review"),
        "a ship pull request gets a new head": ("ci.yaml", "pull_request", "synchronize"),
        "CI finishes on a head, green or not": ("merge-train.yaml", "workflow_run", "completed"),
        "main moves: a merge, or a conflict appears or goes": ("merge-train.yaml", "push", "main"),
    }

    def test_every_change_of_state_starts_the_train(self):
        wakes = set(on(self.workflow)["workflow_run"]["workflows"])
        for change, (file, event, kind) in self.STARTS.items():
            workflow = WORKFLOWS[file]
            triggers = on(workflow)
            self.assertIn(event, triggers, change)
            spec = triggers[event] or {}
            if event == "push":
                self.assertIn(kind, spec["branches"], change)
            else:
                self.assertIn(kind, spec["types"], change)
            if file != "merge-train.yaml":
                self.assertIn(workflow["name"], wakes, change)

    def test_the_ship_label_relay_only_wakes_the_train(self):
        # It runs the pull request's copy of its workflow: no token, no secret, no code.
        relay = WORKFLOWS["ship-label.yaml"]
        self.assertEqual(set(on(relay)), {"pull_request"})
        self.assertEqual(relay["permissions"], {})
        ((name, job),) = relay["jobs"].items()
        self.assertEqual(job["permissions"], {})
        self.assertNotIn("environment", job)
        self.assertIsNone(SECRET.search(json.dumps(relay)))
        for step in steps(job):
            self.assertNotIn("uses", step, f"ship-label.yaml {name}")
            self.assertNotIn("${{", step.get("run", ""), f"ship-label.yaml {name}")
        # It succeeds only for `ship`, and the train runs after a Ship label run only when it did.
        condition = expression(job["if"])
        self.assertIn("github.event.label.name == 'ship'", condition)
        self.assertIn("contains(github.event.pull_request.labels.*.name, 'ship')", condition)
        train = expression(self.workflow["jobs"]["train"]["if"])
        self.assertIn(f"github.event.workflow_run.name != '{relay['name']}' || "
                      "github.event.workflow_run.conclusion == 'success'", train)

    def test_a_skipped_run_cannot_cancel_a_waiting_step(self):
        # GitHub cancels the waiting member of a group for a newer one. On the workflow, a run whose
        # job is then skipped would drop a step that was waiting.
        self.assertNotIn("concurrency", self.workflow)
        self.assertEqual(self.workflow["jobs"]["train"]["concurrency"],
                         {"group": "merge-train", "cancel-in-progress": False})

    def test_every_check_on_a_pull_request_wakes_the_train(self):
        # A workflow that checks a pull request must wake the train when it finishes.
        on_pull_requests = {
            workflow["name"] for workflow in WORKFLOWS.values() if "pull_request" in on(workflow)
        }
        self.assertIn("CI", on_pull_requests)
        self.assertEqual(set(on(self.workflow)["workflow_run"]["workflows"]), on_pull_requests)

    def test_the_schedule_only_catches_up(self):
        crons = [entry["cron"] for entry in on(self.workflow)["schedule"]]
        self.assertEqual(len(crons), 1)
        minute, hour = crons[0].split()[:2]
        self.assertRegex(minute, r"^[0-9]+$", "at most once an hour")

    def test_token_is_scoped_to_this_repository(self):
        token = steps(self.workflow["jobs"]["train"])[1]["with"]
        self.assertNotIn("owner", token)
        self.assertNotIn("repositories", token)


class ProductionCheck(unittest.TestCase):
    def test_monitor_changes_run_on_main(self):
        trigger = on(WORKFLOWS["production-check.yaml"])["push"]
        self.assertEqual(trigger["branches"], ["main"])
        self.assertEqual(
            set(trigger["paths"]),
            {
                ".github/workflows/production-check.yaml",
                "scripts/check-production.sh",
                "scripts/check-log-head.py",
                "scripts/production-log-key.pub",
                "scripts/last-deploy.sh",
                "scripts/workflow-runs.sh",
            },
        )

    def test_runs_on_a_schedule_with_a_stated_limit(self):
        workflow = WORKFLOWS["production-check.yaml"]
        self.assertTrue(on(workflow)["schedule"])
        env = steps(workflow["jobs"]["check"])[1]["env"]
        self.assertIn(env["QED_PRODUCTION"], ("held", "live"))
        self.assertRegex(env["LAG_MINUTES"], r"^[0-9]+$")


class Helpers(unittest.TestCase):
    def test_only_on_main(self):
        self.assertTrue(only_on_main("github.ref == 'refs/heads/main'"))
        self.assertTrue(only_on_main("${{ github.ref == 'refs/heads/main' && (a || b) }}"))
        for condition in (
            None,
            "always()",
            "github.ref == 'refs/heads/main' || github.event_name == 'pull_request'",
            "github.ref == 'refs/heads/main' && a || b",
            "github.event_name == 'push' && github.ref == 'refs/heads/main'",
            "github.ref == 'refs/heads/main-not'",
        ):
            self.assertFalse(only_on_main(condition), condition)

    def test_the_secret_pattern_finds_every_spelling(self):
        for text in ("secrets.X", "secrets[ 'X' ]", 'secrets["X"]', "toJSON(secrets)", "secrets: inherit"):
            self.assertTrue(SECRET.search(text), text)


if __name__ == "__main__":
    unittest.main()
