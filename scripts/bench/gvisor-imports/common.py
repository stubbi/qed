"""Paths and LEAN_PATH layouts shared by the gVisor import benchmark's scripts (README.md)."""
import json
import os
from pathlib import Path

ID = "v4.33.1-fc-9097e2f9"
# The library image stubbi/cloud pins (deploy/apps/qed/verify.yaml) and its one layer.
IMAGE = "ghcr.io/stubbi/qed-env@sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6"
LAYER = "sha256:3d0c2053762026dec389609d2269012c6691d4928934e9259e0bb8c4db272698"
# The runsc release stubbi/cloud installs (deploy/infrastructure/gvisor/install-gvisor.sh).
GVISOR_RELEASE = "20261012.0"
GVISOR_SHA512 = ("ce2e1aeb853c104e854dea6644333a1dba0fbc9dd1646af97e1d013fdf810da6"
                 "d4176dd96f2139d7b055e5382117c0d7c4567ebd64ed9bef47fdd15f80fd67ab")
TC = "/opt/lean/v4.33.1"
BOXENV = f"/opt/env/{ID}"
HERE = Path(__file__).resolve().parent
WORK = Path(os.environ.get("GVI_WORK", "/var/tmp/gvisor-imports"))
HOSTENV = WORK / "env" / "opt" / "env" / ID
RUNSC = WORK / "runsc" / "runsc"
INPUTS = WORK / "work"
OPS = WORK / "ops"

P = "workspace/.lake/packages/{}/.lake/build/lib/lean"
FC = "workspace/.lake/build/lib/lean"


def library_dirs():
    """The library's directories in Lake's order, as library.json lists them."""
    return json.loads((HOSTENV / "library.json").read_text())["lean_path"]


def layouts():
    """LEAN_PATH layouts, as directories relative to the environment root; "T" is the
    toolchain's lib/lean. Lean appends the toolchain's lib/lean after LEAN_PATH in every layout
    (`initSearchPath`)."""
    a = library_dirs()
    by_size = [P.format("mathlib"), FC, P.format("batteries"), P.format("aesop"), P.format("Qq"),
               P.format("proofwidgets"), P.format("plausible"), P.format("importGraph"),
               P.format("LeanSearchClient")]
    assert sorted(by_size) == sorted(a), "the library's directories changed"
    return {
        # What the worker composes today: the toolchain, then Lake's order.
        "a": ["T"] + a,
        "a-tlast": a + ["T"],
        # Ordered by how many modules of `import Mathlib` each directory holds.
        "b": ["T"] + by_size,
        "b-tsecond": by_size[:1] + ["T"] + by_size[1:],
        # One merged directory of hard links (setup.py).
        "c": ["T", "lib/lean"],
        "c-tlast": ["lib/lean", "T"],
        # One directory of per-root symbolic links (setup.py).
        "d": ["T", "lib/roots"],
        "d-tlast": ["lib/roots", "T"],
    }


def lean_path(layout, env_root):
    return ":".join(f"{TC}/lib/lean" if d == "T" else f"{env_root}/{d}" for d in layouts()[layout])


def lean_env(layout, env_root):
    return {"PATH": f"{TC}/bin:/usr/bin:/bin", "LEAN_PATH": lean_path(layout, env_root),
            "LEAN_SYSROOT": TC, "LANG": "C.UTF-8", "HOME": "/tmp"}


# The files `lean` runs on: an empty prelude file, a real import that fits the host's open-file
# limit under runsc, and the whole library.
SOURCES = {
    "empty": "prelude\n",
    "ring": "import Mathlib.Algebra.Ring.Basic\n",
    "mathlib": "import Mathlib\n",
}
