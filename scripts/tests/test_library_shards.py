"""Behaviour of scripts/library-shards.py, which splits a library's problem modules into shards and
checks that each shard hands on only the outputs of its own modules (ADR 0020)."""

import contextlib
import importlib.util
import io
import json
import os
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

from support import SCRIPTS

SPEC = importlib.util.spec_from_file_location("library_shards", SCRIPTS / "library-shards.py")
shards_tool = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(shards_tool)

# Two groups that import each other, and one module alone. Comments, escaped names, `prelude`,
# `meta`, `all` and a core import are all parts of a header. A doc comment or `public section`
# ends it, so what follows is no import.
SOURCES = {
    "Util.lean": "module\npublic import Base\n",
    "Probs/A/1.lean": "module\n\npublic import Util\n",
    "Probs/A/2.lean": (
        "/- Copyright -/\nmodule\n-- line\npublic import Probs.A.«1»\n/- a /- nested -/ comment -/\n"
        "import all Base.C\n\n/-! # Problem 2 -/\nimport Probs.Missing\n"
    ),
    "Probs/A/3.lean": "prelude\nimport Init.Core\npublic import Util\n",
    "Probs/math.0608/P.lean": "module\npublic meta import Probs.A.«3»\npublic section\nimport Probs.Missing\n",
    "Probs/Q.lean": "module\npublic import Util\n/-- doc -/\ntheorem q : True := trivial\n",
    "Probs/README.md": "not a module\n",
    ".lake/packages/basepkg/Base.lean": "module\n",
    ".lake/packages/basepkg/Base/C.lean": "module\n",
}
SHARD_0 = ["Probs/A/1", "Probs/A/2", "Probs/Q"]
SHARD_1 = ["Probs/A/3", "Probs/math.0608/P"]
EXTENSIONS = ["olean", "olean.hash", "ilean", "olean.server", "ir.sig", "trace"]


class LibraryShards(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.root = self.tmp / "v1-test"
        self.workspace = self.root / "workspace"
        self.write(SOURCES)
        (self.workspace / ".lake/build/lib/lean").mkdir(parents=True)
        (self.workspace / ".lake/build/ir").mkdir(parents=True)
        user = shards_tool.BUILD_USER
        shards_tool.BUILD_USER = (os.getuid(), os.getgid())
        self.addCleanup(setattr, shards_tool, "BUILD_USER", user)

    def write(self, files):
        for name, text in files.items():
            path = self.workspace / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)

    def run_tool(self, *args):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                status = shards_tool.main(["library-shards.py", *map(str, args)])
            except SystemExit as exit:
                status = exit.code
        return status, out.getvalue(), err.getvalue()

    def ok(self, *args):
        status, out, err = self.run_tool(*args)
        self.assertEqual(status, 0, err)
        return out

    def refused(self, *args, because):
        status, _, err = self.run_tool(*args)
        self.assertEqual(status, 1, err)
        self.assertIn(because, err)

    def plan(self, shard, count=2):
        return [line.removesuffix(".lean") for line in self.ok("plan", self.root, "Probs", count, shard).split()]

    # The header

    def test_reads_only_the_imports_of_the_header(self):
        imports = shards_tool.header_imports
        self.assertEqual(imports(SOURCES["Probs/A/2.lean"]), [("Probs", "A", "1"), ("Base", "C")])
        self.assertEqual(imports(SOURCES["Probs/math.0608/P.lean"]), [("Probs", "A", "3")])
        self.assertEqual(imports("import Mathlib.«Data.X».Y'\n"), [("Mathlib", "Data.X", "Y'")])
        self.assertEqual(imports("public def x := 1\nimport A\n"), [])
        self.assertEqual(imports("--\nimport A--\nimport B"), [("A",), ("B",)])
        with self.assertRaises(ValueError):
            imports("/- unterminated\nimport A\n")

    # The split

    def test_modules_that_import_each_other_share_a_shard(self):
        self.assertEqual(self.plan(0), SHARD_0)
        self.assertEqual(self.plan(1), SHARD_1)
        self.assertEqual(self.plan(0), SHARD_0, "the split is the same in every job")
        self.assertEqual(self.plan(0, count=1), sorted(SHARD_0 + SHARD_1))

    def test_refuses_a_split_with_an_empty_shard(self):
        self.refused("plan", self.root, "Probs", 4, 0, because="4 shards for 3 groups")
        self.refused("plan", self.root, "Probs", 2, 2, because="shard 2 of 2")

    def test_refuses_sources_whose_outputs_or_imports_are_unclear(self):
        self.write({"Probs/R.x.lean": "module\n"})
        self.refused("plan", self.root, "Probs", 2, 0, because="a module file name with a dot")
        (self.workspace / "Probs/R.x.lean").unlink()
        self.write({"Probs/S.lean": "import Probs.T\n"})
        self.refused("plan", self.root, "Probs", 2, 0, because="Probs/S imports Probs/T")
        (self.workspace / "Probs/S.lean").unlink()
        (self.workspace / "Probs/L.lean").symlink_to(self.workspace / "Probs/Q.lean")
        self.refused("plan", self.root, "Probs", 2, 0, because="is a link")

    def test_the_base_builds_every_module_outside_the_directory_that_a_shard_imports(self):
        self.assertEqual(self.ok("base", self.root, "Probs").split(), [".lake/packages/basepkg/Base/C.lean", "Util.lean"])
        self.write({".lake/packages/other/Util.lean": "module\n"})
        self.refused("base", self.root, "Probs", because="imports Util, found as")
        (self.workspace / ".lake/packages/other/Util.lean").unlink()
        (self.workspace / ".lake/packages/basepkg/Base/C.lean").unlink()
        self.refused("base", self.root, "Probs", because="imports Base/C, found as no source file")

    # What a shard hands on

    def build(self, modules, extensions=EXTENSIONS):
        for module in modules:
            for extension in extensions:
                self.write({f".lake/build/lib/lean/{module}.{extension}": "x"})
            self.write({f".lake/build/ir/{module}.c": "x", f".lake/build/ir/{module}.setup.json": "{}"})

    def outputs(self, shard=0):
        snapshot = self.tmp / "snapshot.json"
        self.ok("snapshot", self.root, snapshot)
        return snapshot

    def test_a_shard_hands_on_the_outputs_of_its_own_modules(self):
        snapshot = self.outputs()
        self.build(SHARD_0)
        listed = self.ok("outputs", self.root, "Probs", 2, 0, snapshot).split("\0")
        self.assertEqual(listed[-1], "")
        listed = listed[:-1]
        self.assertIn("v1-test/workspace/.lake/build/lib/lean/Probs/A/2.olean.server", listed)
        self.assertIn("v1-test/workspace/.lake/build/ir/Probs/Q.setup.json", listed)
        self.assertIn("v1-test/workspace/.lake/build/lib/lean/Probs", listed)
        self.assertEqual(len(listed), 3 * (len(EXTENSIONS) + 2) + 4)
        self.assertEqual(listed, sorted(listed), "a directory comes before what is in it")

    def test_a_shard_hands_on_nothing_else(self):
        cases = [
            ("another shard's module", lambda: self.build(["Probs/A/3"]), "not an output of a module of shard 0"),
            ("a base module", lambda: self.write({".lake/build/lib/lean/Util.olean": "x"}), "not an output"),
            ("a package", lambda: self.write({".lake/packages/basepkg/x": "x"}), "not an output"),
            ("a changed source", lambda: self.write({"Util.lean": "changed\n"}), "the build changed workspace/Util.lean"),
            ("a removed source", lambda: (self.workspace / "Probs/README.md").unlink(), "the build removed"),
            ("a link", lambda: (self.workspace / ".lake/build/lib/lean/Probs/Q.ilean.hash").symlink_to("/etc/passwd"),
             "neither a file nor a directory"),
            ("a directory elsewhere", lambda: (self.workspace / ".lake/build/lib/lean/Other").mkdir(), "unexpected new directory"),
        ]
        for what, change, because in cases:
            with self.subTest(what):
                self.setUp()
                snapshot = self.outputs()
                self.build(SHARD_0)
                change()
                self.refused("outputs", self.root, "Probs", 2, 0, snapshot, because=because)

    def test_every_module_of_the_shard_has_its_olean(self):
        snapshot = self.outputs()
        self.build(SHARD_0[:2])
        self.build(["Probs/Q"], extensions=["ilean", "trace"])
        self.refused("outputs", self.root, "Probs", 2, 0, snapshot, because="built no .olean for Probs/Q")

    # The union of the shards

    def archive(self, shard, members, archives=None):
        archives = archives or self.tmp / "archives"
        archives.mkdir(exist_ok=True)
        plain = archives / f"shard-{shard}.tar"
        with tarfile.open(plain, "w", format=tarfile.PAX_FORMAT) as tar:
            for name, kind in members:
                info = tarfile.TarInfo(name)
                info.uid = info.gid = 65534
                info.type = kind
                if kind == tarfile.SYMTYPE:
                    info.linkname = "/etc/passwd"
                tar.addfile(info, io.BytesIO(b"") if kind == tarfile.REGTYPE else None)
        subprocess.run(["zstd", "-q", "--rm", "-f", str(plain)], check=True)
        return archives

    def members(self, modules, extensions=("olean", "ilean")):
        prefix = "v1-test/workspace/.lake/build/lib/lean"
        found = [(f"{prefix}/Probs", tarfile.DIRTYPE), (f"{prefix}/Probs/A", tarfile.DIRTYPE)]
        found += [(f"{prefix}/{m}.{e}", tarfile.REGTYPE) for m in modules for e in extensions]
        return found

    def union(self, first, second, *, because=None):
        shards_tool.BUILD_USER = (65534, 65534)
        self.archive(0, first)
        archives = self.archive(1, second)
        if because:
            self.refused("union", self.root, "Probs", 2, archives, because=because)
        else:
            self.ok("union", self.root, "Probs", 2, archives)

    def test_the_union_takes_each_file_from_one_shard(self):
        self.union(self.members(SHARD_0), self.members(SHARD_1))

    def test_the_union_refuses_overlap_and_foreign_files(self):
        olean = "v1-test/workspace/.lake/build/lib/lean/Probs/A/1.olean"
        base = "v1-test/workspace/.lake/build/lib/lean/Util.olean"
        cases = [
            ("a file in two shards", self.members(SHARD_0), self.members(SHARD_1) + [(olean, tarfile.REGTYPE)],
             "comes twice, from shard 0 and shard 1"),
            ("a file twice in one shard", self.members(SHARD_0) + [(olean, tarfile.REGTYPE)], self.members(SHARD_1),
             "comes twice, from shard 0 and shard 0"),
            ("a module of the other shard", self.members(SHARD_0), self.members(SHARD_1) + self.members(["Probs/Q"], ["ir.sig"]),
             "not an output of one of its modules"),
            ("a base output", self.members(SHARD_0) + [(base, tarfile.REGTYPE)], self.members(SHARD_1), "not an output"),
            ("a missing olean", self.members(SHARD_0), self.members(SHARD_1, ["ilean"]), "shard 1 has no .olean for Probs/A/3"),
            ("a link", self.members(SHARD_0) + [(olean + ".hash", tarfile.SYMTYPE)], self.members(SHARD_1), "neither a file"),
            ("a path outside", self.members(SHARD_0) + [("v1-other/workspace/x", tarfile.REGTYPE)], self.members(SHARD_1),
             "unexpected path"),
        ]
        for what, first, second, because in cases:
            with self.subTest(what):
                self.setUp()
                self.union(first, second, because=because)

    def test_the_union_refuses_a_file_the_base_has(self):
        self.write({".lake/build/lib/lean/Probs/Q.ilean": "base"})
        self.union(self.members(SHARD_0), self.members(SHARD_1), because="is already in the base")

    def test_the_union_reads_exactly_one_archive_per_shard(self):
        archives = self.archive(0, self.members(SHARD_0))
        shards_tool.BUILD_USER = (65534, 65534)
        self.refused("union", self.root, "Probs", 2, archives, because="expected the archives")
        self.archive(1, self.members(SHARD_1))
        (archives / "shard-2.tar.zst").write_bytes(b"")
        self.refused("union", self.root, "Probs", 2, archives, because="expected the archives")

    def test_the_snapshot_records_what_a_build_could_change(self):
        snapshot = self.outputs()
        entries = json.loads(snapshot.read_text())
        mode, uid, gid, size, mtime = entries["workspace/Util.lean"]
        self.assertEqual(size, len(SOURCES["Util.lean"]))
        self.assertEqual(mtime, os.stat(self.workspace / "Util.lean").st_mtime_ns)


if __name__ == "__main__":
    unittest.main()
