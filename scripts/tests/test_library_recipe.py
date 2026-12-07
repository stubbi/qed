"""Library recipe and publication contract; not a substitute for a real source build."""
import json
import pathlib
import re
import shlex
import subprocess
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
RECIPE = ROOT / "deploy/environments/v4.33.1-fc-9097e2f9"
BUILDER = ROOT / "scripts/build-library-image.sh"


def phase(script, name):
    """The body of one `name)` branch of the case statement of a recipe script."""
    return script.split(f"\n{name})\n", 1)[1].split("\n    ;;\n", 1)[0]


def verifier_runs(builder):
    """Each call of in_verifier in the builder: its docker options and its command."""
    runs = []
    for line in re.findall(r"^\s*in_verifier (.*)$", builder.replace("\\\n", " "), re.M):
        options, command = line.split(" -- ", 1)
        runs.append((options, command.strip()))
    return runs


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
        self.assertNotRegex(build, r"lake (?!--no-cache)\S+ ")
        self.assertIn("lean --githash", build)
        self.assertIn("qed.library/v1", build)
        self.assertIn("MATHLIB_NO_CACHE_ON_UPDATE=1", inputs)
        self.assertIn("WIDGET_LOCK_SHA256=3850e21b0823d6200db6da336ce1bd17a463db97ce314585ae47ed81a7327a7d", inputs)
        self.assertIn("npm ci --ignore-scripts", fetch)
        self.assertIn("npm_config_offline=true", build)
        self.assertLess(build.index("lake --no-cache build widgetJsAll"), build.index("lake --no-cache --no-build build"))
        self.assertIn("test -f widget/js/lake.trace", build)
        self.assertIn("rm -rf widget/node_modules", build)

    def test_the_phases_together_are_the_whole_default_build(self):
        inputs = (RECIPE / "inputs.sh").read_text()
        self.assertIn('BASE_TARGETS="FormalConjecturesForMathlib FormalConjecturesUtil"', inputs)
        self.assertIn("SHARD_DIR=FormalConjectures\n", inputs)
        build = (RECIPE / "build.sh").read_text()
        base, shard, final = (phase(build, p) for p in ("base", "shard", "final"))
        self.assertIn("lake --no-cache build $BASE_TARGETS $list", base)
        self.assertIn('test ! -e "$WORKSPACE/.lake/build/lib/lean/$SHARD_DIR"', base, "the base builds no problem module")
        self.assertIn("lake --no-cache build $list", shard)
        self.assertNotIn("widgetJsAll", shard + final)
        for body in (base, shard):
            self.assertIn('list="$(sources "$2")"', body, "a failed check of the list stops the phase")
        self.assertIn("test -s", build.split("sources() {", 1)[1].split("}", 1)[0], "an empty list would build everything")
        # Nothing is left to build, and a full build writes nothing.
        order = ["lake --no-cache --no-build build", 'before="$(snapshot)"', "lake --no-cache build\n",
                 'test "$(snapshot)" = "$before"', "library.json"]
        positions = [final.index(step) for step in order]
        self.assertEqual(positions, sorted(positions))
        self.assertIn("restored", shard)
        self.assertIn("restored", final)

    def test_the_builder_fetches_once_and_builds_offline(self):
        builder = BUILDER.read_text()
        runs = verifier_runs(builder)
        commands = [command for _, command in runs]
        self.assertEqual(len(runs), 4)
        self.assertIn("/recipe/fetch.sh", commands[0])
        self.assertNotIn("--network", runs[0][0], "the fetch is the one networked step")
        for options, command in runs[1:]:
            self.assertIn("--network=none", options, command)
        self.assertEqual([re.search(r"build\.sh (\w+)", c).group(1) for c in commands[1:]], ["base", "shard", "final"])
        runner = builder.split("in_verifier() {", 1)[1].split("\n}\n", 1)[0]
        self.assertIn("--user 65534:65534", runner)
        self.assertIn("--cap-drop ALL", runner)
        self.assertIn('--volume "$recipe:/recipe:ro" --volume "$root:$root"', runner)
        self.assertIn('root="/opt/env/$id"', builder)
        # Node.js is checked before it is unpacked, and reaches only the fetch and the base.
        self.assertIn("NODE_URL=https://nodejs.org/dist/v22.23.5/node-v22.23.5-linux-x64.tar.gz", builder)
        self.assertIn("NODE_SHA256=c54118104acc524633b5abe106bbf44a53126ec8b4e5fa105cb92b5d7de8a1a1", builder)
        self.assertLess(builder.index("sha256sum --check"), builder.index('tar -xzf "$work/node.tar.gz"'))
        self.assertEqual([("node[@]" in options) for options, _ in runs], [True, True, False, False])
        self.assertNotIn("/opt/env", builder.split('node=(', 1)[1].split(")", 1)[0])

    def test_the_builder_hands_on_only_checked_files(self):
        builder = BUILDER.read_text()
        shard = builder.split("\nshard)\n", 1)[1].split("\n  ;;\n", 1)[0]
        steps = [' plan "$root"', ' snapshot "$root"', "build.sh shard", ' outputs "$root"', 'pack "$work/shard-$shard.tar.zst"']
        positions = [shard.index(s) for s in steps]
        self.assertEqual(positions, sorted(positions))
        self.assertIn('--no-recursion --null --verbatim-files-from --files-from "$work/outputs"', shard)
        publish = builder.split("\npublish)\n", 1)[1].split("\n  ;;\n", 1)[0]
        steps = ["restore", "union", "--keep-old-files", "build.sh final", "readable", "docker buildx build"]
        positions = [publish.index(s) for s in steps]
        self.assertEqual(positions, sorted(positions))
        self.assertIn('--build-context "library=$root"', publish)
        self.assertNotRegex(builder, r"--cache-(from|to)", "no build cache from outside the run")
        self.assertIn("--format=posix --numeric-owner", builder.split("pack() {", 1)[1])
        self.assertLess(builder.index("cosign verify"), builder.index("docker pull"))
        self.assertLess(builder.index("docker pull"), builder.index("\ncase \"$phase\" in\nbase)"))

    def test_the_image_holds_only_the_checked_directory(self):
        dockerfile = (ROOT / "deploy/environment/Dockerfile").read_text()
        instructions = [line.split()[0] for line in dockerfile.splitlines() if line and not line.startswith("#")]
        self.assertEqual(instructions, ["FROM", "ARG", "COPY"])
        self.assertIn("\nFROM scratch\n", dockerfile)
        self.assertIn("COPY --from=library --chown=65534:65534 . /opt/env/${ENVIRONMENT_ID}/", dockerfile)
        self.assertFalse((ROOT / "deploy/environment/Dockerfile.dockerignore").exists())
        builder = BUILDER.read_text()
        self.assertIn('context="$(mktemp -d)"', builder, "the main build context is empty")

    def test_builder_refuses_unreviewed_recipe_or_mutable_base(self):
        digest = "ghcr.io/stubbi/qed-verify@sha256:" + "a" * 64
        for args in (
            ["base", "../unreviewed", digest, "a" * 40, "6"],
            ["base", "v4.33.1-fc-9097e2f9", "ghcr.io/stubbi/qed-verify:latest", "a" * 40, "6"],
            ["base", "v4.33.1-fc-9097e2f9", "ghcr.io/other/qed-verify@sha256:" + "a" * 64, "a" * 40, "6"],
            ["build", "v4.33.1-fc-9097e2f9", digest, "a" * 40, "6"],
            ["shard", "v4.33.1-fc-9097e2f9", digest, "a" * 40, "6", "6"],
            ["shard", "v4.33.1-fc-9097e2f9", digest, "a" * 40, "6"],
            ["publish", "v4.33.1-fc-9097e2f9", digest, "a" * 40, "0"],
            ["base", "v4.33.1-fc-9097e2f9", digest, "a" * 40],
        ):
            result = subprocess.run(["bash", str(BUILDER), *args], cwd=ROOT, capture_output=True, text=True)
            self.assertEqual(result.returncode, 2, f"{args}: {result.stderr}")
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
