#!/usr/bin/env python3
"""Prepare the gVisor import benchmark under $GVI_WORK (default /var/tmp/gvisor-imports):

- runsc at the release stubbi/cloud pins, checked against the pinned SHA-512;
- the library image's compiled modules (`.olean`, `.olean.server`, `.olean.private`, `.ir`,
  `.ir.sig`) and library.json, streamed from ghcr.io and checked against the layer digest. About
  6 GB on disk;
- the merged layout (lib/lean, hard links) and the per-root symbolic link layout (lib/roots) next
  to the package directories, refusing a root that two directories have;
- the source files `lean` runs on, and the replay program.

Needs root, curl, zstd, tar and a C compiler; Lean v4.33.1 at /opt/lean/v4.33.1 with the Lean
build the library names (checked)."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import (FC, GVISOR_RELEASE, GVISOR_SHA512, HERE, HOSTENV, ID, INPUTS, LAYER, OPS,
                    RUNSC, SOURCES, TC, WORK)

REPO = "stubbi/qed-env"


# The standard sidecars listed by runsc/gvisorbinaries at release-20261012.0.
# They are looked up under gvisor-bin next to the runtime executable.
RUNSC_FILES = (
    "runsc", "containerd-shim-runsc-v1",
    "gvisor-bin/gvisor_sentry", "gvisor-bin/runsc-metric-server",
    "gvisor-bin/checkpointgofer", "gvisor-bin/gvisor-sentry-prewarmer",
    "gvisor-bin/runsc-fd-parking",
)


def validate_runsc_tree(root: Path) -> Path:
    if root.is_symlink() or not root.is_dir() or root.stat().st_mode & 0o555 != 0o555:
        raise ValueError(f"{root}: expected a runtime directory accessible to all users")
    sidecars = root / "gvisor-bin"
    if sidecars.is_symlink() or not sidecars.is_dir() or sidecars.stat().st_mode & 0o555 != 0o555:
        raise ValueError(f"{sidecars}: expected a directory accessible to all users")
    # Check every expected binary and any additional sidecars. Sentry may
    # re-execute as an unprivileged user, so owner-only permissions do not work.
    for path in sorted({root / name for name in RUNSC_FILES} | set(sidecars.iterdir())):
        if path.is_symlink() or not path.is_file() or path.stat().st_mode & 0o555 != 0o555:
            raise ValueError(f"{path}: expected a regular executable readable by all users")
    return root / "runsc"


def install_runsc_tree(source: Path, destination: Path, install: tuple[str, ...]) -> Path:
    """Keep the verified release together at a directory reachable by unprivileged users."""
    validate_runsc_tree(source)
    if destination.exists():
        raise ValueError(f"{destination}: install into a new runtime directory")
    subprocess.run([*install, "-d", "-m", "0755", str(destination / "gvisor-bin")], check=True)
    for name in ("runsc", "containerd-shim-runsc-v1"):
        subprocess.run([*install, "-m", "0755", str(source / name), str(destination / name)], check=True)
    for sidecar in sorted((source / "gvisor-bin").iterdir()):
        subprocess.run([*install, "-m", "0755", str(sidecar),
                        str(destination / "gvisor-bin" / sidecar.name)], check=True)
    return validate_runsc_tree(destination)


def runsc():
    if RUNSC.exists():
        validate_runsc_tree(RUNSC.parent)
        return RUNSC.parent
    RUNSC.parent.mkdir(parents=True, exist_ok=True)
    archive = RUNSC.parent / "gvisor.tar.zstd"
    url = f"https://storage.googleapis.com/gvisor/releases/release/{GVISOR_RELEASE}/x86_64/gvisor.tar.zstd"
    subprocess.run(["curl", "-fsSL", "-o", str(archive), url], check=True)
    h = hashlib.sha512(archive.read_bytes()).hexdigest()
    if h != GVISOR_SHA512:
        sys.exit(f"runsc archive SHA-512 {h} is not the pinned one")
    subprocess.run(["tar", "--zstd", "-xf", str(archive), "-C", str(RUNSC.parent)], check=True)
    archive.unlink()
    validate_runsc_tree(RUNSC.parent)
    return RUNSC.parent


def library():
    if (HOSTENV / "library.json").exists():
        return
    token = json.load(urllib.request.urlopen(
        f"https://ghcr.io/token?scope=repository:{REPO}:pull"))["token"]
    req = urllib.request.Request(f"https://ghcr.io/v2/{REPO}/blobs/{LAYER}",
                                 headers={"Authorization": f"Bearer {token}"})
    out = WORK / "env"
    out.mkdir(parents=True, exist_ok=True)
    patterns = ["opt/env/*/library.json", "*.olean", "*.olean.private", "*.olean.server", "*.ir",
                "*.ir.sig"]
    tar = subprocess.Popen(
        ["sh", "-c", 'zstd -dc | tar -xf - -C "$0" --no-same-owner --wildcards '
                     '--wildcards-match-slash "$@"', str(out), *patterns],
        stdin=subprocess.PIPE)
    h = hashlib.sha256()
    with urllib.request.urlopen(req) as r:
        while block := r.read(1 << 22):
            h.update(block)
            tar.stdin.write(block)
    tar.stdin.close()
    if tar.wait() != 0 or f"sha256:{h.hexdigest()}" != LAYER:
        sys.exit("the library layer did not extract, or its digest is not the pinned one")


def layouts():
    """lib/lean: every entry of the library's directories as a hard link; lib/roots: a relative
    symbolic link to each. Refuses a module root (the name before its first dot) that two
    directories have, or that the toolchain has."""
    merged, links = HOSTENV / "lib/lean", HOSTENV / "lib/roots"
    if merged.exists():
        return
    dirs = json.loads((HOSTENV / "library.json").read_text())["lean_path"]
    owner = {}
    for d in dirs:
        for name in sorted(os.listdir(HOSTENV / d)):
            root = name.split(".")[0]
            if (owner.get(root, d) != d or os.path.exists(f"{TC}/lib/lean/{root}")
                    or os.path.exists(f"{TC}/lib/lean/{root}.olean")):
                sys.exit(f"module root {root} of {d} is in two directories")
            owner[root] = d
    merged.mkdir(parents=True)
    links.mkdir(parents=True)
    for d in dirs:
        for name in sorted(os.listdir(HOSTENV / d)):
            subprocess.run(["cp", "-al", str(HOSTENV / d / name), str(merged / name)], check=True)
            os.symlink(os.path.relpath(HOSTENV / d / name, links), links / name)
    assert (HOSTENV / FC).is_dir()


def inputs():
    (INPUTS / "in").mkdir(parents=True, exist_ok=True)
    for name, text in SOURCES.items():
        (INPUTS / "in" / f"{name}.lean").write_text(text)
    tmp = WORK / "tmp"
    tmp.mkdir(exist_ok=True)
    os.chmod(tmp, 0o1777)
    OPS.mkdir(exist_ok=True)
    subprocess.run(["cc", "-O2", "-static", "-o", str(WORK / "replay"), str(HERE / "replay.c")],
                   check=True)


def check_toolchain():
    want = json.loads((HOSTENV / "library.json").read_text())["lean_githash"]
    got = subprocess.run([f"{TC}/bin/lean", "--githash"], capture_output=True, text=True,
                         check=True).stdout.strip()
    if got != want:
        sys.exit(f"{TC} is Lean {got}; the library {ID} was built with {want}")


if __name__ == "__main__":
    WORK.mkdir(parents=True, exist_ok=True)
    runsc()
    library()
    check_toolchain()
    layouts()
    inputs()
    print(f"ready: {WORK}")
