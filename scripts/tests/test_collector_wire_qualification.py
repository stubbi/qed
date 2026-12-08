"""Ordinary collector wire qualification requires exact lengths, hashes and extracted files."""
import gzip
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import yaml

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "collector_wire_qualification", ROOT / "scripts/bench/collector-wire/measure.py")
m = importlib.util.module_from_spec(SPEC)


class CollectorWireQualification(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        SPEC.loader.exec_module(m)

    def test_raw_and_gzip_indices_match_actual_chunks_and_raw_bytes(self):
        raw = b"ordinary computed export\n" * 100
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw_digest = {"size": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}
            for codec in ("raw", "gzip1"):
                store = root / codec
                store.mkdir()
                wire = raw if codec == "raw" else gzip.compress(raw, compresslevel=1, mtime=0)
                chunk_bytes = 17
                chunks = [wire[n:n+chunk_bytes] for n in range(0, len(wire), chunk_bytes)]
                for n, part in enumerate(chunks):
                    (store / f"chunk-{n:04d}").write_bytes(part)
                index = {"format": "qed-archive/v1", "chunks": len(chunks), **raw_digest}
                if codec == "gzip1":
                    index.update(codec="gzip1", wire={"size": len(wire), "sha256": hashlib.sha256(wire).hexdigest()})
                (store / "index").write_text(json.dumps(index))
                archive = root / f"{codec}.wire"
                result = m.join_verified(store, archive, codec, chunk_bytes, len(raw)+4096)
                self.assertEqual(result["raw"], raw_digest)
                self.assertEqual(archive.read_bytes(), wire)
                self.assertGreater(result["chunks"], 1)
                with self.assertRaises(ValueError):
                    m.join_verified(store, root / "wrong.wire", codec, chunk_bytes, len(raw)-1)

    def test_fixture_identity_compares_every_file_and_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("origin", "destination"):
                (root / name / "exports").mkdir(parents=True)
                (root / name / "exports" / "proof.ndjson").write_text("ordinary proof\n")
            source = m.tree(root / "origin")
            self.assertEqual(source, m.tree(root / "destination"))
            (root / "destination" / "exports" / "proof.ndjson").write_text("another ordinary proof\n")
            self.assertNotEqual(source, m.tree(root / "destination"))

    def test_caps_are_set_together_and_restored(self):
        old = m.profile.MEMORY, m.profile.CPUS
        def fake(*args):
            self.assertEqual((m.profile.MEMORY, m.profile.CPUS), (512 << 20, 0.25))
            argv = m.profile.sandbox("runsc")
            self.assertEqual(argv[argv.index("--memory") + 1], str(512 << 20))
            self.assertEqual(argv[argv.index("--memory-swap") + 1], str(512 << 20))
            self.assertEqual(argv[argv.index("--cpus") + 1], "0.25")
            return {"successful": True, "cgroup": {"memory_max_bytes": 512 << 20}}
        with patch.object(m.profile, "trial", side_effect=fake):
            result = m.collector_trial(0.25, "image", "out", [], [], Path("/timer"), Path("/result"))
        self.assertTrue(result["successful"])
        self.assertEqual((m.profile.MEMORY, m.profile.CPUS), old)

    def test_workflow_is_separate_read_only_and_keeps_evidence(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/collector-wire.yaml").read_text())
        on = workflow.get("on", workflow.get(True))
        self.assertEqual(set(on), {"pull_request"})
        self.assertEqual(set(on["pull_request"]["paths"]), {
            "scripts/bench/collector-wire/**", ".github/workflows/collector-wire.yaml",
        })
        self.assertEqual(workflow["permissions"], {})
        job = workflow["jobs"]["collector-wire"]
        self.assertEqual(job["runs-on"], "ubuntu-24.04")
        self.assertEqual(job["permissions"], {"contents": "read"})
        self.assertNotIn("environment", job)
        self.assertIs(job["steps"][0]["with"]["persist-credentials"], False)
        self.assertEqual(job["steps"][-1]["if"], "${{ always() }}")
        host = (ROOT / "scripts/bench/collector-wire/hosted-ci.sh").read_text()
        self.assertNotRegex(host, r"docker (login|push)|cosign sign|kubectl|secrets\[|secrets\.")
        self.assertIn('git worktree add --detach', host)
        self.assertIn('cargo build --locked --release -p qed-verify --example collector_mock', host)
