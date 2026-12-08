#!/usr/bin/env python3
"""Splits the problem modules of a library recipe into shards that build in parallel jobs of the
Library images workflow, and checks what each shard wrote (ADR 0020).

    library-shards.py base <root> <dir>
        The source files outside <dir> that modules under <dir> import. The base job builds them,
        so that no shard builds anything but its own modules.
    library-shards.py plan <root> <dir> <shards> <shard>
        The source files of shard <shard> (counted from 0) of <shards>.
    library-shards.py snapshot <root> <file>
        Records each path under <root> with its type, mode, owner, size and modification time.
    library-shards.py outputs <root> <dir> <shards> <shard> <snapshot>
        Compares <root> with the snapshot taken before the shard's build, and prints the paths
        the build added, NUL-separated and relative to the parent of <root>, for tar. Fails when
        the build changed or removed a path, or added one that is not an output of the shard's
        own modules, or left one of them without its .olean.
    library-shards.py union <root> <dir> <shards> <archives>
        Checks <archives>/shard-<k>.tar.zst for each shard k before they are unpacked into
        <root>: each file is an output of a module of shard k, is in no other archive and is not
        in <root> yet, and every module of shard k has its .olean.

<root> is the environment directory /opt/env/<id>, with the Lake workspace in <root>/workspace.
Source files are relative to the workspace, one per line. A module that imports another module
under <dir> is in the same shard as it, so a shard never builds a module of another shard. The
split depends only on the sources, so every job of a run computes the same one.
"""

import json
import os
import re
import stat
import subprocess
import sys
import tarfile

# Lean's core libraries, which come with the toolchain and are never built here.
CORE = {"Init", "Std", "Lean", "Lake"}
# The user and group the build containers run as. Every path a build adds belongs to them.
BUILD_USER = (65534, 65534)
# Where Lake writes a module's outputs, relative to its package: <dir>/<module path>.<ext>.
OUTPUT_DIRS = (".lake/build/lib/lean", ".lake/build/ir")
# A source path Lake reads as a file, never as an option or a package or module target.
PART = r"[A-Za-z0-9_][A-Za-z0-9_.-]*"
SOURCE = re.compile(rf"(\.lake/packages/[A-Za-z0-9_-]+/)?{PART}(/{PART})*\.lean")
EXTENSION = re.compile(r"[a-z]+(\.[a-z]+)*")


def fail(message):
    print(f"FAIL: {message}", file=sys.stderr)
    sys.exit(1)


def header_imports(text):
    """The modules a Lean file's header imports, each a tuple of name parts.

    The header is `[module] [prelude]` and then `[public] [meta] import [all] <name>` any number of
    times (Lean.Parser.Module.header). Comments may come between; a doc comment or any other
    command ends it.
    """
    pos = 0

    def skip():
        nonlocal pos
        while pos < len(text):
            if text[pos].isspace():
                pos += 1
            elif text.startswith("--", pos):
                end = text.find("\n", pos)
                pos = len(text) if end < 0 else end + 1
            elif text.startswith("/-", pos) and not text.startswith(("/--", "/-!"), pos):
                depth, pos = 1, pos + 2
                while depth:
                    if pos >= len(text):
                        raise ValueError("unterminated comment")
                    if text.startswith("/-", pos):
                        depth, pos = depth + 1, pos + 2
                    elif text.startswith("-/", pos):
                        depth, pos = depth - 1, pos + 2
                    else:
                        pos += 1
            else:
                return

    def keyword(word):
        nonlocal pos
        skip()
        if re.compile(rf"{word}(?![\w'!?])").match(text, pos):
            pos += len(word)
            return True
        return False

    def name():
        nonlocal pos
        skip()
        match = re.compile(r"(«[^»\n]*»|[\w'!?]+)(\.(«[^»\n]*»|[\w'!?]+))*").match(text, pos)
        if not match:
            raise ValueError(f"no module name after import at offset {pos}")
        pos = match.end()
        parts = re.findall(r"«([^»\n]*)»|([\w'!?]+)", match.group(0))
        return tuple(escaped or plain for escaped, plain in parts)

    keyword("module")
    keyword("prelude")
    found = []
    while True:
        start = pos
        keyword("public")
        keyword("meta")
        if not keyword("import"):
            pos = start
            return found
        keyword("all")
        found.append(name())


class Library:
    """The modules under <dir> of a workspace and the imports of each."""

    def __init__(self, root, directory):
        self.root = os.path.abspath(root)
        self.workspace = os.path.join(self.root, "workspace")
        if not re.fullmatch(PART, directory) or "." in directory:
            fail(f"'{directory}' is not a plain directory name")
        self.directory = directory
        top = os.path.join(self.workspace, directory)
        if os.path.islink(top) or not os.path.isdir(top):
            fail(f"{top} is not a directory")
        self.modules = {}  # module path (relative, without .lean) -> imported module paths
        for parent, dirs, files in os.walk(top):
            for entry in dirs + files:
                if os.path.islink(os.path.join(parent, entry)):
                    fail(f"{os.path.join(parent, entry)} is a link")
            for file in files:
                if not file.endswith(".lean"):
                    continue
                source = os.path.relpath(os.path.join(parent, file), self.workspace)
                if not SOURCE.fullmatch(source) or source.startswith(".lake/"):
                    fail(f"unexpected source path {source}")
                # A dot in a file's stem would make <module>.<ext> outputs ambiguous.
                if "." in file[: -len(".lean")]:
                    fail(f"{source}: a module file name with a dot is not supported")
                with open(os.path.join(parent, file), encoding="utf-8") as handle:
                    try:
                        imports = header_imports(handle.read())
                    except ValueError as error:
                        fail(f"{source}: {error}")
                self.modules[source[: -len(".lean")]] = ["/".join(parts) for parts in imports]
        if not self.modules:
            fail(f"no modules under {directory}")
        for module, imports in self.modules.items():
            for imported in imports:
                if imported.split("/")[0] == directory and imported not in self.modules:
                    fail(f"{module} imports {imported}, which is not a source file under {directory}")

    def externals(self):
        """Source files of the modules outside <dir> that modules under <dir> import."""
        packages = os.path.join(self.workspace, ".lake", "packages")
        bases = [""] + [f".lake/packages/{name}/" for name in sorted(os.listdir(packages))]
        found = set()
        for module, imports in sorted(self.modules.items()):
            for imported in imports:
                if imported in self.modules or imported.split("/")[0] in CORE:
                    continue
                candidates = [base + imported + ".lean" for base in bases]
                existing = [c for c in candidates if os.path.isfile(os.path.join(self.workspace, c))]
                if len(existing) != 1:
                    fail(f"{module} imports {imported}, found as {existing or 'no source file'}")
                if not SOURCE.fullmatch(existing[0]):
                    fail(f"unexpected source path {existing[0]}")
                found.add(existing[0])
        return sorted(found)

    def shards(self, count):
        """The modules of each shard: whole groups of modules that import each other, largest
        group first, each to the shard with the fewest modules so far."""
        parent = {m: m for m in self.modules}

        def find(m):
            while parent[m] != m:
                parent[m] = parent[parent[m]]
                m = parent[m]
            return m

        for module, imports in self.modules.items():
            for imported in imports:
                if imported in self.modules:
                    a, b = sorted((find(module), find(imported)))
                    parent[b] = a
        groups = {}
        for module in sorted(self.modules):
            groups.setdefault(find(module), []).append(module)
        if count < 1 or count > len(groups):
            fail(f"{count} shards for {len(groups)} groups of modules")
        shards = [[] for _ in range(count)]
        for group in sorted(groups.values(), key=lambda g: (-len(g), g[0])):
            smallest = min(range(count), key=lambda k: (len(shards[k]), k))
            shards[smallest].extend(group)
        return [sorted(s) for s in shards]

    def owner(self, path):
        """The module whose output `path` (relative to the workspace) is, or None."""
        for prefix in OUTPUT_DIRS:
            if not path.startswith(f"{prefix}/{self.directory}/"):
                continue
            rest = path[len(prefix) + 1 :]
            directory, _, file = rest.rpartition("/")
            stem, dot, extension = file.partition(".")
            if dot and EXTENSION.fullmatch(extension):
                module = f"{directory}/{stem}"
                return (module, extension) if module in self.modules else None
        return None

    def output_directory(self, path):
        """Whether `path` is a directory under which only these modules' outputs go."""
        return any(path == f"{p}/{self.directory}" or path.startswith(f"{p}/{self.directory}/") for p in OUTPUT_DIRS)


def walk(root):
    def refuse(error):
        raise error

    entries = {}
    for parent, dirs, files in os.walk(root, onerror=refuse):
        for entry in dirs + files:
            path = os.path.join(parent, entry)
            info = os.lstat(path)
            size = 0 if stat.S_ISDIR(info.st_mode) else info.st_size
            entries[os.path.relpath(path, root)] = [info.st_mode, info.st_uid, info.st_gid, size, info.st_mtime_ns]
    return entries


def outputs(library, count, shard, snapshot):
    with open(snapshot) as handle:
        before = json.load(handle)
    after = walk(library.root)
    mine = set(library.shards(count)[shard])
    for path in sorted(before):
        if path not in after:
            fail(f"the build removed {path}")
        old, new = before[path], after[path]
        if stat.S_IFMT(old[0]) != stat.S_IFMT(new[0]):
            fail(f"the build replaced {path}")
        # A directory changes when entries are added to it; its contents are what is checked.
        if not stat.S_ISDIR(new[0]) and old != new:
            fail(f"the build changed {path}")
    added, oleans = [], set()
    for path in sorted(set(after) - set(before)):
        mode, uid, gid = after[path][:3]
        if not path.startswith("workspace/") or (uid, gid) != BUILD_USER:
            fail(f"unexpected new path {path}")
        relative = path[len("workspace/") :]
        if stat.S_ISDIR(mode):
            if not library.output_directory(relative):
                fail(f"unexpected new directory {path}")
        elif stat.S_ISREG(mode):
            owner = library.owner(relative)
            if owner is None or owner[0] not in mine:
                fail(f"{path} is not an output of a module of shard {shard}")
            if owner[1] == "olean":
                oleans.add(owner[0])
        else:
            fail(f"{path} is neither a file nor a directory")
        added.append(os.path.join(os.path.basename(library.root), path))
    if mine - oleans:
        fail(f"shard {shard} built no .olean for {sorted(mine - oleans)[0]}")
    sys.stdout.write("".join(f"{path}\0" for path in added))


def check_member(library, shard, mine, owners, prefix, member):
    """Checks one member of a shard's archive. Returns the module whose .olean it is, if any."""
    name = member.name.rstrip("/")
    if not name.startswith(prefix) or ".." in name.split("/"):
        fail(f"shard {shard}: unexpected path {member.name}")
    if (member.uid, member.gid) != BUILD_USER:
        fail(f"shard {shard}: {name} does not belong to the build user")
    relative = name[len(prefix) :]
    if member.isdir():
        if not library.output_directory(relative):
            fail(f"shard {shard}: unexpected directory {name}")
        return None
    if not member.isreg():
        fail(f"shard {shard}: {name} is neither a file nor a directory")
    if relative in owners:
        fail(f"{name} comes twice, from shard {owners[relative]} and shard {shard}")
    owners[relative] = shard
    owner = library.owner(relative)
    if owner is None or owner[0] not in mine:
        fail(f"shard {shard}: {name} is not an output of one of its modules")
    if os.path.lexists(os.path.join(library.workspace, relative)):
        fail(f"shard {shard}: {name} is already in the base")
    return owner[0] if owner[1] == "olean" else None


def union(library, count, archives):
    names = sorted(os.listdir(archives))
    expected = sorted(f"shard-{k}.tar.zst" for k in range(count))
    if names != expected:
        fail(f"expected the archives {expected}, found {names}")
    prefix = f"{os.path.basename(library.root)}/workspace/"
    owners = {}
    for shard, modules in enumerate(library.shards(count)):
        mine, oleans = set(modules), set()
        archive = os.path.join(archives, f"shard-{shard}.tar.zst")
        unpack = subprocess.Popen(["zstd", "--decompress", "--stdout", "--", archive], stdout=subprocess.PIPE)
        try:
            with tarfile.open(fileobj=unpack.stdout, mode="r|") as tar:
                for member in tar:
                    olean = check_member(library, shard, mine, owners, prefix, member)
                    if olean:
                        oleans.add(olean)
            # Read the padding after the end of the archive, so that zstd ends normally.
            while unpack.stdout.read(1 << 20):
                pass
        finally:
            unpack.stdout.close()
            status = unpack.wait()
        if status != 0:
            fail(f"cannot read {archive}")
        if mine - oleans:
            fail(f"shard {shard} has no .olean for {sorted(mine - oleans)[0]}")
    print(f"{len(owners)} files from {count} shards, each from one shard", file=sys.stderr)


def number(text, what):
    if not re.fullmatch(r"0|[1-9][0-9]{0,3}", text):
        fail(f"{what} must be a number, not '{text}'")
    return int(text)


def main(argv):
    command, args = (argv[1], argv[2:]) if len(argv) > 1 else ("", [])
    shapes = {"base": 2, "plan": 4, "snapshot": 2, "outputs": 5, "union": 4}
    if shapes.get(command) != len(args):
        print(__doc__, file=sys.stderr)
        return 2
    if command == "snapshot":
        with open(args[1], "w") as handle:
            json.dump(walk(os.path.abspath(args[0])), handle)
        return 0
    library = Library(args[0], args[1])
    if command == "base":
        print("\n".join(library.externals()))
        return 0
    count = number(args[2], "the number of shards")
    if command == "union":
        union(library, count, args[3])
        return 0
    shard = number(args[3], "the shard")
    if shard >= count:
        fail(f"shard {shard} of {count}")
    if command == "plan":
        modules = library.shards(count)
        sizes = ", ".join(str(len(m)) for m in modules)
        print(f"{len(library.modules)} modules in {count} shards of {sizes}", file=sys.stderr)
        print("\n".join(f"{m}.lean" for m in modules[shard]))
    else:
        outputs(library, count, shard, args[4])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
