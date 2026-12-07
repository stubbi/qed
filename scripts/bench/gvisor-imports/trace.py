#!/usr/bin/env python3
"""Trace `lean` on one source natively under a LEAN_PATH layout and count its file calls.

usage: trace.py SOURCE LAYOUT...   (SOURCE: empty, ring or mathlib; LAYOUT: see common.py)

Writes $GVI_WORK/ops/SOURCE-LAYOUT.ops, the `statx` and `openat` calls on the toolchain, the
library and the work directory in order, with "$T", "$E" and "$W" for those three roots, for
replay.c. Prints one JSON line per layout: the calls by kind, the failed `statx` calls split by
whether the module root is the toolchain's, the calls on a path in the library (`on_library`), and
Lean's fixed-address maps of module files. The counts do not depend on the machine's load."""
import json
import os
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from common import HOSTENV, INPUTS, OPS, TC, lean_env

CALL = re.compile(r'^\d+\s+(statx|openat)\(AT_FDCWD, "([^"]+)"[^)]*\) = (-?\d+)')
TOOLCHAIN_ROOTS = {"Init", "Std", "Lean", "Lake", "LakeMain", "LeanChecker", "LeanIR", "Leanc"}


def trace(source, layout):
    with tempfile.NamedTemporaryFile(suffix=".strace") as log:
        subprocess.run(["strace", "-f", "-e", "trace=statx,openat,mmap", "-o", log.name,
                        f"{TC}/bin/lean", f"{INPUTS}/in/{source}.lean"],
                       env=lean_env(layout, HOSTENV), cwd="/tmp", check=True)
        lines = open(log.name).read().splitlines()
    roots = {"$T": TC, "$E": str(HOSTENV), "$W": str(INPUTS)}
    counts = {"statx": 0, "statx_failed": 0, "failed_toolchain_roots": 0,
              "failed_library_roots": 0, "openat": 0, "module_maps": 0, "on_library": 0}
    ops = []
    for line in lines:
        if "mmap(" in line and "MAP_FIXED_NOREPLACE" in line:
            counts["module_maps"] += 1
            continue
        m = CALL.match(line)
        if not m:
            continue
        call, path, ret = m.groups()
        mark = next((k for k, v in roots.items() if path.startswith(v)), None)
        if mark is None or "O_DIRECTORY" in line:
            continue
        counts[call] += 1
        counts["on_library"] += mark == "$E"
        if call == "statx" and ret == "-1":
            counts["statx_failed"] += 1
            root = os.path.basename(path).split(".")[0]
            counts["failed_toolchain_roots" if root in TOOLCHAIN_ROOTS else "failed_library_roots"] += 1
        ops.append(f"{'S' if call == 'statx' else 'O'} {mark}{path[len(roots[mark]):]}\n")
    (OPS / f"{source}-{layout}.ops").write_text("".join(ops))
    counts["calls"] = counts["statx"] + counts["openat"]
    return counts


if __name__ == "__main__":
    source = sys.argv[1]
    for layout in sys.argv[2:]:
        print(json.dumps({"source": source, "layout": layout, **trace(source, layout)}), flush=True)
