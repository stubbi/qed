"""ADR 0056 parser differential. Only native, Init-only FC fixtures are supported."""
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile

IMAGE = "ghcr.io/stubbi/qed-verify@sha256:50c2afc31b81549751261019fdadb0c141e902e2d928662ce3d2648953fefe13"
TABLE = "f9f1ddd2fb148c85488fd707b68a21b0a413949e97f6e988e08ea546847703fc"
ENV = "v4.33.1-fc-9097e2f9"
KERNELS = ("kernel:lean-4.33.1", "kernel:lean4lean-4.33.1")
# Two phases. The host checks the reader's JSON, digest and canonical bytes
# before the second container presents those bytes to the independent writers.
READ = """
set -eu
cd /out
for f in /in/*.delta; do
    i=${f##*/}
    rc=0
    qed-verify read-delta --table /table --environment "$1" --name-table-sha256 "$2" \
      --export "$f" --canonical-out "$i.canon" > "$i.json" 2>"$i.err" || rc=$?
    echo "$rc" > "$i.exit"
    if (( rc > 1 )); then exit "$rc"; fi
done
"""
WRITE = """
set -eu
export LEAN_SYSROOT=/opt/lean/v4.33.1
export LEAN_PATH=$LEAN_SYSROOT/lib/lean
cd /out
for f in /in/*.frame; do
    i=${f##*/}
    /opt/qed-export/v4.33.1/bin/qed-leanchecker-export --rewrite < "$f" > "$i.0"
    /opt/lean4lean/v4.33.1/bin/qed-lean4lean-export --rewrite < "$f" > "$i.1"
done
"""


def mutations(bases, seed, count):
    rng = random.Random(seed)
    seen = set(bases)
    for i in range(count):
        lines = bases[i % len(bases)].splitlines(keepends=True)
        for _ in range(500):
            v = lines.copy()
            j = rng.randrange(1, len(v))
            op = rng.randrange(6)
            if op == 0:
                del v[j]
            elif op == 1:
                v.insert(j, v[j])
            elif op == 2:
                k = rng.randrange(1, len(v))
                v[k], v[j] = v[j], v[k]
            elif op == 3:
                # A spelling that has to go through the reader's canonical writer.
                pos = rng.randrange(1, len(v[j]))
                v[j] = v[j][:pos] + b" " + v[j][pos:]
            else:
                pos = rng.randrange(len(v[j]) - 1)
                v[j] = v[j][:pos] + bytes([rng.choice(b'0123456789abXYZ_')]) + v[j][pos+1:]
            data = b"".join(v)
            if data not in seen:
                seen.add(data)
                yield data
                break
        else:
            raise ValueError("could not produce a distinct mutation")


def frame(result, data):
    canon = result["canonical"]
    if (result["name_table_sha256"] != TABLE or set(result["library_imports"]) != {"Init"}
            or canon["form"] != "qed.canonical-export/v1" or not data.endswith(b"\n")
            or canon["lines"] != data.count(b"\n")
            or canon["sha256"] != hashlib.sha256(data).hexdigest()):
        raise ValueError("inconsistent reader output")
    headers = [dict(format="qed.kernel-input/v1", imports=[["Init"]], units=1),
               dict(copies=[], form=canon["form"], kind="submission", lines=canon["lines"])]
    return b"".join((json.dumps(h, sort_keys=True, separators=(",", ":"))+"\n").encode()
                    for h in headers) + data


def run(script, inputs, outputs, table):
    cmd = ["docker", "run", "--pull=never", "--rm", "--network=none", "--read-only",
           "--cap-drop=ALL", "--security-opt=no-new-privileges", "--tmpfs=/tmp",
           "--user", f"{os.getuid()}:{os.getgid()}", "-e", "HOME=/tmp",
           "-v", f"{inputs}:/in:ro", "-v", f"{outputs}:/out:rw", "-v", f"{table}:/table:ro",
           "--entrypoint=/bin/bash", IMAGE, "-c", script, "gate", ENV, TABLE]
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)


def read_file(p):
    if p.is_symlink() or not p.is_file() or p.stat().st_size > 16 << 20:
        raise ValueError(f"invalid output {p.name}")
    return p.read_bytes()


def exercise(req, table, root):
    f = req["fuzz"]
    if req["schema"] != "qed.gate-check-request/v1" or req["submit"]["environment"] != ENV:
        raise ValueError("wrong request or environment")
    with table.open("rb") as file:
        if hashlib.file_digest(file, "sha256").hexdigest() != TABLE:
            raise ValueError("wrong name table")
    bases = []
    for case in f["from"]:
        ref = f["exports"][case]
        data = read_file(Path(ref["file"]))
        if hashlib.sha256(data).hexdigest() != ref["sha256"]:
            raise ValueError("fixture changed")
        bases.append(data)
    if len(bases) != 6 or f["mutations"] != 2000 or f["seed"] != 56:
        raise ValueError("wrong fuzz parameters")
    inputs, results, frames, outputs = [root / n for n in ("inputs","results","frames","outputs")]
    for d in (inputs, results, frames, outputs):
        d.mkdir()
    for i, data in enumerate(mutations(bases, f["seed"], f["mutations"])):
        (inputs / f"{i}.delta").write_bytes(data)
    run(READ, inputs, results, table)
    accepted = []
    for i in range(f["mutations"]):
        def read(suffix):
            return read_file(results / f"{i}.delta.{suffix}")
        rc = int(read("exit"))
        obj, _ = json.JSONDecoder().raw_decode(read("json").decode())
        if rc == 1 and obj["outcome"] == "refused":
            continue
        if rc != 0 or obj["outcome"] != "read":
            raise ValueError(f"reader fault on mutation {i}")
        path = frames / f"{i}.frame"
        path.write_bytes(frame(obj, read("canon")))
        accepted.append(path)
    if not accepted:
        raise ValueError("reader accepted no mutations")
    run(WRITE, frames, outputs, table)
    return {"roundtrip": {kernel: dict(tried=f["mutations"], read=len(accepted),
                reproduced=sum(read_file(outputs / f"{path.name}.{j}") == path.read_bytes()
                               for path in accepted)) for j, kernel in enumerate(KERNELS)}}


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        print(json.dumps(exercise(json.load(sys.stdin), Path(os.environ["QED_GATE_TABLE"]).resolve(),
                                  Path(work))))
