"""Library recipe and publication contract; not a substitute for a real source build."""
import json
import pathlib
import re
import shlex
import subprocess
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
RECIPE = ROOT / "deploy/environments/v4.33.1-fc-9097e2f9"


class LibraryRecipeTests(unittest.TestCase):
    def test_sources_and_dependencies_are_exact_pins(self):
        pins = dict(line.split("\t") for line in (RECIPE / "pins.tsv").read_text().splitlines())
        self.assertEqual(len(pins), 9)
        self.assertEqual(pins["mathlib"], "0df444a360eaa60ab8c11dca51a86af692955474")
        for name, revision in pins.items():
            self.assertRegex(name, r"^[A-Za-z0-9_]+$")
            self.assertRegex(revision, r"^[0-9a-f]{40}$")
        inputs = (RECIPE / "inputs.sh").read_text()
        self.assertIn("FC_COMMIT=9097e2f90e66d2f6244209cb1c07f7120d17ec53", inputs)
        self.assertIn("TOOLCHAIN=leanprover/lean4:v4.33.1", inputs)
        self.assertRegex(inputs, r"MANIFEST_SHA256=[0-9a-f]{64}")
        fetch, build = ((RECIPE / n).read_text() for n in ("fetch.sh", "build.sh"))
        self.assertIn("lake --no-cache env true", fetch)
        self.assertIn("git clean -fdx", fetch)
        self.assertIn("git -C \"$pkg\" clean -fdx", fetch)
        self.assertIn("lake --no-cache build", build)
        self.assertIn("lake --no-cache --no-build build", build)
        self.assertNotIn("lake exe cache get", fetch + build)
        self.assertIn("lean --githash", build)
        self.assertIn("qed.library/v1", build)
        self.assertIn("MATHLIB_NO_CACHE_ON_UPDATE=1", inputs)
        self.assertIn("WIDGET_LOCK_SHA256=3850e21b0823d6200db6da336ce1bd17a463db97ce314585ae47ed81a7327a7d", inputs)
        self.assertIn("npm ci --ignore-scripts", fetch)
        self.assertIn("npm_config_offline=true", build)
        self.assertLess(build.index("lake --no-cache build widgetJsAll"), build.index("lake --no-cache --no-build build"))
        self.assertIn("test -f widget/js/lake.trace", build)
        self.assertIn("rm -rf widget/node_modules", build)

    def test_docker_context_includes_only_recipe_and_build_file(self):
        ignore = (ROOT / "deploy/environment/Dockerfile.dockerignore").read_text().splitlines()
        self.assertEqual(ignore[0], "**")
        self.assertIn("!deploy/environments/**", ignore)
        self.assertNotIn("!**", ignore)
        dockerfile = (ROOT / "deploy/environment/Dockerfile").read_text()
        self.assertIn("https://nodejs.org/dist/v22.23.5/node-v22.23.5-linux-x64.tar.gz", dockerfile)
        self.assertIn("ADD --checksum=sha256:c54118104acc524633b5abe106bbf44a53126ec8b4e5fa105cb92b5d7de8a1a1", dockerfile)
        final = dockerfile[dockerfile.index("FROM scratch"):]
        self.assertNotIn("qed-build-node", final)

    def test_builder_refuses_unreviewed_recipe_or_mutable_base(self):
        script = ROOT / "scripts/build-library-image.sh"
        for recipe, base in (
            ("../unreviewed", "ghcr.io/stubbi/qed-verify@sha256:" + "a" * 64),
            ("v4.33.1-fc-9097e2f9", "ghcr.io/stubbi/qed-verify:latest"),
            ("v4.33.1-fc-9097e2f9", "ghcr.io/other/qed-verify@sha256:" + "a" * 64),
        ):
            result = subprocess.run(["bash", str(script), recipe, base, "a" * 40], cwd=ROOT,
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn("FAIL:", result.stderr)



# stubbi/cloud mounts each top-level directory of the verifier image's /opt in
# the worker on its own (deploy/apps/qed/worker.yaml), so that a library image
# can mount at /opt/env/<id>: a mount point cannot be made inside a read-only
# volume. A new directory here needs a mount there first, or the worker cannot
# load an environment that names it and does not start.
CLOUD_WORKER_OPT_DIRS = {"lean", "lean4lean", "qed", "qed-export"}


def final_stage_instructions(dockerfile):
    """The final stage's instructions, continuation lines joined and comments dropped."""
    joined, current = [], ""
    for line in dockerfile.splitlines():
        if not current and line.lstrip().startswith("#"):
            continue
        current += line.rstrip("\\").rstrip() + " " if line.rstrip().endswith("\\") else line
        if not line.rstrip().endswith("\\"):
            joined.append(current.strip())
            current = ""
    starts = [i for i, ins in enumerate(joined) if re.match(r"(?i)FROM\s", ins)]
    return [ins for ins in joined[starts[-1] + 1:] if ins]


class VerifierOptLayoutTests(unittest.TestCase):
    def test_final_image_opt_is_what_the_cloud_worker_mounts(self):
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        tops = set()
        for ins in final_stage_instructions(dockerfile):
            word = ins.split(None, 1)[0].upper()
            if word in ("COPY", "ADD"):
                destination = shlex.split(ins)[-1]
                self.assertTrue(destination.startswith("/"), f"relative destination: {ins}")
                if destination == "/opt" or destination.startswith("/opt/"):
                    parts = destination.split("/")
                    self.assertGreater(len(parts), 3, f"copies into /opt itself: {ins}")
                    tops.add(parts[2])
            else:
                # Only COPY and ADD may write /opt in the final stage, so their
                # destinations are the whole of it (the debian base has an empty /opt).
                self.assertNotIn("/opt", ins, f"the final stage changes /opt another way: {ins}")
        self.assertEqual(tops, CLOUD_WORKER_OPT_DIRS)

    def test_environment_paths_are_under_the_mounted_directories(self):
        def strings(value):
            if isinstance(value, str):
                yield value
            elif isinstance(value, dict):
                for v in value.values():
                    yield from strings(v)
            elif isinstance(value, list):
                for v in value:
                    yield from strings(v)
        paths = [p for f in sorted((ROOT / "deploy/verify/environments").glob("*.json"))
                 for p in strings(json.loads(f.read_text())) if p.startswith("/")]
        self.assertTrue(paths)
        for path in paths:
            parts = path.split("/")
            self.assertTrue(parts[1] == "opt" and len(parts) > 3 and parts[2] in CLOUD_WORKER_OPT_DIRS, path)


if __name__ == "__main__":
    unittest.main()
