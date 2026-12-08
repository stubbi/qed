"""Only an identical source-built library may be repackaged as a one-directory library."""
import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
REPACK = ROOT / "deploy/environment/repack.sh"
RECIPE = ROOT / "deploy/environments/v4.33.1-fc-9097e2f9"


class RepackTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        self.source = self.root / "source"
        self.candidate = self.root / "candidate"
        self.compiler = self.root / "compiler"
        self.previous_compiler = self.root / "previous-compiler"
        dirs = [f"workspace/.lake/packages/{p}/.lake/build/lib/lean" for p in
                ("batteries", "Qq", "aesop", "proofwidgets", "importGraph",
                 "LeanSearchClient", "plausible", "mathlib")]
        dirs.append("workspace/.lake/build/lib/lean")
        for path, name in zip(dirs, ("Batteries", "Qq", "Aesop", "ProofWidgets", "ImportGraph",
                                     "LeanSearchClient", "Plausible", "Mathlib", "FormalConjectures")):
            p = self.source / path / name
            p.mkdir(parents=True)
            (p / "X.olean").write_bytes(name.encode())
            (p / "X.olean.private").write_bytes(b"private")
        pins = dict(line.split("\t") for line in (RECIPE / "pins.tsv").read_text().splitlines())
        manifest = dict(schema="qed.library/v1", id=RECIPE.name, toolchain="leanprover/lean4:v4.33.1",
                        lean_githash="819816b2e0a3bf405af45ae5c7af2491d8f5bee6",
                        packages=dict(formal_conjectures="9097e2f90e66d2f6244209cb1c07f7120d17ec53", **pins),
                        lean_path=dirs, packages_dir="workspace/.lake/packages")
        (self.source / "library.json").write_text(json.dumps(manifest, separators=(",", ":")) + "\n")
        (self.compiler / "lib/lean").mkdir(parents=True)
        (self.compiler / "lib/lean/Init.olean").write_bytes(b"init")
        (self.compiler / "bin").mkdir()
        lean = self.compiler / "bin/lean"
        lean.write_text("#!/bin/sh\necho 819816b2e0a3bf405af45ae5c7af2491d8f5bee6\n")
        lean.chmod(0o755)
        shutil.copytree(self.compiler, self.previous_compiler)
        shutil.copytree(self.source, self.candidate)
        self.env = dict(os.environ)
        # On macOS the repository's CI uses GNU tar; use it locally when present.
        if shutil.which("gtar"):
            self.env["PATH"] = str(pathlib.Path(shutil.which("gtar")).parent.parent / "opt/gnu-tar/libexec/gnubin") + ":" + self.env["PATH"]

    def run_repack(self, action):
        return subprocess.run(["bash", str(REPACK), action, str(self.source), str(self.candidate),
                               str(self.previous_compiler), str(self.compiler), str(RECIPE / "pins.tsv"),
                               str(ROOT / "deploy/environments/merge-libraries.sh")], env=self.env,
                              capture_output=True, text=True)

    def pack(self):
        result = self.run_repack("pack")
        self.assertEqual(result.returncode, 0, result.stderr)

    def verify(self, succeeds):
        result = self.run_repack("verify")
        self.assertEqual(result.returncode == 0, succeeds, result.stderr)

    def test_preserves_manifest_pins_and_workspace_bytes(self):
        self.pack()
        self.verify(True)
        old = json.loads((self.source / "library.json").read_text())
        new = json.loads((self.candidate / "library.json").read_text())
        self.assertEqual(new.pop("lean_path"), ["lib/lean"])
        old.pop("lean_path")
        self.assertEqual(new, old)

    def test_refuses_changed_workspace_bytes_and_extra_files(self):
        self.pack()
        source_file = next((self.candidate / "workspace").rglob("X.olean"))
        original = source_file.read_bytes()
        source_file.write_bytes(b"changed")
        self.verify(False)
        source_file.write_bytes(original)
        shutil.copystat(self.source / source_file.relative_to(self.candidate), source_file)
        self.verify(True)
        (self.candidate / "workspace/extra").write_bytes(b"extra")
        self.verify(False)

    def test_refuses_changed_file_timestamp(self):
        self.pack()
        file = next((self.candidate / "workspace").rglob("X.olean"))
        os.utime(file, (file.stat().st_atime, file.stat().st_mtime + 60))
        self.verify(False)

    def test_refuses_missing_merged_name_and_identical_copy(self):
        self.pack()
        victim = next((self.candidate / "lib/lean").rglob("X.olean"))
        data = victim.read_bytes()
        victim.unlink()
        self.verify(False)
        victim.write_bytes(data)
        self.verify(False)

    def test_refuses_changed_compiler(self):
        self.pack()
        (self.compiler / "lib/lean/Init.olean").write_bytes(b"other")
        self.verify(False)

    def test_refuses_changed_manifests(self):
        self.pack()
        old = self.source / "library.json"
        original = old.read_text()
        old.write_text(original.replace("workspace/.lake/build/lib/lean", "other"))
        self.verify(False)
        old.write_text(original)
        self.verify(True)
        new = self.candidate / "library.json"
        new.write_text(new.read_text().replace('"lean_path":["lib/lean"]', '"lean_path":["other"]'))
        self.verify(False)

    def test_refuses_extra_merged_name(self):
        self.pack()
        (self.candidate / "lib/lean/Unexpected.olean").write_bytes(b"extra")
        self.verify(False)


class RepackPublicationTests(unittest.TestCase):
    def test_repack_is_fixed_to_the_source_built_digest_and_normal_signer(self):
        builder = (ROOT / "scripts/build-library-image.sh").read_text()
        workflow = (ROOT / ".github/workflows/library-images.yaml").read_text()
        docker = (ROOT / "deploy/environment/Repack.Dockerfile").read_text()
        self.assertIn("55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6", builder)
        self.assertIn("3806fb83ecaf3dcba09f975f56f3d8b927de472e", builder)
        self.assertIn("cosign verify-attestation --type spdxjson", builder)
        self.assertIn("--target qualify", builder)
        self.assertIn("RUN --network=none", docker)
        self.assertIn("lake --no-cache --no-build build", docker)
        self.assertIn("scripts/sign-library-image.sh", workflow)
        self.assertIn("default: false", workflow)

    def test_source_signature_attestation_and_packaged_qualification_gate_digest(self):
        # Fake only external commands; run the real build script to assert failure
        # has no digest to give to the workflow's existing signer.
        with tempfile.TemporaryDirectory() as temp:
            directory = pathlib.Path(temp)
            log = directory / "calls"
            def executable(name, body):
                path = directory / name
                path.write_text("#!/bin/bash\nset -eu\n" + body)
                path.chmod(0o755)
            executable("git", """
case "$1" in
  rev-parse) echo "$TEST_COMMIT" ;;
  status) ;;
  diff) [[ "$FAIL_STAGE" != recipe ]] ;;
  *) exit 1 ;;
esac
""")
            executable("cosign", """
printf 'cosign %s\\n' "$*" >> "$TEST_LOG"
if [[ "$*" == *qed-env@sha256* ]]; then
  if [[ "$1" == verify ]]; then [[ "$FAIL_STAGE" != signature ]]; else [[ "$FAIL_STAGE" != attestation ]]; fi
fi
""")
            executable("docker", """
printf 'docker %s\\n' "$*" >> "$TEST_LOG"
if [[ "$*" == *'--target qualify'* ]]; then
  [[ "$FAIL_STAGE" != qualify ]]
elif [[ "$*" == *'--metadata-file'* ]]; then
  while [[ "$1" != --metadata-file ]]; do shift; done
  printf '{"containerimage.digest":"%s"}\\n' "$TEST_DIGEST" > "$2"
elif [[ "$*" == *'imagetools inspect'* ]]; then
  echo '{"layers":[{"size":1024}]}'
else
  exit 1
fi
""")
            env = dict(os.environ, PATH=str(directory) + ":" + os.environ["PATH"],
                       GITHUB_ACTIONS="true", GITHUB_REPOSITORY="stubbi/qed",
                       GITHUB_REF="refs/heads/main", GITHUB_EVENT_NAME="workflow_dispatch",
                       TEST_COMMIT="a" * 40, TEST_DIGEST="sha256:" + "b" * 64, TEST_LOG=str(log))
            for failure in ("recipe", "signature", "attestation", "qualify", "none"):
                with self.subTest(failure=failure):
                    log.write_text("")
                    result = subprocess.run(["bash", str(ROOT / "scripts/build-library-image.sh"),
                                             RECIPE.name, "ghcr.io/stubbi/qed-verify@sha256:" + "c" * 64,
                                             env["TEST_COMMIT"], "true"], cwd=ROOT,
                                            env=dict(env, FAIL_STAGE=failure), capture_output=True, text=True)
                    calls = log.read_text()
                    if failure == "none":
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout.strip(), env["TEST_DIGEST"])
                        self.assertLess(calls.index("cosign verify-attestation"), calls.index("docker buildx build"))
                        self.assertIn("QED_CANDIDATE_IMAGE=ghcr.io/stubbi/qed-env@" + env["TEST_DIGEST"], calls)
                    else:
                        self.assertNotEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout, "")
                        if failure != "qualify":
                            self.assertNotIn("docker buildx build", calls)
