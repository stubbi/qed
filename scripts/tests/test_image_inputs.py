"""The inputs a release chooses the worker and verifier by cover everything their builds read.

`WORKER_PATHS` and `VERIFY_PATHS` in .github/workflows/images.yaml decide whether a release publishes
the worker and the verifier (scripts/release-images.sh), and stubbi/cloud's hand-off keeps a pinned
image while none of its inputs changed since the pinned commit. An input missing from a list would
keep an image that no longer matches main. These tests derive what each build reads from its
Dockerfile, the workspace manifests and the files the crates name at compile time, so a new crate
dependency, a new include or a new COPY fails CI until the list covers it. They also fail when an
entry of a list covers nothing the build reads.

Includes are read in test code too: that can only add inputs. What these tests cannot follow they
refuse: a build script, a procedural macro crate of the workspace, a macro that reads repository
files on its own (sqlx's query macros with `.sqlx`, rust-embed, askama), a Dockerfile bind mount and
a COPY continued on the next line.
"""

import functools
import re
import subprocess
import tomllib
import unittest

import yaml

from support import ROOT
from test_pipeline import filtered_in

ENV = yaml.safe_load((ROOT / ".github/workflows/images.yaml").read_text())["env"]
WORKSPACE = tomllib.loads((ROOT / "Cargo.toml").read_text())
# qed-core's modules behind its feature `db`, which qed-verify builds without. test_pipeline.py
# (test_the_verifier_inputs_leave_out_only_code_it_builds_without) shows that nothing the verifier
# compiles can use them.
VERIFY_LEFT_OUT = ("crates/qed-core/src/db/", "crates/qed-core/src/read/")
# Every image build-image.sh makes reads these: the build context's filter and the build's flags.
BUILD = [".dockerignore", "scripts/build-image.sh", "Cargo.toml", "Cargo.lock"]
# Context that a Dockerfile copies and that the crate graph accounts for: the crates, and the
# migrations that only qed-core's database code embeds (found below as an include of that code).
CRATE_CONTEXT = {".", "crates", "migrations"}
# A file a crate reads at compile time: include_str!, include_bytes!, include!, sqlx::migrate! and
# a module's #[path]. A macro argument that is not one string literal fails the tests.
INCLUDE = re.compile(r"\b(?:include_str|include_bytes|include)!\s*\(([^)]*)\)")
MIGRATE = re.compile(r"\bsqlx::migrate!\s*\(([^)]*)\)")
PATH_ATTRIBUTE = re.compile(r"#\[path\s*=\s*([^\]]*)\]")
# Macros that read files of the repository without naming them in their arguments.
UNFOLLOWED = re.compile(r"\b(?:query|query_as|query_scalar|query_file|query_file_as)!|#\[(?:folder|template)\s*\(?\s*=?")
LITERAL = re.compile(r'\s*"([^"\\]+)"\s*')


def tracked(path):
    """The files git tracks at `path`, a file or a directory, relative to the repository."""
    out = subprocess.run(["git", "ls-files", "-z", "--", path], cwd=ROOT, check=True,
                         capture_output=True).stdout.decode()
    return [p for p in out.split("\0") if p]


def relative(path):
    return path.resolve().relative_to(ROOT.resolve()).as_posix()


@functools.cache
def members():
    """Each workspace member's package name and directory."""
    found = {}
    for member in WORKSPACE["workspace"]["members"]:
        manifest = tomllib.loads((ROOT / member / "Cargo.toml").read_text())
        found[manifest["package"]["name"]] = member
    return found


@functools.cache
def manifest(crate):
    return tomllib.loads((ROOT / members()[crate] / "Cargo.toml").read_text())


def local_dependencies(crate):
    """The workspace crates `crate` builds with: normal and build dependencies, not dev ones."""
    m = manifest(crate)
    sections = [m.get("dependencies", {}), m.get("build-dependencies", {})]
    for target in m.get("target", {}).values():
        sections += [target.get("dependencies", {}), target.get("build-dependencies", {})]
    shared = WORKSPACE["workspace"].get("dependencies", {})
    by_dir = {directory: name for name, directory in members().items()}
    found = set()
    for section in sections:
        for key, spec in section.items():
            base = ROOT / members()[crate]
            if isinstance(spec, dict) and spec.get("workspace"):
                spec, base = shared.get(key, {}), ROOT
            if isinstance(spec, dict) and "path" in spec:
                directory = relative(base / spec["path"])
                assert directory in by_dir, f"{crate} depends on {directory}, which is not a workspace member"
                found.add(by_dir[directory])
    return found


def closure(roots):
    seen, todo = set(), list(roots)
    while todo:
        crate = todo.pop()
        if crate not in seen:
            seen.add(crate)
            todo += local_dependencies(crate)
    return seen


def bins():
    """Each binary of the workspace and the package that has it."""
    found = {}
    for crate, directory in members().items():
        m = manifest(crate)
        names = [b["name"] for b in m.get("bin", [])]
        if (ROOT / directory / "src/main.rs").exists() and m.get("package", {}).get("autobins", True):
            names.append(crate)
        names += [p.stem for p in (ROOT / directory / "src/bin").glob("*.rs")]
        for name in names:
            found.setdefault(name, set()).add(crate)
    return found


def cargo_build(dockerfile):
    """The arguments of the one `cargo build` that a Dockerfile runs."""
    builds = re.findall(r"cargo build ([^;\n]*)", (ROOT / dockerfile).read_text())
    assert len(builds) == 1, f"{dockerfile} runs {len(builds)} cargo builds; teach this test the others"
    return builds[0].split()


def copied(dockerfile):
    """The paths of the build context that a Dockerfile copies."""
    sources = []
    lines = (ROOT / dockerfile).read_text().splitlines()
    for line in lines:
        # The library comes entirely from a pinned image. Its pin and mount
        # are both in the Dockerfile, already a tracked input of read_by.
        if dockerfile == "deploy/verify/Dockerfile" and line == (
                "RUN --network=none --mount=type=bind,from=fc_library,"
                "source=/opt/env/v4.33.1-fc-9097e2f9/lib/lean,target=/input/lean <<'TABLE'"):
            assert [stage for stage in lines if stage.lower().endswith(" as fc_library")] == [
                "FROM ghcr.io/stubbi/qed-env@sha256:"
                "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef AS fc_library"]
            continue
        assert "--mount=type=bind" not in line, f"{dockerfile}: {line}: teach this test what the mount reads"
        words = line.split()
        if words[:1] in (["COPY"], ["ADD"]):
            assert not line.rstrip().endswith("\\"), f"{dockerfile}: {line}: keep a COPY on one line"
            assert words[0] == "COPY", f"{dockerfile}: {line}"
            args = [w for w in words[1:] if not w.startswith("--")]
            if not any(w.startswith("--from=") for w in words[1:]):
                sources += args[:-1]
    return sources


def compiled_sources(crate, left_out=()):
    """The Rust files of a crate that its library and binaries may compile."""
    return [p for p in tracked(f"{members()[crate]}/src") if p.endswith(".rs") and not p.startswith(left_out)]


def literal(argument, where):
    match = LITERAL.fullmatch(argument)
    assert match, f"{where}: {argument.strip()!r} is not one string literal; teach this test what it reads"
    return match.group(1)


def includes(crate, left_out=()):
    """The files a crate's sources name at compile time, relative to the repository."""
    found = set()
    for source in compiled_sources(crate, left_out):
        text = (ROOT / source).read_text()
        assert not UNFOLLOWED.search(text), f"{source} uses a macro that reads files; teach this test which"
        here = (ROOT / source).parent
        names = [here / literal(a, source) for a in INCLUDE.findall(text) + PATH_ATTRIBUTE.findall(text)]
        for argument in MIGRATE.findall(text):
            folder = literal(argument, source) if argument.strip() else "migrations"
            names.append(ROOT / members()[crate] / folder)
        for name in names:
            assert name.exists(), f"{source} reads {name}, which does not exist"
            files = tracked(relative(name))
            assert files, f"{source} reads {relative(name)}, which git does not track"
            found.update(files)
    return found


def read_by(image):
    """Every file of the repository that the build of `image` reads, and why."""
    dockerfile = f"deploy/{image}/Dockerfile"
    args = cargo_build(dockerfile)
    packages = [args[i + 1] for i, a in enumerate(args) if a == "-p"]
    selected = [args[i + 1] for i, a in enumerate(args) if a == "--bin"]
    if packages:
        roots, manifests = set(packages), None
    else:
        owners = bins()
        assert selected and all(len(owners.get(b, ())) == 1 for b in selected), args
        roots = {next(iter(owners[b])) for b in selected}
        # Without -p, cargo resolves features for every workspace member, so each manifest counts.
        manifests = [f"{d}/Cargo.toml" for d in members().values()]
    left_out = VERIFY_LEFT_OUT if image == "verify" else ()
    crates = closure(roots)
    reads = {}
    for path in [dockerfile] + BUILD + (manifests or [f"{members()[c]}/Cargo.toml" for c in crates]):
        reads[path] = "the build"
    for source in copied(dockerfile):
        if source.rstrip("/") not in CRATE_CONTEXT and source != "./":
            for path in tracked(source):
                reads[path] = f"COPY {source}"
    for crate in crates:
        assert not (ROOT / members()[crate] / "build.rs").exists() and "build" not in manifest(crate).get("package", {}), \
            f"{crate} has a build script, which may read any file; teach this test what it reads"
        assert not manifest(crate).get("lib", {}).get("proc-macro"), f"{crate} is a procedural macro"
        for path in tracked(members()[crate]):
            if not path.endswith(".md") and not path.startswith(left_out):
                reads[path] = f"crate {crate}"
        for path in includes(crate, left_out):
            reads[path] = f"included by {crate}"
    return crates, reads


def missing(paths, reads):
    return sorted(f"{path} ({why})" for path, why in reads.items() if not filtered_in(paths, path))


class ImageInputs(unittest.TestCase):
    def check(self, image, variable):
        paths = ENV[variable].split()
        crates, reads = read_by(image)
        self.assertEqual(missing(paths, reads), [], f"{variable} leaves out what the {image} build reads")
        # Every entry is needed: without it, something the build reads is left out.
        for entry in paths:
            if not entry.startswith("!"):
                with self.subTest(image=image, entry=entry):
                    self.assertTrue(missing([p for p in paths if p != entry], reads),
                                    f"{variable}: {entry} covers nothing the {image} build reads")
        return crates, reads

    def test_the_worker_inputs_cover_its_build(self):
        crates, reads = self.check("worker", "WORKER_PATHS")
        self.assertEqual(crates, {"qed-worker", "qed-verify", "qed-core", "qed-source", "qed-doi", "qed-review"})
        # The migration Job runs the worker image, so a migration alone moves the worker.
        self.assertTrue(filtered_in(ENV["WORKER_PATHS"].split(), "migrations/0999_new.sql"))
        self.assertIn("included by qed-core", {reads[p] for p in reads if p.startswith("migrations/")})
        # Markdown that a crate compiles in stays an input.
        self.assertEqual(reads.get("crates/qed-review/prompts/statement-review-v1.md"), "included by qed-review")
        # A change to the site's manifest can change the worker's features.
        self.assertIn("crates/qed-web/Cargo.toml", reads)
        for path in ("crates/qed-web/src/main.rs", "web/static/site.css", "deploy/web/Dockerfile",
                     "crates/qed-cli/src/main.rs", "docs/operations.md"):
            self.assertFalse(filtered_in(ENV["WORKER_PATHS"].split(), path), path)

    def test_the_verifier_inputs_cover_its_build(self):
        crates, reads = self.check("verify", "VERIFY_PATHS")
        self.assertEqual(crates, {"qed-verify", "qed-core", "qed-source"})
        self.assertIn("deploy/verify/environments/env-v4.33.1-core.json", reads)
        self.assertIn("crates/qed-core/tests/fixtures/licences/Apache-2.0.txt", reads)

    def test_the_scan_finds_includes_on_several_lines_and_refuses_what_it_cannot_read(self):
        text = 'let a = include_str!(\n    "../x.json"\n);\nlet b = include_bytes!(concat!(env!("OUT_DIR"), "/y"));'
        arguments = INCLUDE.findall(text)
        self.assertEqual(literal(arguments[0], "x.rs"), "../x.json")
        with self.assertRaises(AssertionError):
            literal(arguments[1], "x.rs")
        self.assertEqual(MIGRATE.findall('sqlx::migrate!("../../migrations")'), ['"../../migrations"'])
        self.assertEqual(PATH_ATTRIBUTE.findall('#[path = "lane_tests.rs"]\nmod tests;'), ['"lane_tests.rs"'])


if __name__ == "__main__":
    unittest.main()
