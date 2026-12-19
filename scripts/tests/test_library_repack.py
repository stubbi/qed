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
        workspace = self.source / "workspace"
        (workspace / "lean-toolchain").write_text("leanprover/lean4:v4.33.1\n")
        (workspace / "lake-manifest.json").write_text(json.dumps({"packages": pins}))
        (workspace / "lakefile.toml").write_text('name = "formal_conjectures"\n[[require]]\nname = "mathlib"\n')
        (workspace / ".lake/packages/Cli").mkdir()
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
        lake = self.compiler / "bin/lake"
        lake.write_text(r'''#!/bin/bash
set -eu
printf '%s\n' "$*" >> "$TEST_LAKE_LOG"
if [[ "$PWD" == "$TEST_LAKE_CANDIDATE/workspace" ]]; then
    [[ "$*" == '--no-cache --no-build build' ]] || exit 1
    exit 0
fi
cmp lake-manifest.json "$TEST_LAKE_CANDIDATE/workspace/lake-manifest.json"
cmp lean-toolchain "$TEST_LAKE_CANDIDATE/workspace/lean-toolchain"
cat "$TEST_LAKE_CANDIDATE/workspace/lakefile.toml" > expected-lakefile
printf '\n[[lean_lib]]\nname = "QedLinkedSmoke"\n' >> expected-lakefile
cmp lakefile.toml expected-lakefile
grep -Fxq 'import Mathlib.Algebra.Ring.Basic' QedLinkedSmoke.lean
[[ "$LEAN_PATH" == "$TEST_LAKE_CANDIDATE/lib/lean:$LEAN_SYSROOT/lib/lean" ]] || exit 1
while read -r name rev; do
    [[ -L ".lake/packages/$name" && "$(readlink ".lake/packages/$name")" == "$TEST_LAKE_CANDIDATE/workspace/.lake/packages/$name" ]] || exit 1
done < "$TEST_LAKE_PINS"
case "$*" in
    '--no-cache env true') ;;
    '--no-cache build QedLinkedSmoke')
        [[ "$TEST_LAKE_FAILURE" != build ]] || exit 1
        mkdir -p .lake/build/lib/lean
        touch .lake/build/lib/lean/QedLinkedSmoke.olean ;;
    '--no-cache --no-build build QedLinkedSmoke')
        [[ "$TEST_LAKE_FAILURE" != repeat && -f .lake/build/lib/lean/QedLinkedSmoke.olean ]] || exit 1
        if [[ "$TEST_LAKE_FAILURE" == mutate ]]; then
            printf 'changed' > "$TEST_LAKE_CANDIDATE/workspace/.lake/packages/mathlib/.lake/build/lib/lean/Mathlib/X.olean"
        fi ;;
    *) exit 1 ;;
esac
''')
        lake.chmod(0o755)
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

    def prepare_qualification(self, readonly=True):
        self.pack()
        self.log = self.root / "lake-calls"
        self.env.update(TEST_LAKE_CANDIDATE=str(self.candidate), TEST_LAKE_LOG=str(self.log),
                        TEST_LAKE_PINS=str(RECIPE / "pins.tsv"), TEST_LAKE_FAILURE="none")
        if readonly:
            for root in (self.source, self.candidate):
                workspace = root / "workspace"
                for directory in [workspace, *(workspace / ".lake/packages").iterdir()]:
                    directory.chmod(0o555)
                    self.addCleanup(directory.chmod, 0o755)

    def test_qualification_builds_a_linked_project_and_repeats_no_build(self):
        self.prepare_qualification()
        result = self.run_repack("qualify")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_text().splitlines(), ["--no-cache --no-build build",
                         "--no-cache env true", "--no-cache build QedLinkedSmoke",
                         "--no-cache --no-build build QedLinkedSmoke"])

    def test_smoke_does_not_need_read_access_to_compiler_internals(self):
        # The real compiler has an unreadable leanmake for uid 65534. Full
        # compiler identity is checked by the preceding offline root stage.
        self.prepare_qualification()
        for toolchain in (self.compiler, self.previous_compiler):
            locked = toolchain / "bin/leanmake"
            locked.write_bytes(b"compiler file")
            locked.chmod(0)
            self.addCleanup(locked.chmod, 0o600)
        result = self.run_repack("qualify")
        self.assertEqual(result.returncode, 0, result.stderr)
        if os.geteuid() != 0:
            self.verify(False)

    def test_qualification_rejects_writable_packages(self):
        self.prepare_qualification(readonly=False)
        result = self.run_repack("qualify")
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("writable", result.stderr)

    def test_qualification_rejects_a_writable_dependency_root(self):
        self.prepare_qualification()
        for root in (self.source, self.candidate):
            (root / "workspace/.lake/packages/mathlib").chmod(0o755)
        result = self.run_repack("qualify")
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("writable dependency: mathlib", result.stderr)

    def test_qualification_rejects_build_or_no_build_failure(self):
        self.prepare_qualification()
        for failure in ("build", "repeat"):
            self.env["TEST_LAKE_FAILURE"] = failure
            result = self.run_repack("qualify")
            self.assertNotEqual(result.returncode, 0, result.stderr)

    def test_qualification_detects_dependency_changes_after_smoke(self):
        self.prepare_qualification()
        self.env["TEST_LAKE_FAILURE"] = "mutate"
        result = self.run_repack("qualify")
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("workspace changed during qualification", result.stderr)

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
        self.assertIn("/recipe/repack.sh qualify", docker)
        self.assertIn("target=/opt/env/v4.33.1-fc-9097e2f9,readonly", docker)
        self.assertIn("lake --no-cache --no-build build", REPACK.read_text())
        self.assertIn("scripts/sign-library-image.sh", workflow)
        self.assertIn("default: false", workflow)

    def test_full_identity_check_precedes_the_unprivileged_smoke(self):
        docker = (ROOT / "deploy/environment/Repack.Dockerfile").read_text()
        final = docker.split(" AS qualify\n", 1)[1]
        instructions = final.replace("\\\n", " ").splitlines()
        instructions = [line for line in instructions if line.startswith(("RUN ", "USER "))]
        self.assertEqual(len(instructions), 4)
        root, identity, unprivileged, smoke = instructions
        self.assertEqual(root, "USER 0")
        self.assertEqual(unprivileged, "USER 65534:65534")
        self.assertIn("/recipe/repack.sh verify ", identity)
        self.assertIn("/recipe/repack.sh qualify ", smoke)
        for step in (identity, smoke):
            self.assertIn("RUN --network=none", step)
            self.assertIn("target=/source,readonly", step)
            self.assertIn("target=/source-toolchain,readonly", step)
            self.assertIn("target=/opt/env/v4.33.1-fc-9097e2f9,readonly", step)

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
  diff) [[ "$FAIL_STAGE" != recipe ]] &&
    [[ "$FAIL_STAGE" != resume_recipe || "$3" != fcec8c6f47d25c462e084820823b75a17adbb546 ]] ;;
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
elif [[ "$*" == *'imagetools inspect'* && "$*" == *'--format'* ]]; then
  printf '%s\\n' "$TEST_IMAGE_CONFIG"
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

            base = "ghcr.io/stubbi/qed-verify@sha256:db04094b6aacbec03908f59eac2751a13c54ffd972f3a0e8adaff8d296f64fae"
            resume_digest = "sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef"
            labels = {
                "org.opencontainers.image.base.name": base,
                "org.opencontainers.image.revision": "fcec8c6f47d25c462e084820823b75a17adbb546",
                "org.opencontainers.image.source": "https://github.com/stubbi/qed",
                "org.opencontainers.image.version": "v4.33.1-fc-9097e2f9-main-20261208041605-fcec8c6",
                "so.qed.repack.source": "ghcr.io/stubbi/qed-env@sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6",
            }
            config = {"architecture": "amd64", "os": "linux", "config": {"Labels": labels}}
            for failure in ("recipe", "resume_recipe", "signature", "attestation", "label", "platform", "qualify", "none"):
                with self.subTest(resume_failure=failure):
                    log.write_text("")
                    current = json.loads(json.dumps(config))
                    if failure == "label":
                        current["config"]["Labels"]["org.opencontainers.image.revision"] = "bad"
                    if failure == "platform":
                        current["architecture"] = "arm64"
                    result = subprocess.run(["bash", str(ROOT / "scripts/build-library-image.sh"),
                                             RECIPE.name, base, env["TEST_COMMIT"], "true", "true"], cwd=ROOT,
                                            env=dict(env, FAIL_STAGE=failure,
                                                     TEST_IMAGE_CONFIG=json.dumps(current)),
                                            capture_output=True, text=True)
                    calls = log.read_text()
                    self.assertNotIn("--metadata-file", calls)
                    if failure == "none":
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout.strip(), resume_digest)
                        self.assertLess(calls.index("cosign verify-attestation"), calls.index("docker buildx build"))
                        self.assertIn("QED_CANDIDATE_IMAGE=ghcr.io/stubbi/qed-env@" + resume_digest, calls)
                    else:
                        self.assertNotEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout, "")
                        if failure != "qualify":
                            self.assertNotIn("docker buildx build", calls)
            for repack, verify in (("false", base), ("true", "ghcr.io/stubbi/qed-verify@sha256:" + "c" * 64)):
                result = subprocess.run(["bash", str(ROOT / "scripts/build-library-image.sh"),
                                         RECIPE.name, verify, env["TEST_COMMIT"], repack, "true"], cwd=ROOT,
                                        env=dict(env, FAIL_STAGE="none", TEST_IMAGE_CONFIG=json.dumps(config)),
                                        capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, "")
