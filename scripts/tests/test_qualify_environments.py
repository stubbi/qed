"""scripts/qualify-environments.sh qualifies each added or changed core environment in the image.

Docker is a stand-in: it builds no binary, and answers for the Init replay and the corpora as the
image would, from the environment files of the scratch repository.
"""

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

from support import ROOT

ENVS = "deploy/verify/environments"

FAKE_DOCKER = r"""#!/usr/bin/env bash
set -euo pipefail
echo "$*" >>"$CALLS"
[[ "$1" == run ]] || { echo "unexpected docker $*" >&2; exit 64; }
if [[ "$*" == *'cargo test'* ]]; then
  [[ "$*" == *' --locked -p qed-verify --test attacks --test statements --no-run '* ]] || exit 64
  echo '{"reason":"compiler-artifact","target":{"name":"attacks"},"profile":{"test":true},"executable":"/target/debug/deps/attacks-1"}'
  echo '{"reason":"compiler-artifact","target":{"name":"statements"},"profile":{"test":true},"executable":"/target/debug/deps/statements-2"}'
  exit 0
fi
[[ "$*" == *'--network none'* && "$*" == *'--read-only'* ]] || exit 64
file="${*: -1}"
if [[ "$*" == *'--entrypoint /usr/bin/bwrap'* ]]; then
  [[ "$*" == *'--user 0:0'* && "$*" == *'--cap-add SYS_ADMIN'* && "${NO_BWRAP:-}" != 1 ]] || exit 1
  exit 0
fi
if [[ "$*" == *'--entrypoint /bin/sh'* ]]; then
  [[ "$*" == *'--user 65534:65534'* && "$*" == *'--cap-drop ALL'* && "$*" != *'SYS_ADMIN'* ]] || exit 64
  env="${file##*/env-}"; env="${env%.json}"
  echo "replay log of $env" >&2
  jq --arg env "$env" --arg reject "${REJECT:-}" --arg missing "${MISSING:-}" '
    [.kernels[] | select("\($env):\(.name)" != $missing)
      | {name: "kernel:\(.name)", kind: "kernel", counts: .counts, wall_ms: 61000, cpu_ms: 60000,
         peak_memory_bytes: 600000000,
         verdict: (if "\($env):\(.name)" == $reject then "rejected" else "ok" end), outputs: {}}] as $k
    | {result: (if any($k[]; .verdict != "ok") then "fail" else "pass" end),
       steps: ([{name: "export:environment", kind: "export", counts: true, wall_ms: 9000, cpu_ms: 8000,
                 peak_memory_bytes: 1, verdict: "ok", outputs: {export_sha256: "e"}}] + $k)}' \
    "$ENVS/env-$env.json" >"$WORK/replay-$env.json"
  cat "$WORK/replay-$env.json"
  [[ "$(jq -r .result "$WORK/replay-$env.json")" == pass ]] || exit 1
  [[ "${EXIT_AFTER_RECORD:-}" != "$env" ]] || exit 3
  exit 0
fi
env="$(sed -n 's/.*QED_TEST_ENV=\/opt\/qed\/environments\/env-\([^ ]*\)\.json.*/\1/p' <<<"$*")"
[[ -n "$env" && "$*" == *'--test-threads=1'* && "$*" == *'--workdir /src/crates/qed-verify'* ]] || exit 64
# Without root and CAP_SYS_ADMIN the corpora would run without bubblewrap; only the attacks named
# exactly run so.
[[ "$*" == *'--user 0:0'* && "$*" == *'--cap-add SYS_ADMIN'* ]] || [[ "$*" == *' --exact '* ]] ||
  { echo "test result: FAILED. no sandbox"; exit 101; }
if [[ "$*" == *'/target/debug/deps/attacks-1'* && "$*" != *' --exact '* && "${FAIL_ATTACKS:-}" == "$env" ]]; then
  echo "test n01 ... FAILED"; echo "test result: FAILED. 59 passed; 1 failed"; exit 101
fi
if [[ "$*" == *' --exact '* ]]; then
  [[ "${RENAMED:-}" == 1 ]] && { echo "test result: ok. 0 passed; 0 failed"; exit 0; }
  echo "test result: ok. 1 passed; 0 failed"; exit 0
fi
echo "test result: ok. 60 passed; 0 failed"
"""


def environment(version, kernels=("lean-default", "nanoda")):
    return json.dumps({"id": f"v{version}-core", "kernels": [{"name": k, "counts": True} for k in kernels]})


class QualifyEnvironments(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.repo = self.dir / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        shutil.copy(ROOT / "scripts/qualify-environments.sh", self.repo / "scripts")
        (self.repo / "deploy/verify").mkdir(parents=True)
        shutil.copy(ROOT / "deploy/verify/Dockerfile", self.repo / "deploy/verify/Dockerfile")
        (self.dir / "bin").mkdir()
        docker = self.dir / "bin" / "docker"
        docker.write_text(FAKE_DOCKER)
        docker.chmod(0o755)
        self.calls = self.dir / "calls"
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.com")
        self.git("config", "user.name", "test")
        self.base = self.commit({"4.36.0": environment("4.36.0")})

    def tearDown(self):
        self.tmp.cleanup()

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.repo, check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, envs, remove=()):
        for version, text in envs.items():
            path = self.repo / ENVS / f"env-v{version}-core.json"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        for version in remove:
            (self.repo / ENVS / f"env-v{version}-core.json").unlink()
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", "change")
        return self.git("rev-parse", "HEAD")

    def qualify(self, base, head, **env):
        self.calls.write_text("")
        return subprocess.run(
            ["bash", "scripts/qualify-environments.sh", "qed-verify:test", base, head],
            cwd=self.repo,
            env={**os.environ, "PATH": f"{self.dir / 'bin'}:{os.environ['PATH']}", "CALLS": str(self.calls),
                 "ENVS": str(self.repo / ENVS), "WORK": str(self.dir), **env},
            capture_output=True, text=True, timeout=60,
        )

    def qualified(self):
        return sorted({line.split("QED_TEST_ENV=/opt/qed/environments/env-")[1].split(".json")[0]
                       for line in self.calls.read_text().splitlines() if "QED_TEST_ENV=" in line})

    def test_qualifies_each_added_or_changed_core_environment_and_shows_its_kernels(self):
        head = self.commit({"4.35.0": environment("4.35.0"), "4.37.1": environment("4.37.1")})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.qualified(), ["v4.35.0-core", "v4.37.1-core"])
        for env in ("v4.35.0-core", "v4.37.1-core"):
            self.assertIn(f"{env} Init kernel:nanoda: ok, counts true, 61 s wall, 60 s CPU, 572 MiB, {{}}", result.stdout)
            self.assertIn(f"replay log of {env}", result.stdout)
            self.assertIn(f"{env} test result: ok. 60 passed; 0 failed", result.stdout)
        calls = self.calls.read_text()
        self.assertIn("--user 0:0", next(c for c in calls.splitlines() if "--skip=n10_dependency_adds_false" in c))
        self.assertIn("--user 65534:65534",
                      next(c for c in calls.splitlines() if c.endswith("--exact n10_dependency_adds_false")))
        edited = self.commit({"4.36.0": environment("4.36.0", ("lean-default", "nanoda", "con-ron"))})
        result = self.qualify(head, edited)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.qualified(), ["v4.36.0-core"])

    def test_qualifies_nothing_when_no_core_environment_was_added_or_changed(self):
        removed = self.commit({}, remove=("4.36.0",))
        result = self.qualify(self.base, removed)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("nothing to qualify", result.stdout)
        self.assertEqual(self.calls.read_text(), "")

    def test_qualifies_every_core_environment_without_a_base_commit(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify("0" * 40, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.qualified(), ["v4.35.0-core", "v4.36.0-core"])

    def test_a_kernel_that_rejects_init_fails_the_qualification(self):
        head = self.commit({"4.35.0": environment("4.35.0"), "4.37.1": environment("4.37.1")})
        result = self.qualify(self.base, head, REJECT="v4.37.1-core:nanoda")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.37.1-core", result.stderr)
        self.assertIn("v4.37.1-core Init kernel:nanoda: rejected", result.stdout)

    def test_a_kernel_that_did_not_run_fails_the_qualification(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head, MISSING="v4.35.0-core:nanoda")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.35.0-core", result.stderr)

    def test_a_replay_that_exits_with_an_error_fails_the_qualification_whatever_it_printed(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head, EXIT_AFTER_RECORD="v4.35.0-core")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.35.0-core", result.stderr)

    def test_stops_before_the_corpora_when_bubblewrap_does_not_start(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head, NO_BWRAP="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bubblewrap does not start a sandbox in qed-verify:test", result.stderr)
        self.assertNotIn("QED_TEST_ENV=", self.calls.read_text())

    def test_an_unsandboxed_attack_that_matches_no_test_fails_the_qualification(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head, RENAMED="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.35.0-core", result.stderr)

    def test_a_failed_attack_fails_the_qualification_with_its_log(self):
        head = self.commit({"4.35.0": environment("4.35.0"), "4.37.1": environment("4.37.1")})
        result = self.qualify(self.base, head, FAIL_ATTACKS="v4.35.0-core")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.35.0-core", result.stderr)
        self.assertNotIn("v4.37.1-core", result.stderr)
        self.assertIn("test n01 ... FAILED", result.stdout)

    def test_ci_qualifies_in_the_verify_image_it_just_built(self):
        ci = yaml.safe_load((ROOT / ".github/workflows/ci.yaml").read_text())
        steps = ci["jobs"]["image"]["steps"]
        names = [s.get("name") for s in steps]
        build = names.index("Build and check the image")
        qualify = steps[names.index("Qualify the changed core environments")]
        self.assertGreater(names.index(qualify["name"]), build)
        self.assertEqual(qualify["if"], "steps.inputs.outputs.build == 'true' && matrix.image == 'verify'")
        self.assertEqual(qualify["env"]["TAG"], "${{ steps.build.outputs.tag }}")
        self.assertEqual(qualify["run"],
                         'scripts/qualify-environments.sh "ghcr.io/stubbi/qed-verify:$TAG" "$BASE_SHA" "$SHA"')


if __name__ == "__main__":
    unittest.main()
