#!/usr/bin/env python3
"""Check signed images online, then build or reproduce the FC table offline."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import uuid

HERE = Path(__file__).resolve().parent
ENV = "v4.33.1-fc-9097e2f9"
SHA = "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef"
IMAGE = f"ghcr.io/stubbi/qed-env@sha256:{SHA}"
# ADR 0033. The signing run (47990341868) qualified the earlier repack.
SIGNING_COMMIT = "55f022f036bfcff6ed32034c968fa2e20ec6e16d"
LEAN = "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
RECIPE = HERE.parents[2] / "deploy/environments" / ENV
LIBRARY = f"/opt/env/{ENV}"
MODULES = 10877  # ADR 0048 counted this exact repacked image.
CORE = ["Init", "Std", "Lean", "Lake"]


def docker(*args, timeout=120):
    return subprocess.run(["docker", *args], check=True, text=True, stdout=subprocess.PIPE,
                          timeout=timeout).stdout.strip()


def check_verifier(verify):
    if not re.fullmatch(r"ghcr\.io/stubbi/qed-verify@sha256:[0-9a-f]{64}", verify):
        raise ValueError("give the reviewed qed-verify image by digest")


def prepare(verify, commit):
    """Online only. Follow scripts/sign-image.sh and scripts/sign-library-image.sh."""
    check_verifier(verify)
    if not re.fullmatch("[0-9a-f]{40}", commit):
        raise ValueError("give the full reviewed main commit of the verifier release")
    for ref, workflow, sha in [(IMAGE, "library-images", SIGNING_COMMIT), (verify, "images", commit)]:
        identity = f"https://github.com/stubbi/qed/.github/workflows/{workflow}.yaml@refs/heads/main"
        for action in (["verify"], ["verify-attestation", "--type", "spdxjson"]):
            subprocess.run(["cosign", *action, "--certificate-identity", identity,
                            "--certificate-oidc-issuer", "https://token.actions.githubusercontent.com",
                            "--certificate-github-workflow-repository", "stubbi/qed",
                            "--certificate-github-workflow-ref", "refs/heads/main",
                            "--certificate-github-workflow-sha", sha, ref],
                           check=True, stdout=subprocess.DEVNULL, timeout=300)
        print(f"Verified signature and SPDX attestation: {ref} at {sha}")
    for ref in (IMAGE, verify):
        docker("pull", "--platform=linux/amd64", ref, timeout=3600)


def check_descriptor(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError("library.json must be a regular file")
    pins = dict(row.split() for row in (RECIPE / "pins.tsv").read_text().splitlines())
    inputs = dict(line.split("=", 1) for line in (RECIPE / "inputs.sh").read_text().splitlines()
                  if "=" in line)
    wanted = dict(schema="qed.library/v1", id=ENV, toolchain="leanprover/lean4:v4.33.1",
                  lean_githash=LEAN, packages=dict(formal_conjectures=inputs["FC_COMMIT"], **pins),
                  lean_path=["lib/lean"], packages_dir="workspace/.lake/packages")
    # deploy/environment/repack.sh checks these exact bytes, including package order.
    if path.read_bytes() != (json.dumps(wanted, separators=(",", ":")) + "\n").encode():
        raise ValueError("library.json differs from the reviewed FC recipe")


def extract(directory):
    # Copy only the one merged library directory, never execute anything in the library image.
    container = docker("create", "--pull=never", "--network=none", "--platform=linux/amd64",
                       "--entrypoint=/bin/true", IMAGE)
    try:
        docker("cp", f"{container}:{LIBRARY}/library.json", directory)
        check_descriptor(directory / "library.json")
        docker("cp", f"{container}:{LIBRARY}/lib/lean", directory, timeout=3600)
    finally:
        docker("rm", container)


def module_name(path):
    # Match library_replay::escaped, including FC's numeric and dotted string components.
    parts = []
    for part in path.with_suffix("").parts:
        if part in {".", ".."} or not re.fullmatch(r"[a-zA-Z0-9_'.-]+", part):
            raise ValueError(f"unrepresentable module name in {path}")
        parts.append(part if re.fullmatch(r"[a-zA-Z_][a-zA-Z0-9_']*", part) else f"«{part}»")
    return ".".join(parts)


def roots(library):
    if library.is_symlink() or not library.is_dir():
        raise ValueError("expected the merged library directory")
    names = []
    for path in library.rglob("*"):
        if path.is_symlink():
            raise ValueError(f"link in library: {path}")
        if path.suffix == ".olean":
            for suffix in (".olean", ".olean.server", ".olean.private", ".ir", ".ir.sig"):
                if not path.with_suffix(suffix).is_file():
                    raise ValueError(f"missing {suffix} for {path}")
            names.append(module_name(path.relative_to(library)))
    if len(set(names)) != MODULES or len(names) != MODULES:
        raise ValueError(f"expected {MODULES} distinct FC image modules, got {len(names)}")
    return CORE + sorted(names)


def check_table(path, modules, reading, expected):
    if any(p.is_symlink() or not p.is_file() for p in (path, reading)):
        raise ValueError("expected regular files for the table and reading")
    with path.open("rb") as f:
        digest = hashlib.file_digest(f, "sha256").hexdigest()
        if expected is not None and digest != expected:
            raise ValueError("table SHA-256 differs from the operator pin")
        f.seek(0)
        header = json.loads(f.readline())
        identity = dict(format="qed.library-name-table/v1", exporter="qed.delta-export/v1",
                        lean=dict(version="4.33.1", githash=LEAN), image=IMAGE, environment=ENV)
        if any(header.get(k) != v for k, v in identity.items()):
            raise ValueError("unexpected table format, Lean commit, environment or image")
        start = f.tell()
        sizes = header["sections"]
        if (set(sizes) != {"modules", "constants", "display", "index"}
                or not all(type(v) is int and v >= 0 for v in sizes.values())
                or start + sum(sizes.values()) != path.stat().st_size):
            raise ValueError("table length differs from its header")
        seen = {json.loads(f.readline())["module"] for _ in range(header["modules"])}
        if (len(seen) != header["modules"] or f.tell() != start + sizes["modules"]
                or not seen.issuperset(modules) or header["constants"] <= 0):
            raise ValueError("incomplete or duplicate library module coverage")
    # read-delta writes a JSON value followed by a timing line.
    result, _ = json.JSONDecoder().raw_decode(reading.read_text())
    if (result["outcome"] != "read" or result["name_table_sha256"] != digest
            or result["module"] != "QedTableProbe"
            or "Mathlib.Data.Nat.Prime.Basic" not in result["library_imports"]
            or not any(d["name"] == "QedTableProbe.prime" and d["entry"] is not None
                       for d in result["declarations"])):
        raise ValueError("the reader did not resolve the Mathlib probe against this table")
    return digest


def build(verify, output, pin):
    check_verifier(verify)
    if pin is not None and not re.fullmatch(re.escape(f"{ENV}:{SHA}:") + "[0-9a-f]{64}", pin):
        raise ValueError("expected the FC environment, image and table SHA-256 as a single pin")
    expected = pin.split(":")[-1] if pin is not None else None
    target = output / (ENV + (".bin" if expected else ".candidate"))
    output.mkdir(parents=True, exist_ok=True)
    if os.path.lexists(target):
        raise ValueError(f"refusing to replace {target}")
    with tempfile.TemporaryDirectory(dir=output.resolve()) as tmp:
        source, work = Path(tmp) / "input", Path(tmp) / "work"
        source.mkdir()
        work.mkdir()
        extract(source)
        modules = roots(source / "lean")
        (source / "modules").write_text("\n".join(modules) + "\n")
        (source / "build.sh").write_bytes((HERE / "build.sh").read_bytes())
        name = f"qed-name-table-{uuid.uuid4().hex}"
        try:
            print(docker("run", "--rm", "--pull=never", "--network=none", "--platform=linux/amd64",
                         "--name", name, "--read-only", "--security-opt=no-new-privileges",
                         "--cap-drop=ALL", "--ulimit=nofile=1048576:1048576", "--tmpfs=/tmp",
                         "--user", f"{os.getuid()}:{os.getgid()}", "--workdir=/work",
                         "--mount", f"type=bind,src={source},dst=/input,readonly",
                         "--mount", f"type=bind,src={work},dst=/work",
                         "--entrypoint=/bin/bash", verify, "/input/build.sh",
                         ENV, IMAGE, LEAN, expected or "", timeout=6 * 3600))
        except subprocess.TimeoutExpired:
            docker("rm", "-f", name)
            raise
        table = work / "table"
        digest = check_table(table, modules, work / "reading", expected)
        if os.getenv("FC_PROBE") == "1":
            from probe import probe
            (source / "packages").mkdir()
            probe(verify, source, work, ENV, SHA, digest, ["--user", f"{os.getuid()}:{os.getgid()}"])
        table.chmod(0o444)
        os.link(table, target)  # Atomic, same filesystem, no replacement.
    print(f"{'Reproduced' if expected else 'Unpinned candidate'}: {target}\n"
          f"Library: {IMAGE}\nVerifier: {verify}\nIdentity: {ENV}:{SHA}:{digest}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    online = commands.add_parser("prepare", help="verify both images and pull by digest")
    offline = commands.add_parser("build", help="build from trusted local images with no network")
    for command in (online, offline):
        command.add_argument("verify", help="reviewed ghcr.io/stubbi/qed-verify@sha256:…")
    online.add_argument("commit", help="reviewed main release commit of the verifier")
    offline.add_argument("output", type=Path, help="directory with room for the unpacked library")
    offline.add_argument("--pin", help="independently reviewed environment:image-sha256:table-sha256")
    args = parser.parse_args()
    try:
        if args.action == "prepare":
            prepare(args.verify, args.commit)
        else:
            build(args.verify, args.output, args.pin)
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        parser.exit(1, f"table build failed: {error}\n")
