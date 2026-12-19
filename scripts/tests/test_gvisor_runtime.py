"""The pinned gVisor runtime must keep its executable sidecars beside runsc."""
import importlib.util
import os
import subprocess
from pathlib import Path
import shutil
import tempfile
import unittest

SETUP = Path(__file__).resolve().parents[1] / "bench/gvisor-imports/setup.py"
SPEC = importlib.util.spec_from_file_location("gvisor_setup", SETUP)
gvisor = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gvisor)

FILES = ("runsc", "containerd-shim-runsc-v1",
         "gvisor-bin/gvisor_sentry", "gvisor-bin/runsc-metric-server",
         "gvisor-bin/checkpointgofer", "gvisor-bin/gvisor-sentry-prewarmer",
         "gvisor-bin/runsc-fd-parking")


class GvisorRuntimeTests(unittest.TestCase):
    def test_hosted_runtime_refuses_local_or_main_runs(self):
        script = SETUP.with_name("hosted-runtime.sh")
        for env in ({"GITHUB_ACTIONS": "false", "RUNNER_ENVIRONMENT": "",
                     "GITHUB_EVENT_NAME": "pull_request"},
                    {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted",
                     "GITHUB_EVENT_NAME": "push"}):
            result = subprocess.run(["bash", str(script), "unused"],
                                    env=dict(os.environ, **env), text=True,
                                    capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 2)
            self.assertIn("disposable GitHub-hosted pull request", result.stderr)

    def bundle(self, root):
        (root / "gvisor-bin").mkdir(parents=True)
        for name in FILES:
            p = root / name
            p.write_text(name)
            p.chmod(0o755)
        return root

    def test_missing_or_inaccessible_sidecar_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = self.bundle(Path(directory) / "extracted")
            self.assertEqual(gvisor.validate_runsc_tree(root), root / "runsc")
            sidecar = root / "gvisor-bin/gvisor_sentry"
            sidecar.chmod(0o700)
            with self.assertRaisesRegex(ValueError, "gvisor_sentry"):
                gvisor.validate_runsc_tree(root)
            sidecar.unlink()
            with self.assertRaisesRegex(ValueError, "gvisor_sentry"):
                gvisor.validate_runsc_tree(root)

    @unittest.skipUnless(shutil.which("install"), "install command unavailable")
    def test_install_keeps_all_sidecars_beside_the_registered_executable(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory)
            extracted = self.bundle(p / "extracted")
            extra = extracted / "gvisor-bin/extra-sidecar"
            extra.write_text("additional sidecar")
            extra.chmod(0o755)
            installed = p / "installed"
            executable = gvisor.install_runsc_tree(extracted, installed, ("install",))
            self.assertEqual(executable, installed / "runsc")
            for name in (*FILES, "gvisor-bin/extra-sidecar"):
                destination = executable.parent / name
                self.assertEqual(destination.read_bytes(), (extracted / name).read_bytes())
                self.assertEqual(destination.stat().st_mode & 0o777, 0o755)
