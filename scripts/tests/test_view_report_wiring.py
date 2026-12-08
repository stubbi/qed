"""The held observer is a separate exact-pin binary in the verifier image."""

import unittest

from support import ROOT


class ViewReportWiring(unittest.TestCase):
    def test_exact_pin_build_and_copy_without_kernel_descriptor_change(self):
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertIn(
            'RUN PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/build-view-report.sh /opt/qed-view-report/v4.33.1',
            dockerfile,
        )
        self.assertIn(
            "COPY --from=lean /opt/qed-view-report/v4.33.1/bin/qed-view-report "
            "/opt/qed-export/v4.33.1/bin/qed-view-report",
            dockerfile,
        )
        self.assertEqual(dockerfile.count("build-view-report.sh"), 1)
        for environment in (ROOT / "deploy/verify/environments").glob("*.json"):
            self.assertNotIn("qed-view-report", environment.read_text())
