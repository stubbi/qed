#!/usr/bin/env python3
"""Held inventory of ordinary, trusted local Lean 4.33.1 build outputs.

Do not point this tool at uploaded or adversarial files. The pinned Lean module
reader is a native data reader, not an isolation boundary. This is metadata
evidence only, not package admission, kernel replay or a proof verdict.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
COMMIT = "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
VERSION = "4.33.1"
PARTS = ("olean", "olean.server", "olean.private", "ir.sig", "ir")
MAX_MODULES = 24
MAX_ENTRIES = 4096
MAX_PART_BYTES = 32 * 1024 * 1024
MAX_TOTAL_BYTES = 128 * 1024 * 1024
MAX_OUTPUT_BYTES = 1024 * 1024
DEADLINE_SECONDS = 120


class InventoryError(Exception):
    pass


def digest_bytes(data):
    return hashlib.sha256(data).hexdigest()


def validate_modules(modules):
    if not 1 <= len(modules) <= MAX_MODULES or len(set(modules)) != len(modules):
        raise InventoryError(f"provide one to {MAX_MODULES} distinct expected modules")
    for module in modules:
        if len(module) > 128 or not re.fullmatch(
            r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*){0,15}", module
        ):
            raise InventoryError("unsupported ordinary module name")
    return sorted(modules)


def part_path(module, role):
    return Path(module.replace(".", "/") + "." + role)


def sidecar_path(path):
    return path.with_name(path.name + ".hash")


def discover(root, modules):
    expected = {
        path
        for module in modules
        for role in PARTS
        for path in (part_path(module, role), sidecar_path(part_path(module, role)))
    }
    found = set()
    entries = 0
    pending = [(root, 0)]
    while pending:
        directory, depth = pending.pop()
        if depth > 16:
            raise InventoryError("research inventory directory depth bound exceeded")
        with os.scandir(directory) as children:
            for child in children:
                entries += 1
                if entries > MAX_ENTRIES:
                    raise InventoryError("research inventory entry bound exceeded")
                path = Path(child.path)
                if child.is_symlink():
                    raise InventoryError("research fixture contains a symbolic link")
                if child.is_dir(follow_symlinks=False):
                    pending.append((path, depth + 1))
                    continue
                if not child.is_file(follow_symlinks=False):
                    raise InventoryError("research fixture contains a nonregular file")
                relative = path.relative_to(root)
                name = child.name
                # Fail on orphan or unrecognized module-related files, including hash sidecars.
                if name.endswith((".olean", ".ir")) or ".olean." in name or ".ir." in name:
                    if relative not in expected:
                        raise InventoryError(f"unexpected module part: {relative}")
                    found.add(relative)
    result = {}
    for module in modules:
        roles = [role for role in PARTS if part_path(module, role) in found]
        if roles not in ([PARTS[0]], list(PARTS)):
            raise InventoryError(f"incomplete part inventory for {module}")
        for role in PARTS:
            path = part_path(module, role)
            if sidecar_path(path) in found and path not in found:
                raise InventoryError(f"hash sidecar without module part for {module}")
        result[module] = [
            (role, part_path(module, role), sidecar_path(part_path(module, role)) in found)
            for role in roles
        ]
    return result


def file_identity(st):
    return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns


def snapshot_file(root, snapshot, relative, limit):
    source = root / relative
    target = snapshot / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    # Ordinary frozen local build files only. Copy and hash the exact input used by the reader.
    fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(fd, "rb") as src:
        before = os.fstat(src.fileno())
        if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= limit:
            raise InventoryError(f"invalid or oversized module artifact: {relative}")
        digest = hashlib.sha256()
        size = 0
        with target.open("xb") as dst:
            while chunk := src.read(1024 * 1024):
                size += len(chunk)
                if size > before.st_size:
                    raise InventoryError("module artifact changed while reading")
                digest.update(chunk)
                dst.write(chunk)
        after = os.fstat(src.fileno())
    if size != before.st_size or file_identity(before) != file_identity(after):
        raise InventoryError("module artifact changed while reading")
    if file_identity(source.stat(follow_symlinks=False)) != file_identity(before):
        raise InventoryError("module artifact path changed while reading")
    return {
        "path": relative.as_posix(),
        "mode": stat.S_IMODE(before.st_mode),
        "bytes": size,
        "sha256": digest.hexdigest(),
    }


def binary_digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def run_checked(args, cwd, env, timeout):
    result = subprocess.run(args, cwd=cwd, env=env, timeout=timeout, capture_output=True)
    if result.returncode:
        # The source and compiled data are trusted local fixtures. Bound the diagnostic as well.
        diagnostic = (result.stderr or result.stdout)[-4096:].decode(errors="replace").strip()
        raise InventoryError(f"pinned Lean command failed ({result.returncode}): {diagnostic}")
    if len(result.stdout) > MAX_OUTPUT_BYTES:
        raise InventoryError("research reader output exceeds its bound")
    return result.stdout.decode("utf-8")


def toolchain(lean_root, cwd, env, reader):
    lean = lean_root / "bin/lean"
    lake = lean_root / "bin/lake"
    version = run_checked([str(lean), "--version"], cwd, env, 10).strip()
    commit = run_checked([str(lean), "--githash"], cwd, env, 10).strip()
    if f"version {VERSION}," not in version or commit != COMMIT:
        raise InventoryError("the research reader requires exact Lean 4.33.1 at its pinned commit")
    lake_version = run_checked([str(lake), "--version"], cwd, env, 10).strip()
    if COMMIT[:7] not in lake_version or f"Lean version {VERSION}" not in lake_version:
        raise InventoryError("the research reader requires the matching Lake binary")
    return {
        "lean_version": version,
        "lean_commit": commit,
        "lean_binary_sha256": binary_digest(lean),
        "lake_version": lake_version,
        "lake_binary_sha256": binary_digest(lake),
        "reader_sha256": binary_digest(reader),
        "inventory_api_source_sha256": {
            name: binary_digest(lean_root / "src/lean" / name)
            for name in (
                "Lean/Environment.lean",
                "Lean/Setup.lean",
                "LeanIR.lean",
                "Lake/Lake/Build/Trace.lean",
                "Lake/Lake/Build/Actions.lean",
            )
        },
    }


def inventory(lean_root, lib_root, modules):
    modules = validate_modules(modules)
    lean_root = lean_root.resolve(strict=True)
    lib_root = lib_root.resolve(strict=True)
    if not lib_root.is_dir():
        raise InventoryError("library root is not a directory")
    files = discover(lib_root, modules)
    deadline = time.monotonic() + DEADLINE_SECONDS
    with tempfile.TemporaryDirectory(prefix="qed-module-inventory-") as temp:
        work = Path(temp)
        home = work / "home"
        home.mkdir()
        snapshot = work / "snapshot"
        snapshot.mkdir()
        reader = work / "ModuleInventory.lean"
        shutil.copyfile(HERE / "ModuleInventory.lean", reader)
        # No package import path or package configuration enters the trusted reader's environment.
        env = {"PATH": f"{lean_root}/bin:/usr/bin:/bin", "HOME": str(home), "LC_ALL": "C"}
        identity = toolchain(lean_root, work, env, reader)
        total = 0
        records = {}
        for module in modules:
            parts = []
            for role, relative, has_sidecar in files[module]:
                record = snapshot_file(lib_root, snapshot, relative, min(MAX_PART_BYTES, MAX_TOTAL_BYTES - total))
                total += record["bytes"]
                record["role"] = role
                record["lake_hash_sidecar"] = None
                if has_sidecar:
                    sidecar = sidecar_path(relative)
                    side = snapshot_file(lib_root, snapshot, sidecar, min(16, MAX_TOTAL_BYTES - total))
                    total += side["bytes"]
                    side["value"] = (snapshot / sidecar).read_text(encoding="ascii")
                    if not re.fullmatch(r"[0-9a-f]{16}", side["value"]):
                        raise InventoryError(f"invalid Lake hash sidecar: {sidecar}")
                    record["lake_hash_sidecar"] = side
                parts.append(record)
            records[module] = parts

        output = []
        for module in modules:
            if deadline <= time.monotonic():
                raise InventoryError("research inventory deadline exceeded")
            paths = [str(snapshot / p["path"]) for p in records[module]]
            parsed = json.loads(run_checked(
                [str(lean_root / "bin/lean"), "-M", "1024", "-j", "1",
                 "--run", str(reader), module, *paths],
                work, env, min(30, deadline - time.monotonic()),
            ))
            expected_roles = [p["role"] for p in records[module]]
            if parsed["module"] != module or [p["role"] for p in parsed["parts"]] != expected_roles:
                raise InventoryError("reader's part inventory does not match its measured inputs")
            for part, evidence in zip(parsed["parts"], records[module], strict=True):
                if not re.fullmatch(r"[0-9a-f]{16}", part["lake_hash"]):
                    raise InventoryError("reader returned an invalid Lake hash")
                side = evidence["lake_hash_sidecar"]
                if side is not None and side["value"] != part["lake_hash"]:
                    raise InventoryError(f"Lake hash disagrees with independently computed bytes: {side['path']}")
                part.update(evidence)
            output.append(parsed)
        result = {
            "schema": "qed.research.module-inventory/v1",
            "scope": "trusted-local-research",
            "toolchain": identity,
            "modules": output,
        }
        if len(json.dumps(result, ensure_ascii=False).encode("utf-8")) > MAX_OUTPUT_BYTES:
            raise InventoryError("aggregate inventory metadata exceeds its bound")
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lean-root", type=Path, required=True, help="trusted local Lean 4.33.1 distribution")
    parser.add_argument("--lib-root", type=Path, required=True, help="frozen local benign Lake lib/lean directory")
    parser.add_argument("modules", nargs="+", help="complete expected ordinary module set in this root")
    args = parser.parse_args()
    try:
        result = inventory(args.lean_root, args.lib_root, args.modules)
        print(json.dumps(result, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
    except (InventoryError, OSError, ValueError, subprocess.TimeoutExpired, KeyError, TypeError) as error:
        print(f"module inventory refused: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
