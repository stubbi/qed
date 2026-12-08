"""Ordinary dependency fixture identities and independent replay plan."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
import os
import subprocess
import yaml
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("dependency_profile", ROOT / "scripts/bench/dependency-profile/profile.py")
p = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(p)


class DependencyProfile(unittest.TestCase):
    def test_sources_use_only_ordinary_generic_dependencies(self):
        sources = p.sources(1)
        self.assertEqual(set(sources), {p.A, p.B, p.C})
        self.assertTrue(sources[p.A].startswith("import Init\n"))
        self.assertTrue(sources[p.B].startswith(f"import {p.A}\n"))
        self.assertTrue(sources[p.C].startswith(f"import {p.B}\n"))
        self.assertIn(f"{p.B}.twice", sources[p.C])
        self.assertNotEqual(sources[p.C], p.sources(2)[p.C])
        for source in sources.values():
            self.assertNotIn("Mathlib", source)
            self.assertNotIn("sorry", source)

    def test_part_manifest_names_every_compiled_part_and_checks_exact_bytes(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            build = root / "build"
            build.mkdir()
            for part in ("out.olean", "out.olean.server", "out.olean.private"):
                (build / part).write_text(part)
            sealed = root / "sealed"
            parts = p.seal_parts(build, sealed, p.A)
            try:
                self.assertEqual([f["path"] for f in parts],
                                 [f"{p.A}.olean", f"{p.A}.olean.private", f"{p.A}.olean.server"])
                self.assertTrue(all(f["mode"] == 0o444 for f in parts))
                p.verify_parts(sealed, parts)
                path = sealed / f"{p.A}.olean"
                path.chmod(0o644)
                path.write_text("different ordinary module bytes")
                path.chmod(0o444)
                with self.assertRaises(ValueError):
                    p.verify_parts(sealed, parts)
            finally:
                sealed.chmod(0o755)

    def test_exact_signed_toolchain_profile_and_binary_identities(self):
        profile = {"toolchain":"leanprover/lean4:v4.33.1", "toolchain_dir":p.common.TOOLCHAIN,
                   "exporter":p.common.EXPORTER, "module_check":p.common.MODCHECK,
                   "reference":p.REFERENCE,
                   "kernels":[{"name":k.removeprefix("kernel:"),"counts":True,"input":"fresh",
                               "argv":[v,"--fresh","{root}"],"shared_module_imports":True}
                              for k,v in p.common.KERNELS.items()]}
        def fake(*args):
            command = args[args.index("--entrypoint")+1]
            if command == "/bin/cat":
                return json.dumps(profile)
            if command == "/usr/bin/sha256sum":
                return "\n".join(f"{'a'*64}  {path}" for path in args[args.index("image-id")+1:])
            if command == p.LEAN:
                return "b"*40
            self.fail(f"unexpected metadata command {command}")
        with patch.object(p.common, "output", side_effect=fake):
            identity = p.inspect_toolchain("image-id", {"ref":"signed-fixture"})
            self.assertEqual(identity["lean_githash"], "b"*40)
            self.assertEqual(identity["tool_hashes"][p.LEAN], "a"*64)
            self.assertEqual(identity["image"], {"ref":"signed-fixture"})
            profile["kernels"][0]["argv"] = [p.LEAN, "{root}"]
            with self.assertRaises(ValueError):
                p.inspect_toolchain("image-id", {"ref":"signed-fixture"})

    def test_hosted_workflow_only_reads_signed_images_and_retains_partial_evidence(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/dependency-profile.yaml").read_text())
        trigger = workflow.get("on", workflow.get(True))
        self.assertEqual(set(trigger), {"pull_request"})
        self.assertEqual(workflow["permissions"], {})
        job = workflow["jobs"]["profile"]
        self.assertEqual(job["permissions"], {"contents":"read"})
        self.assertEqual(job["runs-on"], "ubuntu-24.04")
        self.assertNotIn("environment", job)
        self.assertIs(job["steps"][0]["with"]["persist-credentials"], False)
        self.assertIn("always()", job["steps"][-1]["if"])
        self.assertIn("always()", job["steps"][-2]["if"])
        script = ROOT / "scripts/bench/dependency-profile/hosted-ci.sh"
        text = script.read_text()
        self.assertIn("a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b", text)
        self.assertIn("7a8b18d48dcd9050ef6ed9d91358210415bf4041", text)
        self.assertIn("scripts/bench/gvisor-imports/hosted-runtime.sh", text)
        self.assertNotRegex(text, r"docker (login|push|build)|cosign sign|kubectl|git clone|secrets\.")
        with tempfile.TemporaryDirectory() as d:
            result = subprocess.run(["bash", str(script)], cwd=ROOT, capture_output=True,
                                    env=dict(os.environ, GITHUB_ACTIONS="false", RUNNER_TEMP=d))
            self.assertEqual(result.returncode, 2)
            self.assertEqual(list(Path(d).iterdir()), [])

    def test_base_once_fresh_c_and_both_replays_share_exact_artifact_identity(self):
        for fail_base in (False, True):
            with tempfile.TemporaryDirectory() as d:
                root = Path(d)
                calls = {}
                def fake_trial(image, runtime, name, command, mounts, env, timer, result, timeout):
                    calls[name] = (command, dict((guest, host) for host, guest in mounts), env)
                    result.mkdir()
                    if command[0] == p.common.TOOLCHAIN + "/bin/lean":
                        (result / "out.olean").write_bytes(name.encode())
                    if command[0] == p.common.MODCHECK:
                        (result / "QedRoot.olean").write_bytes(name.encode())
                    if command[0] == p.common.EXPORTER:
                        (result / "stdout").write_text('{"meta":{"lean":{"githash":"g"}}}\n')
                        (result / "describe.jsonl").write_text('{"name":"ordinary"}\n')
                    successful = not (fail_base and name == "base:replay:lean-4.33.1")
                    return {"step":name, "runtime":runtime, "command":command, "successful":successful,
                            "process":{"wall_s":1}, "cgroup":None, "exit":0 if successful else 1}
                identity={"lean_githash":"g", "image":{"ref":"fixture"}, "tool_hashes":{}}
                with patch.object(p.common, "trial", side_effect=fake_trial):
                    ok = p.run_benchmark("image", identity, root/"timer", root/"results",
                                         "runsc", 2, 60)
                base = json.loads((root/"results/base-check.json").read_text())
                self.assertEqual(base["passed"], not fail_base)
                self.assertEqual(ok, not fail_base)
                if fail_base:
                    self.assertFalse(any(n.startswith("fresh:") for n in calls))
                    continue
                manifests = json.loads((root/"results/base-manifest.json").read_text())
                a,b = manifests["packages"]
                self.assertEqual(b["build"]["dependency_edges"], [{"module":p.A,"manifest_sha256":a["manifest_sha256"]}])
                for kernel, binary in p.common.KERNELS.items():
                    self.assertEqual(calls[f"base:replay:{kernel.removeprefix('kernel:')}"][0], [binary,"--fresh","QedRoot"])
                    for i in (1,2):
                        full = calls[f"fresh:{i}:full:{kernel.removeprefix('kernel:')}"]
                        module = calls[f"fresh:{i}:module:{kernel.removeprefix('kernel:')}"]
                        self.assertEqual(full[0],[binary,"--fresh","QedRoot"])
                        self.assertEqual(module[0],[binary,p.C])
                        for guest in (p.PATH_A,p.PATH_B,p.PATH_C):
                            self.assertEqual(full[1][guest],module[1][guest])
                        self.assertNotIn(p.PATH_ROOT,module[1])
                manifests = [json.loads((root/f"results/fresh-{i}/manifest.json").read_text()) for i in (1,2)]
                self.assertNotEqual(manifests[0]["build"]["source"],manifests[1]["build"]["source"])
                rows=[json.loads(line) for line in (root/"results/steps.jsonl").read_text().splitlines()]
                for i in (1,2):
                    replays=[r for r in rows if r["step"].startswith(f"fresh:{i}:full:") or r["step"].startswith(f"fresh:{i}:module:")]
                    self.assertEqual(len(replays),4)
                    self.assertEqual({r["fresh_module_manifest_sha256"] for r in replays},
                                     {manifests[i-1]["manifest_sha256"]})
