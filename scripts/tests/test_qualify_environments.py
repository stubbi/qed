"""scripts/qualify-environments.sh qualifies each added or changed core environment in the image,
and each one whose kernels a changed pin of the Dockerfile builds.

Docker is a stand-in: it builds no binary, and answers for the Init replay and the corpora as the
image would, from the environment files of the scratch repository.
"""

import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

from support import ROOT

ENVS = "deploy/verify/environments"
# The verify image's inputs, which CI gives the qualification.
VERIFY_PATHS = yaml.safe_load((ROOT / ".github/workflows/ci.yaml").read_text())["env"]["VERIFY_PATHS"]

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
# Every container runs as the step user with no capabilities.
[[ "$*" == *'--user 65534:65534'* && "$*" == *'--cap-drop ALL'* && "$*" == *'no-new-privileges'* ]] || exit 64
[[ "$*" != *'--user 0:0'* && "$*" != *'--cap-add'* && "$*" != *'--privileged'* ]] || exit 64
# A nested sandbox starts only with these lifted, and the corpora use it only when told to.
sandbox=0
[[ "$*" == *'seccomp=unconfined'* && "$*" == *'apparmor=unconfined'* && "$*" == *'systempaths=unconfined'* &&
   "$*" == *'QED_TEST_SANDBOX=bwrap-userns'* ]] && sandbox=1
if [[ "$*" == *'--entrypoint /bin/sh'*' -c /usr/bin/bwrap "$@" bwrap '* ]]; then
  [[ "$sandbox" == 1 && "$*" == *'--unshare-user --uid 65534 --gid 65534'* && "${NO_BWRAP:-}" != 1 ]] || exit 1
  exit 0
fi
if [[ "$*" == *'--entrypoint /bin/sh'* ]]; then
  root="${*: -1}"
  file="${*: -2:1}"
  env="${file##*/env-}"; env="${env%.json}"
  echo "replay log of $env $root" >&2
  # SLOW_REPLAY: each replay holds a directory for a while, and a replay that cannot make it says so.
  if [[ -n "${SLOW_REPLAY:-}" ]]; then
    held=0
    mkdir "$WORK/replaying" 2>/dev/null && held=1 || echo "two replays at once" >>"$WORK/replays"
    echo "$env $root" >>"$WORK/replays"; sleep 0.5
    ((held == 0)) || rmdir "$WORK/replaying"
  fi
  # REJECT, FAULT and MISSING name <env>:<kernel>, in every replay, or <env>:<root>:<kernel>. A
  # kernel that does not read the export is not applicable to a replay, as in qed-verify.
  jq --arg env "$env" --arg root "$root" --arg reject "${REJECT:-}" --arg fault "${FAULT:-}" \
    --arg missing "${MISSING:-}" '
    def hit($v): $v == "\($env):\(.name)" or $v == "\($env):\($root):\(.name)";
    any(.kernels[]; .counts and .input == "export") as $export
    | if ($export | not) then
        {result: "fault", steps: [.kernels[] | {name: "kernel:\(.name)", kind: "kernel", counts: .counts,
          wall_ms: 0, cpu_ms: 0, peak_memory_bytes: 0, verdict: "not_applicable", outputs: {}}]}
      else
    [.kernels[] | select(hit($missing) | not)
      | {name: "kernel:\(.name)", kind: "kernel", counts: .counts, wall_ms: 61000, cpu_ms: 60000,
         peak_memory_bytes: 600000000,
         verdict: (if .input != "export" then "not_applicable" elif hit($reject) then "rejected"
                   elif hit($fault) then "fault" else "ok" end), outputs: {}}] as $k
    | {result: (if any($k[]; .counts and (.verdict == "rejected" or .verdict == "fault")) then "fail"
                else "pass" end),
       steps: ([{name: "export:environment", kind: "export", counts: true, wall_ms: 9000, cpu_ms: 8000,
                 peak_memory_bytes: 1, verdict: "ok", outputs: {export_sha256: "e"}}] + $k)} end' \
    "$ENVS/env-$env.json" >"$WORK/replay-$env-$root.json"
  cat "$WORK/replay-$env-$root.json"
  [[ "$(jq -r .result "$WORK/replay-$env-$root.json")" == pass ]] || exit 1
  [[ "${EXIT_AFTER_RECORD:-}" != "$env" ]] || exit 3
  exit 0
fi
env="$(sed -n 's/.*QED_TEST_ENV=\/opt\/qed\/environments\/env-\([^ ]*\)\.json.*/\1/p' <<<"$*")"
[[ -n "$env" && "$*" == *'--test-threads=1'* && "$*" == *'--workdir /src/crates/qed-verify'* ]] || exit 64
if [[ "$*" == *' --exact step_identity --nocapture'* ]]; then
  echo "running 1 test"
  printf 'test step_identity ... '
  echo "identity of the corpus: Uid: 65534 65534 65534 65534, Gid: 65534 65534 65534 65534, CapEff: 0000000000000000, CapBnd: 0000000000000000, NoNewPrivs: 1"
  if [[ "$sandbox" == 1 && "${RENAMED_IDENTITY:-}" != 1 ]]; then
    echo "identity of a step in sandbox bwrap-userns: Uid: 65534 65534 65534 65534, Gid: 65534 65534 65534 65534, CapEff: 0000000000000000, CapBnd: 0000000000000000, NoNewPrivs: 1"
    echo "test result: ok. 1 passed; 0 failed"
  else
    echo "test result: ok. 0 passed; 0 failed"
  fi
  exit 0
fi
# Without the nested sandbox the corpora would run their steps unconfined; only the attacks named
# exactly run so.
[[ "$sandbox" == 1 ]] || [[ "$*" == *' --exact '* ]] || { echo "test result: FAILED. no sandbox"; exit 101; }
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
    """An environment file with `kernels`: each a name, counted and on the export, or a tuple of a
    name, whether it counts and its input."""
    kernels = [(k, True, "export") if isinstance(k, str) else k for k in kernels]
    return json.dumps({"id": f"v{version}-core",
                       "kernels": [{"name": k, "counts": c, "input": i} for k, c, i in kernels]})


def repin(name, value):
    """A change of the Dockerfile that sets the pin `name` to `value`."""
    def change(text):
        pinned, n = re.subn(rf"^ARG {name}=\S*$", f"ARG {name}={value}", text, flags=re.M)
        assert n == 1, name
        return pinned
    return change


class QualifyEnvironments(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.repo = self.dir / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        shutil.copy(ROOT / "scripts/qualify-environments.sh", self.repo / "scripts")
        shutil.copy(ROOT / "scripts/paths.sh", self.repo / "scripts")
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

    def commit(self, envs, remove=(), dockerfile=None, files=None):
        for name, text in (files or {}).items():
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        for version, text in envs.items():
            path = self.repo / ENVS / f"env-v{version}-core.json"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        for version in remove:
            (self.repo / ENVS / f"env-v{version}-core.json").unlink()
        if dockerfile:
            path = self.repo / "deploy/verify/Dockerfile"
            path.write_text(dockerfile(path.read_text()))
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", "change")
        return self.git("rev-parse", "HEAD")

    def qualify(self, base, head, **env):
        self.calls.write_text("")
        return subprocess.run(
            ["bash", "scripts/qualify-environments.sh", "qed-verify:test", base, head],
            cwd=self.repo,
            env={**os.environ, "PATH": f"{self.dir / 'bin'}:{os.environ['PATH']}", "CALLS": str(self.calls),
                 "ENVS": str(self.repo / ENVS), "WORK": str(self.dir), "VERIFY_PATHS": VERIFY_PATHS, **env},
            capture_output=True, text=True, timeout=60,
        )

    def qualified(self):
        """The environments the corpora ran in."""
        return sorted({line.split("QED_TEST_ENV=/opt/qed/environments/env-")[1].split(".json")[0]
                       for line in self.calls.read_text().splitlines() if "QED_TEST_ENV=" in line})

    def replayed(self):
        """The environments whose Init and Lean were replayed."""
        # The shell's script spans lines; its arguments follow it.
        return sorted({file.split("/env-")[1].split(".json")[0] for file, _ in
                       re.findall(r'exit "\$status" qualify (\S+) (\S+)$', self.calls.read_text(), re.M)})

    def test_qualifies_each_added_or_changed_core_environment_and_shows_its_kernels(self):
        head = self.commit({"4.35.0": environment("4.35.0"), "4.37.1": environment("4.37.1")})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        # An added environment file is no reason to run the corpora of the others.
        self.assertEqual(self.qualified(), ["v4.35.0-core", "v4.37.1-core"])
        self.assertEqual(self.replayed(), ["v4.35.0-core", "v4.37.1-core"])
        for env in ("v4.35.0-core", "v4.37.1-core"):
            for root in ("Init", "Lean"):
                self.assertIn(f"{env} {root} kernel:nanoda: ok, counts true, 61 s wall, 60 s CPU, 572 MiB, {{}}",
                              result.stdout)
                self.assertIn(f"replay log of {env} {root}", result.stdout)
            self.assertIn(f"{env} test result: ok. 60 passed; 0 failed", result.stdout)
        calls = self.calls.read_text()
        self.assertIn("QED_TEST_SANDBOX=bwrap-userns",
                      next(c for c in calls.splitlines() if "--skip=n10_dependency_adds_false" in c))
        self.assertNotIn("QED_TEST_SANDBOX",
                         next(c for c in calls.splitlines() if c.endswith("--exact n10_dependency_adds_false")))
        self.assertIn("identity of a step in sandbox bwrap-userns: Uid: 65534 65534 65534 65534, "
                      "Gid: 65534 65534 65534 65534, CapEff: 0000000000000000,", result.stdout)
        self.assertIn("identity of the corpus: Uid: 65534", result.stdout)
        # The corpora stream their lines as they run, each named by its environment.
        self.assertIn("v4.35.0-core: test result: ok. 60 passed; 0 failed", result.stdout)
        edited = self.commit({"4.36.0": environment("4.36.0", ("lean-default", "nanoda", "con-ron"))})
        result = self.qualify(head, edited)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.qualified(), ["v4.36.0-core"])

    def test_a_renamed_or_copied_core_environment_is_qualified(self):
        self.git("mv", f"{ENVS}/env-v4.36.0-core.json", f"{ENVS}/env-v4.36.1-core.json")
        head = self.commit({})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.qualified(), ["v4.36.1-core"])

    def test_a_change_to_the_verifier_or_its_image_qualifies_the_newest_core_environment(self):
        # The newest is replayed; every other one runs the corpora alone.
        older = self.commit({"4.9.0": environment("4.9.0")})
        for path in ("crates/qed-verify/tests/fixtures/attacks/a99.lean", "crates/qed-verify/src/local.rs",
                     "deploy/verify/keyed-binaries.sha256", "deploy/lean/build.sh"):
            head = self.commit({}, files={path: f"changed in {path}\n"})
            result = self.qualify(older, head)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(self.replayed(), ["v4.36.0-core"], path)
            self.assertEqual(self.qualified(), ["v4.36.0-core", "v4.9.0-core"], path)
            older = head
        both = self.commit({"4.9.0": environment("4.9.0", ("lean-default",))},
                           files={"deploy/lean/build.sh": "again\n"})
        result = self.qualify(older, both)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.36.0-core", "v4.9.0-core"])
        self.assertEqual(self.qualified(), ["v4.36.0-core", "v4.9.0-core"])
        dockerfile = self.commit({}, dockerfile=lambda text: text + "# a comment\n")
        result = self.qualify(both, dockerfile)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.36.0-core"])
        self.assertEqual(self.qualified(), ["v4.36.0-core", "v4.9.0-core"])

    def test_a_change_to_docs_or_other_code_qualifies_nothing(self):
        head = self.commit({}, files={"crates/qed-verify/README.md": "words\n", "crates/qed-web/src/lib.rs": "x\n"})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("nothing to qualify", result.stdout)

    def test_qualifies_every_core_environment_with_the_base_all(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify("all", head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.qualified(), ["v4.35.0-core", "v4.36.0-core"])

    def test_fails_when_the_identity_of_a_step_cannot_be_shown(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head, RENAMED_IDENTITY="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("a corpus step does not run as user 65534 without capabilities", result.stderr)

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

    def test_replays_init_and_lean_in_each_environment(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        # The shell's script spans lines; its arguments follow it.
        replays = re.findall(r'exit "\$status" qualify (\S+) (\S+)$', self.calls.read_text(), re.M)
        self.assertEqual(replays, [("/opt/qed/environments/env-v4.35.0-core.json", "Init"),
                                   ("/opt/qed/environments/env-v4.35.0-core.json", "Lean")])
        self.assertIn("ok: v4.35.0-core accept their own Init Lean with every counted kernel", result.stdout)

    def test_a_kernel_that_rejects_lean_fails_the_qualification(self):
        head = self.commit({"4.35.0": environment("4.35.0"), "4.37.1": environment("4.37.1")})
        result = self.qualify(self.base, head, REJECT="v4.37.1-core:Lean:nanoda")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.37.1-core", result.stderr)
        self.assertIn("v4.37.1-core Init kernel:nanoda: ok", result.stdout)
        self.assertIn("v4.37.1-core Lean kernel:nanoda: rejected", result.stdout)

    def test_an_advisory_kernel_that_faults_or_rejects_decides_nothing(self):
        kernels = ("lean-default", "nanoda", ("nanoda-4.36", False, "export"), ("con-ron-4.36", False, "export"))
        head = self.commit({"4.33.1": environment("4.33.1", kernels)})
        result = self.qualify(self.base, head, FAULT="v4.33.1-core:nanoda-4.36", REJECT="v4.33.1-core:Lean:con-ron-4.36")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("v4.33.1-core Init kernel:nanoda-4.36: fault, counts false", result.stdout)
        self.assertIn("v4.33.1-core Lean kernel:con-ron-4.36: rejected, counts false", result.stdout)

    def test_an_advisory_kernel_does_not_stand_in_for_a_counted_one_that_did_not_run(self):
        kernels = ("lean-default", "nanoda", ("nanoda-4.36", False, "export"))
        head = self.commit({"4.33.1": environment("4.33.1", kernels)})
        result = self.qualify(self.base, head, MISSING="v4.33.1-core:Lean:nanoda")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.33.1-core", result.stderr)

    def test_an_environment_whose_counted_kernels_replay_a_runs_closure_is_left_to_the_corpora(self):
        kernels = (("lean-4.33.1", True, "fresh"), ("lean4lean-4.33.1", True, "fresh"), ("nanoda-4.36", False, "export"))
        head = self.commit({"4.33.1": environment("4.33.1", kernels), "4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("v4.33.1-core: no counted kernel reads an export, so there is no replay", result.stdout)
        self.assertNotIn("env-v4.33.1-core.json Init", self.calls.read_text())
        self.assertIn("v4.33.1-core test result: ok. 60 passed; 0 failed", result.stdout)
        self.assertIn("v4.35.0-core Lean kernel:nanoda: ok", result.stdout)

    def test_the_replays_run_one_at_a_time(self):
        head = self.commit({"4.35.0": environment("4.35.0"), "4.37.1": environment("4.37.1")})
        result = self.qualify(self.base, head, SLOW_REPLAY="1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("two replays at once", (self.dir / "replays").read_text())

    def test_a_failed_replay_still_runs_the_corpora_of_its_environment(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head, FAULT="v4.35.0-core:Lean:nanoda")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.35.0-core\n", result.stderr)
        self.assertIn("v4.35.0-core Lean kernel:nanoda: fault, counts true", result.stdout)
        self.assertIn("v4.35.0-core test result: ok. 60 passed; 0 failed", result.stdout)

    def test_a_change_to_the_verifier_runs_the_corpora_alone_in_every_other_core_environment(self):
        base = self.commit({v: environment(v) for v in ("4.33.1", "4.35.0")})
        for name in ("crates/qed-verify/tests/attacks.rs", "crates/qed-verify/src/kernel.rs",
                     "deploy/lean/replay/lean4lean.patch", "crates/qed-core/src/hash.rs"):
            head = self.commit({}, files={name: f"changed {name}"})
            result = self.qualify(base, head)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(self.replayed(), ["v4.36.0-core"], name)
            self.assertEqual(self.qualified(), ["v4.33.1-core", "v4.35.0-core", "v4.36.0-core"], name)
            self.assertIn("the corpora alone run in: v4.33.1-core v4.35.0-core\n", result.stdout)
            for env in ("v4.33.1-core", "v4.35.0-core"):
                self.assertIn(f"{env}: corpora alone, no replay", result.stdout)
            for env in ("v4.33.1-core", "v4.35.0-core", "v4.36.0-core"):
                self.assertIn(f"{env} test result: ok. 60 passed; 0 failed", result.stdout)
            self.assertIn("ok: v4.33.1-core v4.35.0-core pass the attack and statement corpora", result.stdout)
            base = head

    def test_an_added_environment_and_a_changed_verifier_replay_the_one_and_test_them_all(self):
        head = self.commit({"4.37.1": environment("4.37.1")}, files={"crates/qed-verify/tests/attacks.rs": "n29"})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.37.1-core"])
        self.assertEqual(self.qualified(), ["v4.36.0-core", "v4.37.1-core"])

    def test_a_change_outside_the_verify_image_qualifies_nothing(self):
        head = self.commit({}, files={"crates/qed-web/src/lib.rs": "page", "crates/qed-verify/README.md": "words",
                                      "crates/qed-core/src/db/runs.rs": "query"})
        result = self.qualify(self.base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("nothing to qualify", result.stdout)
        self.assertEqual(self.calls.read_text(), "")

    def test_a_failed_attack_in_an_environment_that_runs_the_corpora_alone_fails_the_qualification(self):
        base = self.commit({"4.35.0": environment("4.35.0")})
        head = self.commit({}, files={"crates/qed-verify/tests/attacks.rs": "n29"})
        result = self.qualify(base, head, FAIL_ATTACKS="v4.35.0-core")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("qualification failed in v4.35.0-core", result.stderr)
        self.assertIn("test n01 ... FAILED", result.stdout)

    def test_needs_the_inputs_of_the_verify_image(self):
        head = self.commit({"4.35.0": environment("4.35.0")})
        result = self.qualify(self.base, head, VERIFY_PATHS="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("set VERIFY_PATHS", result.stderr)

    def test_a_file_renamed_to_an_environment_is_qualified(self):
        draft = f"{ENVS}/draft.json"
        base = self.commit({}, files={draft: environment("4.35.0")})
        self.git("mv", draft, f"{ENVS}/env-v4.35.0-core.json")
        self.git("commit", "-q", "-m", "rename")
        head = self.git("rev-parse", "HEAD")
        result = self.qualify(base, head)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.35.0-core"])
        self.assertEqual(self.qualified(), ["v4.35.0-core"])

    def test_qualifies_the_environments_whose_kernels_a_changed_pin_builds(self):
        base = self.commit({v: environment(v) for v in ("4.33.1", "4.35.0", "4.37.1")})
        every = ["v4.33.1-core", "v4.35.0-core", "v4.36.0-core", "v4.37.1-core"]
        # A Dockerfile that changed only in its pins qualifies the environments they name.
        lean4lean = self.commit({}, dockerfile=repin("LEAN4LEAN_V4_35_0_COMMIT", "0" * 40))
        result = self.qualify(base, lean4lean)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.35.0-core"])
        self.assertEqual(self.qualified(), ["v4.35.0-core"])
        self.assertIn("LEAN4LEAN_V4_35_0_COMMIT changed; it builds kernels of v4.35.0-core", result.stdout)
        toolchain = self.commit({}, dockerfile=repin("LEAN_4_36_0_SHA256", "0" * 64))
        result = self.qualify(lean4lean, toolchain)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.33.1-core", "v4.36.0-core"])
        self.assertEqual(self.qualified(), ["v4.33.1-core", "v4.36.0-core"])
        both = self.commit({"4.33.1": environment("4.33.1", ("lean-default", "nanoda", "con-ron"))},
                           dockerfile=repin("LEAN4LEAN_COMMIT", "1" * 40))
        result = self.qualify(toolchain, both)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.33.1-core"])
        self.assertEqual(self.qualified(), ["v4.33.1-core"])
        # A pin and anything else in the Dockerfile: the newest is qualified, and every one tested.
        beyond = self.commit({}, dockerfile=lambda text: repin("CON_LECHE_V4_35_0_COMMIT", "2" * 40)(text)
                             + "# a comment\n")
        result = self.qualify(both, beyond)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.replayed(), ["v4.35.0-core", "v4.37.1-core"])
        self.assertEqual(self.qualified(), every)

    def test_a_pin_that_names_no_environment_fails_the_qualification(self):
        def add(text):
            return text.replace("ARG LEAN4LEAN_COMMIT=", f"ARG LEAN4LEAN_V4_37_1_COMMIT={'0' * 40}\nARG LEAN4LEAN_COMMIT=", 1)
        head = self.commit({}, dockerfile=add)
        result = self.qualify(self.base, head)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("pins LEAN4LEAN_V4_37_1_COMMIT, and no core environment is named for it here", result.stderr)
        self.assertEqual(self.calls.read_text(), "")

    def test_a_changed_pin_whose_environment_is_missing_fails_the_qualification(self):
        head = self.commit({}, dockerfile=repin("LEAN_4_37_1_SHA256", "0" * 64))
        result = self.qualify(self.base, head)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("env-v4.37.1-core.json is not in this checkout", result.stderr)

    def test_the_dockerfile_pins_every_kernel_of_the_environments_it_names(self):
        # Every pin this repository's Dockerfile has is named for an environment.
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        script = (ROOT / "scripts/qualify-environments.sh").read_text()
        table = script.split('pins="', 1)[1].split('"', 1)[0].splitlines()
        named = {line.split()[0]: line.split()[1:] for line in table}
        self.assertEqual(sorted(named), sorted(re.findall(r"^ARG ((?:LEAN|CON_LECHE)[A-Z0-9_]*)=", dockerfile, re.M)))
        for envs in named.values():
            for env in envs:
                self.assertTrue((ROOT / ENVS / f"env-{env}.json").is_file(), env)

    def test_ci_qualifies_in_the_verify_image_it_just_built(self):
        ci = yaml.safe_load((ROOT / ".github/workflows/ci.yaml").read_text())
        steps = ci["jobs"]["image"]["steps"]
        names = [s.get("name") for s in steps]
        build = names.index("Build and check the image")
        qualify = steps[names.index("Qualify the changed core environments")]
        self.assertGreater(names.index(qualify["name"]), build)
        self.assertEqual(qualify["if"], "steps.inputs.outputs.build == 'true' && matrix.image == 'verify'")
        self.assertGreaterEqual(qualify["timeout-minutes"], 90)
        self.assertEqual(qualify["env"]["TAG"], "${{ steps.build.outputs.tag }}")
        # The workflow's own env gives the step the inputs of the verify image.
        self.assertNotIn("VERIFY_PATHS", qualify["env"])
        self.assertIn("crates/qed-verify/**", ci["env"]["VERIFY_PATHS"].splitlines())
        self.assertEqual(qualify["run"],
                         'scripts/qualify-environments.sh "ghcr.io/stubbi/qed-verify:$TAG" "$BASE_SHA" "$SHA"')
        # The runner's AppArmor gives /usr/bin/bwrap a user namespace before the corpora run.
        install = steps[names.index("Allow bubblewrap a user namespace")]
        self.assertLess(names.index(install["name"]), names.index(qualify["name"]))
        self.assertEqual(install["if"], qualify["if"])
        self.assertEqual(install["run"], "scripts/install-ci-tools.sh bubblewrap")

    def test_main_qualifies_every_core_environment_after_a_change_to_the_verifier(self):
        flow = yaml.safe_load((ROOT / ".github/workflows/qualify.yaml").read_text())
        on = flow[True]
        self.assertEqual(on["push"]["branches"], ["main"])
        for path in ("crates/qed-verify/**", "deploy/verify/**", "deploy/lean/**", "scripts/qualify-environments.sh"):
            self.assertIn(path, on["push"]["paths"])
        self.assertIn("workflow_dispatch", on)
        job = flow["jobs"]["qualify"]
        self.assertEqual(job["if"], "github.ref == 'refs/heads/main'")
        steps = job["steps"]
        names = [s.get("name") for s in steps]
        self.assertLess(names.index("Build the verify image"), names.index("Qualify every core environment"))
        self.assertLess(names.index("Allow bubblewrap a user namespace"),
                        names.index("Qualify every core environment"))
        self.assertEqual(steps[names.index("Qualify every core environment")]["run"],
                         'scripts/qualify-environments.sh "ghcr.io/stubbi/qed-verify:$TAG" all "$SHA"')


if __name__ == "__main__":
    unittest.main()
