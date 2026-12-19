"""Descriptor diagnostics distinguish guest, host runtime and actual descriptor counts."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

MODULE = Path(__file__).resolve().parents[1] / "bench/gvisor-imports/fd_evidence.py"
SPEC = importlib.util.spec_from_file_location("fd_evidence", MODULE)
fd = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(fd)


class FDEvidenceTests(unittest.TestCase):
    def test_actual_limits_and_counts_of_the_selected_container(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            proc, cg = root / "proc", root / "cg"
            proc.mkdir()
            cg.mkdir()
            cid = "a" * 64

            def process(pid, comm, argv, count, soft=1048576):
                p = proc / str(pid)
                (p / "fd").mkdir(parents=True)
                (p / "comm").write_text(comm)
                (p / "cmdline").write_bytes(b"\0".join(s.encode() for s in argv) + b"\0")
                (p / "limits").write_text(f"Max open files {soft} 1048576 files\n")
                for i in range(count):
                    (p / "fd" / str(i)).touch()

            # The shim is outside the enforcing cgroup; another container's
            # shim must not appear in the diagnostic.
            process(1, "containerd-shim", ["containerd-shim-runc-v2", "-id", cid], 3)
            process(2, "gvisor_sentry", ["runsc-sandbox"], 5)
            process(3, "runsc", ["runsc-gofer"], 7, 65536)
            process(4, "containerd-shim", ["containerd-shim-runc-v2", "-id", "b" * 64], 9)
            (cg / "cgroup.procs").write_text("2\n3\n")
            rows = fd.snapshot(proc, cg, cid, 2)
            self.assertEqual({r["role"]: r["open_fds"] for r in rows},
                             {"shim": 3, "sentry": 5, "gofer": 7})
            self.assertEqual(next(r["nofile"]["soft"] for r in rows if r["role"] == "gofer"), 65536)
            self.assertFalse(fd.runtime_limits_ok(rows, 1048576))

    def test_unlimited_host_shim_does_not_replace_finite_runtime_limit(self):
        rows = [{"role": "shim", "nofile": {"soft": "unlimited", "hard": "unlimited"}},
                {"role": "sentry", "nofile": {"soft": 1048576, "hard": 1048576}}]
        self.assertTrue(fd.runtime_limits_ok(rows, 1048576))
        rows[1]["nofile"]["hard"] = "unlimited"
        self.assertFalse(fd.runtime_limits_ok(rows, 1048576))
