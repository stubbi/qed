"""The qualification rejects unpinned inputs, missing coverage and unmeasured limits."""
import importlib.util
import json
import shutil
import subprocess
from pathlib import Path
import tempfile
import unittest

MODULE = Path(__file__).resolve().parents[1] / "bench/kernel-replay/qualify.py"
SPEC = importlib.util.spec_from_file_location("qualify", MODULE)
q = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(q)


class QualificationTests(unittest.TestCase):
    def test_guest_nofile_is_measured_and_must_match_the_finite_limit(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory) / "guest"
            self.assertIsNone(q.guest_nofile(p))
            p.write_text("1048576\n1048576\n")
            self.assertEqual(q.guest_nofile(p), {"soft": 1048576, "hard": 1048576})
            p.write_text("unlimited\n1048576\n")
            self.assertIsNone(q.guest_nofile(p))

    def test_file_probe_requires_every_expected_digest(self):
        expected = {"/library/Stalks.olean": "a" * 64, "/library/PresheafedSpace.ir": "b" * 64}
        lines = f"{'a' * 64}  /library/Stalks.olean\n{'b' * 64}  /library/PresheafedSpace.ir\n"
        self.assertTrue(q.file_probe_matches(expected, 0, lines))
        self.assertFalse(q.file_probe_matches(expected, 1, lines))
        self.assertFalse(q.file_probe_matches(expected, 0, lines.splitlines()[0]))
        self.assertFalse(q.file_probe_matches(expected, 0, lines.replace("b" * 64, "c" * 64)))

    def test_images_need_an_immutable_digest(self):
        self.assertEqual(q.pinned("ghcr.io/stubbi/qed-verify@sha256:" + "a" * 64),
                         "ghcr.io/stubbi/qed-verify@sha256:" + "a" * 64)
        for ref in ("ghcr.io/stubbi/qed-verify:main", "qed-verify", "image@sha256:abc"):
            with self.assertRaises(ValueError):
                q.pinned(ref)

    def test_compiled_inputs_are_reused_and_seven_roots_cover_the_chain(self):
        sources = q.sources()
        self.assertEqual(len(q.CASES["overlap-seven"]), 7)
        self.assertEqual(q.CASES["overlap-one"], ["QBenchB1"])
        self.assertIn("import Mathlib\n", sources["QBenchB1"])
        self.assertIn("import QBenchB6\n", sources["QBenchS7"])
        imports = [sources[m].splitlines()[0] for m in q.CASES["independent"]]
        self.assertEqual(len(set(imports)), len(imports))
        self.assertTrue(all(i.startswith("import Mathlib.") for i in imports))

    def test_peak_comes_from_the_actual_enforcing_cgroup(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory)
            files = {"cpu.max": "200000 100000", "memory.max": str(10 * 2**30),
                     "memory.swap.max": "0", "memory.peak": "12345678",
                     "memory.events": "oom 0\noom_kill 0\n"}
            for name, value in files.items():
                (p / name).write_text(value)
            self.assertEqual(q.cgroup_sample(p)["memory_peak_bytes"], 12345678)
            (p / "memory.max").write_text("max")
            with self.assertRaises(ValueError):
                q.cgroup_sample(p)

    @unittest.skipUnless(shutil.which("cc"), "C compiler is not installed")
    def test_wait4_reports_each_child_and_stops_at_first_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            wrapper = Path(directory) / "wait4"
            subprocess.run(["cc", "-Wall", "-Wextra", "-Werror",
                            str(MODULE.with_name("wait4.c")), "-o", str(wrapper)], check=True)
            completed = subprocess.run([str(wrapper), shutil.which("true"), "--",
                                        shutil.which("false"), "--", shutil.which("true")],
                                       text=True, capture_output=True)
            self.assertEqual(completed.returncode, 1)
            records = [json.loads(line) for line in completed.stdout.splitlines()]
            self.assertEqual([r["exit"] for r in records], [0, 1])
            self.assertTrue(all(r["wall_s"] >= 0 for r in records))

    def test_full_coverage_and_budget_are_required(self):
        modules = ["A", "B"]
        log = "replaying B\nreplaying A\nchecked 3 declarations\n"
        measured = {"memory_peak_bytes": 12345, "oom_kill": 0, "oom": 0}
        processes = [{"exit": 0, "rss_kib": 100, "wall_s": 0.1}]
        row = q.assess(modules, log, processes, 0, measured, "after", False)
        self.assertTrue(row["qualified"])
        self.assertEqual(row["checked_declarations"], 3)
        for args in (
            (modules, "replaying A\n", processes, 0, measured, "after", False),
            (modules, log, processes, 1, measured, "after", False),
            (modules, log, processes, 0, None, "after", False),
            (modules, log, processes, 0, dict(measured, memory_peak_bytes=11*2**30), "after", False),
            (modules, log, processes, 0, measured, "before", False),
            (modules, log, processes, 0, measured, "after", True),
        ):
            self.assertFalse(q.assess(*args)["qualified"])


    def test_candidate_singleton_loop_replays_all_modules_in_input_order(self):
        modules = ["A", "B"]
        process = {"exit": 0, "rss_kib": 100, "wall_s": 0.1}
        sample = {"memory_peak_bytes": 12345, "oom_kill": 0, "oom": 0}
        log = "replaying A\nchecked 1 declarations\nreplaying B\nchecked 2 declarations\n"
        for mode in ("before", "candidate-per-module"):
            row = q.assess(modules, log, [process, process], 0, sample, mode, False)
            self.assertTrue(row["qualified"])
            self.assertEqual(row["declaration_counts"], [1, 2])
            reversed_log = "replaying B\nchecked 2 declarations\nreplaying A\nchecked 1 declarations\n"
            self.assertFalse(q.assess(modules, reversed_log, [process, process], 0, sample, mode, False)["qualified"])
            self.assertFalse(q.assess(modules, log, [process], 0, sample, mode, False)["qualified"])
        shared_log = "replaying B\nreplaying A\nchecked 3 declarations\n"
        self.assertTrue(q.assess(modules, shared_log, [process], 0, sample, "after", False)["qualified"])
        self.assertFalse(q.assess(modules, log, [process], 0, sample, "after", False)["qualified"])
        self.assertEqual(q.MODE_IMAGES["candidate-per-module"], "after")
        self.assertEqual(q.command_for("/bin/kernel", modules, "candidate-per-module"),
                         ["/bin/kernel", "-v", "A", "--", "/bin/kernel", "-v", "B"])
        self.assertEqual(q.command_for("/bin/kernel", modules, "after"),
                         ["/bin/kernel", "-v", "A", "B"])

    def test_summary_refuses_different_declaration_counts_or_missing_attempts(self):
        base = {"runtime": "runsc", "kernel": "lean4lean", "case": "overlap-seven",
                "qualified": True, "exit": 0, "checked_declarations": 7,
                "declaration_counts": [1, 1, 1, 1, 1, 1, 1], "process_wall_s": 0.5,
                "peak_rss_kib": 123, "cgroup": {"memory_peak_bytes": 456},
                "repetition": 1}
        before = dict(base, mode="before")
        singleton = dict(base, mode="candidate-per-module")
        after = dict(base, mode="after", declaration_counts=[7])
        self.assertTrue(q.compare([before, singleton, after])[0]["qualified"])
        self.assertFalse(q.compare([before, after])[0]["qualified"])
        self.assertFalse(q.compare([before, singleton, dict(after, checked_declarations=6)])[0]["qualified"])
        self.assertFalse(q.compare([before, singleton, dict(after, exit=1)])[0]["qualified"])
        self.assertFalse(q.compare([before, dict(singleton, declaration_counts=[2, 0, 1, 1, 1, 1, 1]), after])[0]["qualified"])
        self.assertFalse(q.compare([before, singleton, after, dict(before, repetition=2)])[0]["qualified"])


if __name__ == "__main__":
    unittest.main()
