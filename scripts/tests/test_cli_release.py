import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest

import yaml

from support import ROOT


PACKAGING = runpy.run_path(str(ROOT / "scripts" / "package-cli.py"))
VERSION = "0.1.0"
COMMIT = "4" * 40


class CliRelease(unittest.TestCase):
    def test_publish_requires_owner_confirmation(self):
        state = {
            **os.environ,
            "GITHUB_REPOSITORY": "stubbi/qed",
            "GITHUB_REF": "refs/heads/main",
            "GITHUB_SHA": COMMIT,
            "QED_CLI_IMMUTABLE_RELEASES": "",
        }
        result = subprocess.run(
            ["bash", ROOT / "scripts" / "publish-cli.sh", VERSION, COMMIT],
            env=state, text=True, capture_output=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Enable immutable releases", result.stderr)

    def test_notices_come_from_built_dependencies(self):
        with tempfile.TemporaryDirectory() as work:
            directory = Path(work).resolve()
            workspace = directory / "qed"
            library = directory / "library-1.0"
            library.mkdir()
            license_file = library / "LICENSE-ISC"
            license_file.write_text("Licence text from the dependency")
            (library / "src.rs").write_text("The dependency source is outside the archive")
            events = (
                ("lib", library),
                ("custom-build", directory / "build-helper-0.1"),
                ("bin", workspace),
            )
            log = directory / "build.jsonl"
            log.write_text("\n".join(
                json.dumps({
                    "reason": "compiler-artifact",
                    "target": {"kind": [kind]},
                    "manifest_path": str(package / "Cargo.toml"),
                })
                for kind, package in events
            ))
            self.assertEqual(list(PACKAGING["dependency_notices"](log, workspace)), [
                (license_file, "licenses/library-1.0/LICENSE-ISC"),
            ])

    def test_links_and_matrix_match_the_packaging_targets(self):
        def runners(workflow):
            path = ROOT / ".github" / "workflows" / workflow
            package = yaml.safe_load(path.read_text())["jobs"]["package"]
            return package["strategy"]["matrix"]["include"]

        matrix = runners("cli-archives.yaml")
        self.assertEqual(matrix, runners("cli-release.yaml"))
        targets = {entry["target"] for entry in matrix}
        self.assertEqual(len(matrix), len(targets))
        self.assertEqual(targets, set(PACKAGING["TARGETS"]))
        template = (ROOT / "web" / "templates" / "connect.html").read_text()
        for target in targets:
            name = PACKAGING["archive_name"]("{{ release.version }}", target)
            self.assertIn(f'href="{{{{ release.assets }}}}/{name}"', template)

    def test_manifest_binds_exact_archive_set_version_and_commit(self):
        with tempfile.TemporaryDirectory() as work:
            directory = Path(work)
            files = {}
            for target in PACKAGING["TARGETS"]:
                name = PACKAGING["archive_name"](VERSION, target)
                files[name] = target.encode()
                (directory / name).write_bytes(files[name])

            with self.assertRaisesRegex(SystemExit, "full release commit SHA"):
                PACKAGING["manifest"](directory, VERSION, COMMIT[:7])
            extra = directory / "unexpected.tar.gz"
            extra.touch()
            with self.assertRaisesRegex(SystemExit, "exactly one archive"):
                PACKAGING["manifest"](directory, VERSION, COMMIT)
            extra.unlink()

            PACKAGING["manifest"](directory, VERSION, COMMIT)
            files["release.json"] = (directory / "release.json").read_bytes()
            self.assertEqual(json.loads(files["release.json"]), {
                "version": VERSION, "commit": COMMIT,
            })
            hashes = {
                name: hashlib.sha256(content).hexdigest() for name, content in files.items()
            }
            checksums = (directory / "SHA256SUMS").read_text().splitlines()
            self.assertEqual(checksums, [f"{hashes[name]}  {name}" for name in sorted(files)])
