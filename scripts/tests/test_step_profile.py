"""The resource benchmark refuses mutable images, invalid enforcement, and partial peaks."""
import importlib.util
import json
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("step_profile", ROOT / "scripts/bench/step-profile/profile.py")
p = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(p)


class StepProfile(unittest.TestCase):
    def test_pinned_qed_images_only(self):
        ref = "ghcr.io/stubbi/qed-verify@sha256:" + "a" * 64
        self.assertEqual(p.pinned(ref, "qed-verify", "b" * 40), ref)
        for bad in ("ghcr.io/stubbi/qed-verify:main", "sha256:" + "a" * 64,
                    ref.replace("stubbi", "other"), ref.replace("qed-verify", "qed-env")):
            with self.assertRaises(ValueError):
                p.pinned(bad, "qed-verify", "b" * 40)
        with self.assertRaises(ValueError):
            p.pinned(ref, "qed-verify", "main")

    def test_enforcing_cgroup_must_have_exact_limits_and_no_swap(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            data = {"cpu.max": "200000 100000\n", "memory.max": str(p.MEMORY), "memory.swap.max": "0",
                    "memory.peak": "1234567", "memory.events": "oom 0\noom_kill 0\n",
                    "cpu.stat": "usage_usec 1000\nthrottled_usec 8\n"}
            for k, v in data.items():
                (path / k).write_text(v)
            sample = p.cgroup_sample(path)
            self.assertEqual(sample["memory_peak_bytes"], 1234567)
            for key, value in (("cpu.max", "max 100000"), ("cpu.max", "100000 100000"),
                               ("memory.max", "max"), ("memory.swap.max", "1")):
                (path / key).write_text(value)
                with self.assertRaises(ValueError):
                    p.cgroup_sample(path)
                (path / key).write_text(data[key])

    def test_resumed_library_requires_exact_build_and_signing_identity(self):
        signer = "a" * 40
        meta = {"Os": "linux", "Architecture": "amd64", "Id": "id",
                "Config": {"Labels": {"org.opencontainers.image.revision": p.RESUMED_BUILD,
                                      "so.qed.repack.source": p.SOURCE_LIBRARY}}}
        identified = p.image_identity(p.RESUMED_LIBRARY, "qed-env", signer, p.RESUMED_BUILD, meta)
        self.assertEqual(identified["commit"], signer)
        self.assertEqual(identified["build_commit"], p.RESUMED_BUILD)
        with self.assertRaises(ValueError):
            p.image_identity(p.RESUMED_LIBRARY, "qed-env", signer, signer, meta)
        with self.assertRaises(ValueError):
            p.image_identity(p.SOURCE_LIBRARY, "qed-env", signer, p.RESUMED_BUILD, meta)
        meta["Config"]["Labels"]["so.qed.repack.source"] = "other"
        with self.assertRaises(ValueError):
            p.image_identity(p.RESUMED_LIBRARY, "qed-env", signer, p.RESUMED_BUILD, meta)

    def test_partial_or_failed_measurements_never_qualify(self):
        sample = {"memory_peak_bytes": 1234567, "oom": 0, "oom_kill": 0}
        timing = {"exit": 0, "wall_s": 1.2, "rss_kib": 5}
        self.assertTrue(p.complete(0, timing, sample, True, False))
        for exit_code, t, s, exact, oom in (
            (None, timing, sample, False, False), (1, timing, sample, True, False),
            (0, {}, sample, True, False), (0, timing, None, False, False),
            (0, timing, sample, False, False), (0, timing, sample, True, True),
            (0, timing, dict(sample, oom=1), True, False),
            (0, timing, dict(sample, memory_peak_bytes=p.MEMORY+1), True, False),
        ):
            self.assertFalse(p.complete(exit_code, t, s, exact, oom))

    def test_primitives_and_comparator_match_pair_pipeline(self):
        source = (ROOT / "crates/qed-verify/src/pipeline.rs").read_text()
        block = re.search(r"pub const COMPARATOR_PRIMITIVES:.*?= \[(.*?)\n\];", source, re.S)[1]
        self.assertEqual(p.PRIMITIVES, tuple(re.findall(r'"([^"]+)"', block)))
        for module in (p.CHALLENGE, p.SOLUTION):
            args = p.export_command(module)
            self.assertEqual(args[0], p.EXPORTER)
            self.assertEqual(args[-1], module)
            self.assertEqual(args[3:-1:2], ["--also"] * len(p.PRIMITIVES))
            self.assertEqual(args[4:-1:2], list(p.PRIMITIVES))
        self.assertEqual(p.comparator_config()["theorem_names"], [p.THEOREM])
        self.assertIn("--challenge-from-export", p.comparator_command())
        self.assertIn("--solution-from-export", p.comparator_command())

    def test_benign_sources_use_broad_library_import_and_proven_theorem(self):
        for text in p.sources().values():
            self.assertIn("import Mathlib\n", text)
            self.assertIn("Nat.sum_four_squares", text)
            self.assertNotIn("sorry", text)
            self.assertIn(p.THEOREM, text)

    def test_import_delta_controls_preserve_exact_module_paths_and_fixture_imports(self):
        controls = p.import_only_sources()
        self.assertEqual(set(controls), set(p.sources()))
        for module, text in p.sources().items():
            self.assertEqual(controls[module], text.split("\n\n", 1)[0] + "\n")
            self.assertNotIn(p.THEOREM, controls[module])

    def test_import_delta_plan_compares_separate_artifacts_and_replay_orders(self):
        for controls_first in (True, False):
            with tempfile.TemporaryDirectory() as d:
                root = Path(d)
                commands = {}
                def fake_trial(image, runtime, name, command, mounts, env, timer, result, timeout):
                    commands[name] = (command, dict((dest, host) for host, dest in mounts), env)
                    result.mkdir()
                    if name.startswith("build:"):
                        (result / "out.olean").write_bytes(name.encode())
                    if name.startswith("export:"):
                        (result / "stdout").write_text('{"meta":{"lean":{"githash":"g"}}}\n')
                        if "--describe-out" in command:
                            (result / "describe.jsonl").write_text('{"name":"ordinary"}\n')
                    return dict(step=name, runtime=runtime, command=command, successful=True,
                                process={"wall_s":1}, cgroup=None, exit=0)
                with patch.object(p, "trial", side_effect=fake_trial):
                    report = root / "report"
                    with report.open("w") as out:
                        ok = p.run_pair("image", "runsc", root/"lib", {"lean_path":["lib/lean"],
                            "lean_githash":"g"}, root/"timer", root/"pair", out, 60,
                            measure_import_deltas=True, controls_first=controls_first)
                self.assertTrue(ok)
                names = list(commands)
                for role, module in (("challenge", p.CHALLENGE), ("solution", p.SOLUTION)):
                    real = f"build:{role}"
                    control = f"{real}-import-only"
                    self.assertEqual(commands[real][0], commands[control][0])
                    self.assertEqual(commands[real][2], commands[control][2])
                    self.assertEqual(commands[real][0][-1], f"/bench/input/{module}.lean")
                    self.assertNotEqual(commands[real][1]["/bench/input"], commands[control][1]["/bench/input"])
                    self.assertEqual(names.index(control) < names.index(real), controls_first)
                    full = f"export:{role}"
                    no_desc = f"{full}-no-describe"
                    self.assertNotIn("--describe-out", commands[no_desc][0])
                    self.assertEqual(commands[no_desc][1], commands[full][1])
                    self.assertEqual(names.index(no_desc) < names.index(full), controls_first)
                    self.assertIn(f"{full}-import-only", commands)
                for name, binary in p.KERNELS.items():
                    full, control = commands[f"{name}:shared"], commands[f"{name}:shared-import-only"]
                    self.assertEqual(full[0], [binary, "-v", p.CHALLENGE, p.SOLUTION])
                    self.assertEqual(full[0], control[0])
                    self.assertNotEqual(full[1]["/bench/challenge"], control[1]["/bench/challenge"])
                    self.assertNotEqual(full[1]["/bench/solution"], control[1]["/bench/solution"])
                    self.assertEqual(names.index(f"{name}:shared-import-only") < names.index(f"{name}:shared"), controls_first)
                rows = [json.loads(line) for line in report.read_text().splitlines()]
                self.assertEqual(len([r for r in rows if r.get("export_matches") is not None]), 2)
                self.assertTrue(all(r["export_matches"] for r in rows if r.get("export_matches") is not None))

    def test_failed_control_or_export_difference_is_not_a_qualified_pair(self):
        for failure in ("build", "different-export"):
            with tempfile.TemporaryDirectory() as d:
                root = Path(d)
                def fake_trial(image, runtime, name, command, mounts, env, timer, result, timeout):
                    result.mkdir()
                    if name.startswith("build:"):
                        (result / "out.olean").write_bytes(name.encode())
                    if name.startswith("export:"):
                        extra = '{}\n' if failure == "different-export" and name == "export:challenge-no-describe" else ""
                        (result / "stdout").write_text('{"meta":{"lean":{"githash":"g"}}}\n' + extra)
                        if "--describe-out" in command:
                            (result / "describe.jsonl").write_text("")
                    successful = not (failure == "build" and name == "build:challenge-import-only")
                    return dict(step=name, runtime=runtime, command=command, successful=successful,
                                process={"wall_s":1}, cgroup=None, exit=0 if successful else 1)
                with patch.object(p, "trial", side_effect=fake_trial):
                    report = root / "report"
                    with report.open("w") as out:
                        ok = p.run_pair("image", "runsc", root/"lib", {"lean_path":["lib/lean"],
                            "lean_githash":"g"}, root/"timer", root/"pair", out, 60,
                            measure_import_deltas=True, controls_first=False)
                self.assertFalse(ok)
                rows = {r["step"]:r for r in map(json.loads, report.read_text().splitlines())}
                self.assertTrue(rows["compare:comparator"]["successful"])
                if failure == "build":
                    self.assertFalse(rows["build:challenge-import-only"]["successful"])
                    self.assertNotIn("export:challenge-import-only", rows)
                    self.assertTrue(rows["kernel:lean-4.33.1:shared"]["successful"])
                    self.assertNotIn("kernel:lean-4.33.1:shared-import-only", rows)
                else:
                    row = rows["export:challenge-no-describe"]
                    self.assertFalse(row["successful"])
                    self.assertIs(row["export_matches"], False)

    def test_library_first_only_for_one_directory(self):
        self.assertEqual(p.lean_path(["lib/lean"]), f"{p.ENV_ROOT}/lib/lean:{p.TOOLCHAIN}/lib/lean")
        self.assertEqual(p.lean_path(["a", "b"]), f"{p.TOOLCHAIN}/lib/lean:{p.ENV_ROOT}/a:{p.ENV_ROOT}/b")

    def test_build_and_export_need_real_outputs(self):
        with tempfile.TemporaryDirectory() as d:
            dest = Path(d)
            with self.assertRaises(OSError):
                p.step_artifacts("build:challenge", dest, {})
            (dest / "out.olean").write_bytes(b"module")
            self.assertEqual(p.step_artifacts("build:challenge", dest, {})["olean"]["bytes"], 6)
            (dest / "stdout").write_text(json.dumps({"meta": {"lean": {"githash": "wrong"}}}) + "\n")
            with self.assertRaises(ValueError):
                p.step_artifacts("export:challenge", dest, {"lean_githash": "right"})
            result = p.step_artifacts("export:challenge", dest, {"lean_githash": "wrong"})
            self.assertGreater(result["export"]["bytes"], 0)

    def test_trial_samples_peak_after_completion_marker(self):
        with tempfile.TemporaryDirectory() as d:
            dest = Path(d) / "result"
            calls = []
            def fake_output(*args, **kw):
                if args[0] == "create":
                    (dest / "timing.json").write_text('{"exit":0,"wall_s":1.2,"rss_kib":7}')
                    (dest / "done").write_text("0")
                    (dest / "guest-nofile.txt").write_text(f"{p.NOFILE}\n{p.NOFILE}\n")
                    return "a" * 64
                if args[2] == "{{.HostConfig.Runtime}}":
                    return "runsc"
                return json.dumps({"Pid": 123, "Running": True, "OOMKilled": False})
            def sample(*args):
                calls.append(args)
                return {"memory_peak_bytes": 1000 * len(calls), "oom": 0, "oom_kill": 0}
            with patch.object(p, "output", side_effect=fake_output), patch.object(p, "docker") as docker, \
                    patch.object(p, "container_cgroup", return_value=Path("/fake")), \
                    patch.object(p, "cgroup_sample", side_effect=sample):
                row = p.trial("image", "runsc", "build:challenge", ["/bin/true"], [], {},
                              Path("/timer"), dest, 10)
            self.assertTrue(row["successful"])
            self.assertTrue(row["cgroup_peak_complete"])
            self.assertEqual(row["guest_nofile"], [p.NOFILE, p.NOFILE])
            self.assertEqual(row["cgroup"]["memory_peak_bytes"], 2000)
            docker.assert_any_call("rm", "-f", "a" * 64)

    def test_report_only_gzip_uses_entire_export_and_verifies_hash(self):
        with tempfile.TemporaryDirectory() as d:
            export = Path(d) / "export.ndjson"
            export.write_bytes(b'{"proof":"same text"}\n' * 10000)
            raw = p.hash_file(export)
            result = p.compression_profile(export, raw)
            self.assertEqual((result["codec"], result["level"]), ("gzip", 1))
            self.assertLess(result["compressed_bytes"], raw["bytes"])
            self.assertEqual(result["decoded_bytes"], raw["bytes"])
            self.assertEqual(result["decoded_sha256"], raw["sha256"])
            self.assertTrue(result["roundtrip_verified"])
            self.assertGreater(result["compression_wall_s"], 0)
            self.assertGreater(result["decompression_wall_s"], 0)
            self.assertEqual(p.hash_file(export), raw)
            with self.assertRaises(ValueError):
                p.compression_profile(export, dict(raw, sha256="0" * 64))
