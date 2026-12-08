"""The ordinary kernel memory-tier report retains low-limit faults without calling them passes."""
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import yaml

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "memory_tiers", ROOT / "scripts/bench/memory-tiers/measure.py")
m = importlib.util.module_from_spec(SPEC)


class MemoryTiers(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        SPEC.loader.exec_module(m)

    def test_order_names_first_replay_after_preparation_not_cold(self):
        plan = m.schedule()
        self.assertEqual([p["memory_gib"] for p in plan[::2]], [5, 10, 8, 5, 10])
        self.assertEqual([p["prior_kernel_attempts"] for p in plan], list(range(10)))
        self.assertEqual(plan[0]["cache_order"], "first-replay-after-build")
        self.assertTrue(all(p["cache_order"] == "after-prior-replay-attempts" for p in plan[1:]))
        self.assertEqual(set(p["kernel"] for p in plan), set(m.profile.KERNELS))

    def test_exact_memory_limit_used_and_restored(self):
        original = m.profile.MEMORY
        with tempfile.TemporaryDirectory() as tmp:
            def fake(*args):
                self.assertEqual(m.profile.MEMORY, 5 * 2**30)
                argv = m.profile.sandbox("runsc")
                self.assertEqual(argv[argv.index("--memory") + 1], str(5 * 2**30))
                self.assertEqual(argv[argv.index("--memory-swap") + 1], str(5 * 2**30))
                return {"successful": True, "cgroup": {"memory_max_bytes": 5 * 2**30}}
            with patch.object(m.profile, "trial", side_effect=fake):
                result = m.limited_trial(5, "image", "runsc", "kernel", [], [], {},
                                         Path("/timer"), Path(tmp) / "step", 10)
            self.assertTrue(result["successful"])
            self.assertEqual(m.profile.MEMORY, original)

    def test_oom_and_unmeasured_failures_are_never_passes(self):
        row = {"successful": False, "exit": 137, "cgroup_peak_complete": True,
               "cgroup": {"oom": 1, "oom_kill": 1}, "docker_oom_killed": False}
        self.assertEqual(m.disposition(row), "oom-killed")
        row.update(cgroup={"oom": 1, "oom_kill": 0})
        self.assertEqual(m.disposition(row), "oom-event")
        row.update(cgroup={"oom": 0, "oom_kill": 0})
        self.assertEqual(m.disposition(row), "no-verdict")
        row.update(process={"exit": 137}, guest_nofile=[m.profile.NOFILE] * 2)
        self.assertEqual(m.disposition(row), "failed")
        row.update(exit=None, cgroup_peak_complete=False)
        self.assertEqual(m.disposition(row), "no-verdict")
        row.update(docker_oom_killed=True)
        self.assertEqual(m.disposition(row), "oom-killed")

    def test_every_tier_runs_against_the_same_modules_after_a_low_limit_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            out = work / "out"
            out.mkdir()
            calls = []
            def fake(memory, image, runtime, name, command, mounts, env, timer, result, timeout):
                calls.append((memory, name, command))
                result.mkdir()
                (result / "stdout").write_text("ordinary replay log")
                (result / "stderr").write_text("")
                if name.startswith("build:"):
                    (result / "out.olean").write_bytes(name.encode())
                oom = memory == 5 and len(calls) == 4
                return {"step": name, "runtime": runtime, "command": command, "successful": not oom,
                        "requested_memory_bytes": memory * 2**30, "exit": 137 if oom else 0,
                        "cgroup": {"oom": int(oom), "oom_kill": int(oom),
                                   "memory_max_bytes": memory * 2**30},
                        "cgroup_peak_complete": True, "process": {"exit": 137 if oom else 0},
                        "guest_nofile": [m.profile.NOFILE] * 2}
            report = io.StringIO()
            with patch.object(m, "limited_trial", side_effect=fake):
                rows, compiled = m.run_experiment("image", work, {"lean_path": ["lib/lean"]},
                                                   Path("/timer"), work, out, report, 10)
            self.assertEqual(len(rows), 10)
            self.assertEqual(len(calls), 13)
            self.assertEqual(rows[0]["disposition"], "oom-killed")
            self.assertTrue(all(r["disposition"] == "passed" for r in rows[1:]))
            self.assertTrue(all(r["module_inputs"] == compiled for r in rows))
            self.assertTrue(all(set(r["logs"]) == {"stdout", "stderr"} for r in rows))
            self.assertEqual(len(report.getvalue().splitlines()), 13)
            self.assertEqual(rows[0]["command"], rows[2]["command"])
            summary = m.summarize(rows, compiled)
            self.assertTrue(summary["all_attempts_observed"])
            self.assertFalse(summary["tier_all_passed"]["5"])
            self.assertTrue(summary["tier_all_passed"]["10"])
            rows[0]["disposition"] = "no-verdict"
            summary = m.summarize(rows, compiled)
            self.assertFalse(summary["all_attempts_observed"])
            self.assertTrue(summary["tier_all_passed"]["10"])

    def test_workflow_is_separate_disposable_and_preserves_failed_evidence(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/memory-tiers.yaml").read_text())
        on = workflow.get("on", workflow.get(True))
        self.assertEqual(set(on), {"pull_request"})
        self.assertEqual(set(on["pull_request"]["paths"]), {
            "scripts/bench/memory-tiers/**", ".github/workflows/memory-tiers.yaml",
        })
        self.assertEqual(workflow["permissions"], {})
        job = workflow["jobs"]["memory-tiers"]
        self.assertEqual(job["permissions"], {"contents": "read"})
        self.assertEqual(job["runs-on"], "ubuntu-24.04")
        self.assertNotIn("environment", job)
        self.assertIs(job["steps"][0]["with"]["persist-credentials"], False)
        self.assertEqual(job["steps"][-1]["if"], "${{ always() }}")
        train = yaml.safe_load((ROOT / ".github/workflows/merge-train.yaml").read_text())
        self.assertIn(workflow["name"], train.get("on", train.get(True))["workflow_run"]["workflows"])
        self.assertNotIn("memory-tiers", train["env"]["REQUIRED_JOBS"])
        host = (ROOT / "scripts/bench/memory-tiers/hosted-ci.sh").read_text()
        self.assertIn('scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime"', host)
        self.assertNotRegex(host, r"docker (login|push)|cosign sign|kubectl|secrets\[|secrets\.")
