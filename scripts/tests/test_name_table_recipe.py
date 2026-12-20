"""Offline FC table recipe. Exercise the host checks and run its pipeline with small stand-ins."""

import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import call, patch

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("table", ROOT / "scripts/qualification/name-table/build.py")
table = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(table)
VERIFY = "ghcr.io/stubbi/qed-verify@sha256:" + "9" * 64
PRIME = "Mathlib.Data.Nat.Prime.Basic"


def descriptor():
    packages = dict(row.split() for row in (table.RECIPE / "pins.tsv").read_text().splitlines())
    return dict(schema="qed.library/v1", id=table.ENV, toolchain="leanprover/lean4:v4.33.1",
                lean_githash=table.LEAN,
                packages=dict(formal_conjectures="9097e2f90e66d2f6244209cb1c07f7120d17ec53", **packages),
                lean_path=["lib/lean"], packages_dir="workspace/.lake/packages")


def encoded(obj):
    return json.dumps(obj, separators=(",", ":")) + "\n"


def make_module(library):
    path = library / "Mathlib/Data/Nat/Prime/Basic.olean"
    path.parent.mkdir(parents=True)
    for suffix in (".olean", ".olean.server", ".olean.private", ".ir", ".ir.sig"):
        path.with_suffix(suffix).touch()
    return path


class SignedInputs(unittest.TestCase):
    def setUp(self):
        self.commit = "d" * 40
        self.enterContext(patch("builtins.print"))
        self.run = self.enterContext(patch.object(table.subprocess, "run"))
        self.docker = self.enterContext(patch.object(table, "docker"))

    def test_exact_signing_identities_and_sboms_before_pulling_by_digest(self):
        table.prepare(VERIFY, self.commit)
        expected = []
        signing = "55f022f036bfcff6ed32034c968fa2e20ec6e16d"
        for ref, workflow, sha in [(table.IMAGE, "library-images", signing),
                                   (VERIFY, "images", self.commit)]:
            identity = f"https://github.com/stubbi/qed/.github/workflows/{workflow}.yaml@refs/heads/main"
            for action in (["verify"], ["verify-attestation", "--type", "spdxjson"]):
                expected.append(call(["cosign", *action, "--certificate-identity", identity,
                                      "--certificate-oidc-issuer", "https://token.actions.githubusercontent.com",
                                      "--certificate-github-workflow-repository", "stubbi/qed",
                                      "--certificate-github-workflow-ref", "refs/heads/main",
                                      "--certificate-github-workflow-sha", sha, ref],
                                     check=True, stdout=subprocess.DEVNULL, timeout=300))
        self.assertEqual(self.run.call_args_list, expected)
        self.assertEqual(self.docker.call_args_list, [
            call("pull", "--platform=linux/amd64", ref, timeout=3600) for ref in (table.IMAGE, VERIFY)])

    def test_bad_release_or_failed_verification_never_pulls(self):
        for image, commit in ((VERIFY + ":latest", self.commit), (VERIFY, "HEAD"),
                              (VERIFY, self.commit[:7]), (VERIFY, self.commit.upper())):
            with self.subTest(image=image, commit=commit), self.assertRaises(ValueError):
                table.prepare(image, commit)
        self.run.assert_not_called()
        for step in range(4):
            self.run.side_effect = [None] * step + [subprocess.CalledProcessError(1, ["cosign"])]
            with self.subTest(step=step), self.assertRaises(subprocess.CalledProcessError):
                table.prepare(VERIFY, self.commit)
        self.docker.assert_not_called()


class Recipe(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        self.candidate = self.directory / (table.ENV + ".candidate")
        self.final = self.directory / (table.ENV + ".bin")
        self.descriptor = descriptor()
        self.seen = []
        self.failure = None
        self.header = dict(format="qed.library-name-table/v1", exporter="qed.delta-export/v1",
                           lean=dict(version="4.33.1", githash=table.LEAN), image=table.IMAGE,
                           environment=table.ENV)
        self.modules = table.CORE + [PRIME]
        self.reading = dict(outcome="read", module="QedTableProbe", library_imports=[PRIME],
                            declarations=[dict(name="QedTableProbe.prime", entry=0)])
        self.enterContext(patch("builtins.print"))
        self.enterContext(patch.object(table, "MODULES", 1))
        self.enterContext(patch.object(table, "docker", self.docker))

    def docker(self, *args, timeout=120):
        command = args[0]
        self.seen.append(command)
        if command in ("create", "run"):
            self.assertIn("--pull=never", args)
            self.assertIn("--network=none", args)
            self.assertIn("--platform=linux/amd64", args)
        if command == "create":
            self.assertEqual(args[-1], table.IMAGE)
            return "container"
        if command == "cp":
            if args[1] == f"container:{table.LIBRARY}/library.json":
                (args[2] / "library.json").write_text(encoded(self.descriptor))
            else:
                self.assertEqual(args[1], f"container:{table.LIBRARY}/lib/lean")
                make_module(args[2] / "lean")
        elif command == "run":
            self.assertIn("--read-only", args)
            self.assertEqual(args[-6:-1], (VERIFY, "/input/build.sh", table.ENV, table.IMAGE, table.LEAN))
            mounts = [v for v in args if str(v).startswith("type=bind,")]
            self.assertTrue(mounts[0].endswith("dst=/input,readonly"))
            source, work = (Path(s.split(",")[1].removeprefix("src=")) for s in mounts)
            self.assertEqual((source / "modules").read_text().splitlines(), table.CORE + [PRIME])
            return self.pipeline(source, work, args[-4:])
        else:
            self.assertEqual((command, args[1]), ("rm", "container"))

    def pipeline(self, source, work, args):
        rows = "".join(encoded(dict(imports=[], module=m)) for m in self.modules)
        header = dict(self.header, constants=1, sections=dict(modules=len(rows.encode()), constants=3,
                                                            index=0, display=0), modules=len(self.modules))
        (work / "fixture").write_text(encoded(header) + rows + "{}\n")
        digest = hashlib.sha256((work / "fixture").read_bytes()).hexdigest()
        result = {"name_table_sha256": digest, **self.reading}
        (work / "result").write_text(encoded(result) + "read in 1 ms\n")
        # Replace only the container's filesystem paths. Each stand-in checks its arguments.
        tools = f"""
lean() {{ if [[ $1 == --githash ]]; then echo {table.LEAN}; else touch "$2"; fi; }}
qed-export() {{
    if [[ $1 == --library ]]; then
        [[ "$*" == "--library Init Std Lean Lake {PRIME}" ]] || return 8
        cat fixture
        [[ "{self.failure}" != export ]] || return 9
    else
        echo probe
    fi
}}
qed-verify() {{
    case "$1" in
      name-table)
        [[ "$*" == 'name-table --environment {table.ENV} --image {table.IMAGE} --out table' ]]
        cat >table ;;
      delta-check)
        [[ "$*" == 'delta-check --table table --delta probe.delta --whole probe.whole' ]]
        [[ "{self.failure}" != compare ]] ;;
      read-delta)
        [[ "$*" == *'--name-table-sha256 {digest}'* ]]
        [[ "{self.failure}" != read ]]
        cat result ;;
      *) return 1 ;;
    esac
}}
"""
        script = (source / "build.sh").read_text().replace("/input/", f"{source}/")
        script = script.replace("export PATH=", "export PATH=$PATH:")
        return subprocess.run(["bash", "-c", tools + script, "build", *args], cwd=work, text=True,
                              capture_output=True, check=True, timeout=15).stdout

    def test_only_a_second_run_with_the_pin_emits_a_worker_file(self):
        table.build(VERIFY, self.directory, None)
        self.assertEqual(self.seen, ["create", "cp", "cp", "rm", "run"])
        self.assertFalse(self.final.exists())
        sha = hashlib.sha256(self.candidate.read_bytes()).hexdigest()
        pin = f"{table.ENV}:{table.SHA}:{sha}"
        self.candidate.unlink()  # The independent rebuild cannot read the candidate.
        table.build(VERIFY, self.directory, pin)
        self.assertEqual(hashlib.sha256(self.final.read_bytes()).hexdigest(), sha)
        self.assertEqual(self.final.stat().st_mode & 0o777, 0o444)
        with self.assertRaisesRegex(ValueError, "replace"):
            table.build(VERIFY, self.directory, pin)

    def test_wrong_table_pin_or_partial_pipeline_never_publishes(self):
        pin = f"{table.ENV}:{table.SHA}:" + "0" * 64
        with self.assertRaises(subprocess.CalledProcessError):
            table.build(VERIFY, self.directory, pin)
        for self.failure in ("export", "compare", "read"):
            with self.subTest(stage=self.failure), self.assertRaises(subprocess.CalledProcessError):
                table.build(VERIFY, self.directory, None)
        self.assertEqual(list(self.directory.iterdir()), [])

    def test_timeout_removes_only_the_running_builder_and_withholds_its_output(self):
        names = []

        def timeout_docker(*args, timeout=120):
            if args[0] == "run":
                names.append(args[args.index("--name") + 1])
                raise subprocess.TimeoutExpired("docker", timeout)
            if args[0:2] == ("rm", "-f"):
                names.append(args[2])
                return ""
            return self.docker(*args, timeout=timeout)

        with patch.object(table, "docker", timeout_docker), self.assertRaises(subprocess.TimeoutExpired):
            table.build(VERIFY, self.directory, None)
        self.assertEqual(len(names), 2)
        self.assertRegex(names[0], "^qed-name-table-[0-9a-f]{32}$")
        self.assertEqual(names[0], names[1])
        self.assertEqual(list(self.directory.iterdir()), [])

    def test_host_rechecks_the_bytes_and_refuses_links(self):
        table.build(VERIFY, self.directory, None)
        reading = self.directory / "reading"
        reading.touch()
        data = self.candidate.read_bytes()
        sha = hashlib.sha256(data).hexdigest()
        self.candidate.unlink()
        self.candidate.write_bytes(data[:-1] + b" ")
        with self.assertRaisesRegex(ValueError, "operator pin"):
            table.check_table(self.candidate, self.modules, reading, sha)
        link = self.directory / "table"
        link.symlink_to(self.candidate)
        with self.assertRaisesRegex(ValueError, "regular files"):
            table.check_table(link, self.modules, reading, sha)

    def test_truncated_table_or_duplicate_root_never_becomes_a_candidate(self):
        self.modules.append(PRIME)
        with self.assertRaisesRegex(ValueError, "coverage"):
            table.build(VERIFY, self.directory, None)
        self.assertFalse(self.candidate.exists())
        self.modules.pop()
        pipeline = self.pipeline

        def truncated(source, work, args):
            output = pipeline(source, work, args)
            path = work / "table"
            path.write_bytes(path.read_bytes()[:-1])
            return output

        self.pipeline = truncated
        with self.assertRaisesRegex(ValueError, "length"):
            table.build(VERIFY, self.directory, None)
        self.assertFalse(self.candidate.exists())

    def test_wrong_scope_stops_before_docker(self):
        for ref, pin in [(VERIFY.split("@")[0] + ":latest", None), (VERIFY, ""),
                         (VERIFY, f"{table.ENV}:{'0'*64}:{'1'*64}"),
                         (VERIFY, f"other:{table.SHA}:{'1'*64}"),
                         (VERIFY, f"{table.ENV}:{table.SHA}:{'A'*64}")]:
            with self.subTest(ref=ref, pin=pin), self.assertRaises(ValueError):
                table.build(ref, self.directory, pin)
        self.assertFalse(self.seen)

    def test_changed_metadata_stops_before_extracting_modules(self):
        for field in ("lean_path", "lean_githash", "packages", "toolchain", "id"):
            self.seen.clear()
            self.descriptor = descriptor()
            self.descriptor[field] = "changed"
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "library.json"):
                table.build(VERIFY, self.directory, None)
            self.assertEqual(self.seen, ["create", "cp", "rm"])

    def test_module_inventory_preserves_escaped_parts_and_requires_every_file(self):
        self.assertEqual(table.module_name(Path("FC/0805.3777/1.olean")), "FC.«0805.3777».«1»")
        path = make_module(self.directory)
        self.assertEqual(table.roots(self.directory), self.modules)
        path.with_suffix(".ir.sig").unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            table.roots(self.directory)
        path.with_suffix(".ir.sig").symlink_to(path)
        with self.assertRaisesRegex(ValueError, "link"):
            table.roots(self.directory)

    def test_rejects_a_foreign_table_or_a_probe_that_read_another_table(self):
        for field in ("format", "exporter", "lean", "image", "environment"):
            with self.subTest(field=field), patch.dict(self.header, {field: "wrong"}):
                with self.assertRaisesRegex(ValueError, "unexpected table"):
                    table.build(VERIFY, self.directory, None)
        self.modules[-1] = "Another"
        with self.assertRaisesRegex(ValueError, "coverage"):
            table.build(VERIFY, self.directory, None)
        self.modules[-1] = PRIME
        self.reading["name_table_sha256"] = "1" * 64
        with self.assertRaisesRegex(ValueError, "probe"):
            table.build(VERIFY, self.directory, None)
        self.assertFalse(self.candidate.exists())

    def test_image_and_toolchain_match_the_reviewed_inputs(self):
        basis = (ROOT / "crates/qed-core/src/library_basis.rs").read_text()
        self.assertIn(f'environment: "{table.ENV}",\n    image_sha256: "{table.SHA}"', basis)
        self.assertIn(f"lean_hash={table.LEAN}", (ROOT / "deploy/environment/repack.sh").read_text())
        core = ROOT / "deploy/verify/environments/env-v4.33.1-core.json"
        self.assertEqual(table.CORE, json.loads(core.read_text())["roots"])
