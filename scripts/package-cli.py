"""Package and check the standalone QED CLI for release."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import zipfile


TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
)
NOTICE_PREFIXES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE")


def version():
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--no-deps"],
        text=True,
    )
    packages = json.loads(metadata)["packages"]
    return next(package["version"] for package in packages if package["name"] == "qed-cli")


def archive_name(release, target):
    extension = "zip" if target.endswith("-msvc") else "tar.gz"
    return f"qed-{release}-{target}.{extension}"


def check(binary, directory, release):
    # Absolute executable and input paths allow the installed binary to run on its own.
    # The fresh directory has no working tree or toolchain, and PATH has no tools.
    def run(*args):
        return subprocess.check_output(
            [binary, *args], cwd=directory, env={**os.environ, "PATH": ""}, text=True
        ).strip()

    installed = run("--version")
    if installed.split()[-1:] != [release]:
        raise SystemExit(f"Expected version {release}, got {installed!r}")

    proof = directory / "Example.lean"
    source = b"theorem qed_install_example : 1 = 1 := rfl\n"
    proof.write_bytes(source)
    snapshot = directory / "proof.json"
    restored = directory / "restored"
    toolchain = "leanprover/lean4:v4.36.0"
    run("snapshot", proof, "--toolchain", toolchain, "--output", snapshot)
    run("restore", snapshot, restored)
    if (restored / "Proof.lean").read_bytes() != source:
        raise SystemExit("Restored proof differs from the original")
    if (restored / "lean-toolchain").read_text().strip() != toolchain:
        raise SystemExit("Restored proof changed the toolchain")
    print(f"Checked {installed}: standalone snapshot and restore")


def dependency_notices(build_log, workspace):
    packages = set()
    for line in build_log.read_text(encoding="utf-8").splitlines():
        event = json.loads(line)
        if event["reason"] == "compiler-artifact" and "custom-build" not in event["target"]["kind"]:
            package = Path(event["manifest_path"]).resolve().parent
            if not package.is_relative_to(workspace):
                packages.add(package)
    if not packages:
        raise SystemExit("The Cargo build recorded no third-party artifacts")

    for package in sorted(packages):
        for file in sorted(package.iterdir()):
            if file.is_file() and file.name.upper().startswith(NOTICE_PREFIXES):
                yield file, f"licenses/{package.name}/{file.name}"


def package(target, output, build_log, release):
    windows = target.endswith("-msvc")
    executable = "qed.exe" if windows else "qed"
    binary = Path("target") / target / "release" / executable
    files = [
        (binary, executable),
        (Path("LICENSE"), "LICENSE"),
        *dependency_notices(build_log, Path.cwd()),
    ]
    output.mkdir(parents=True, exist_ok=True)
    archive = output / archive_name(release, target)
    with tempfile.TemporaryDirectory(prefix="qed-cli-") as work:
        directory = Path(work).resolve()
        if windows:
            # Cargo's source archives may assign notice files a Unix-epoch timestamp.
            with zipfile.ZipFile(
                archive, "w", zipfile.ZIP_DEFLATED, strict_timestamps=False
            ) as zipped:
                for file, name in files:
                    zipped.write(file, name)
            with zipfile.ZipFile(archive) as zipped:
                zipped.extractall(directory)
        else:
            with tarfile.open(archive, "w:gz") as tar:
                for file, name in files:
                    tar.add(file, arcname=name)
            subprocess.run(
                ["tar", "-xzf", str(archive.resolve()), "-C", str(directory)], check=True
            )
        check(directory / executable, directory, release)


def manifest(directory, release, revision):
    if not re.fullmatch(r"[0-9a-f]{40}", revision):
        raise SystemExit("Pass the full release commit SHA")
    names = {archive_name(release, target) for target in TARGETS}
    if {path.name for path in directory.iterdir()} != names:
        raise SystemExit("Release needs exactly one archive for each supported target")
    metadata = directory / "release.json"
    metadata.write_text(json.dumps({"version": release, "commit": revision}) + "\n")
    checksums = []
    for path in sorted([*(directory / name for name in names), metadata]):
        with path.open("rb") as source:
            checksum = hashlib.file_digest(source, "sha256").hexdigest()
        checksums.append(f"{checksum}  {path.name}\n")
    (directory / "SHA256SUMS").write_text("".join(checksums))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    operations = parser.add_subparsers(dest="operation", required=True)
    pack = operations.add_parser("package")
    pack.add_argument("target", choices=TARGETS)
    pack.add_argument("directory", type=Path)
    pack.add_argument("build_log", type=Path)
    pack.add_argument("--version")
    release = operations.add_parser("manifest")
    release.add_argument("directory", type=Path)
    release.add_argument("commit")
    release.add_argument("--version", required=True)
    args = parser.parse_args()

    actual = version()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", actual):
        raise SystemExit(f"Expected a stable QED CLI version, got {actual!r}")
    if args.version is not None and actual != args.version:
        raise SystemExit(f"Requested version {args.version!r}, but Cargo declares {actual!r}")
    if args.operation == "package":
        package(args.target, args.directory, args.build_log, actual)
    else:
        manifest(args.directory, actual, args.commit)


if __name__ == "__main__":
    main()
