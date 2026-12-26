"""ADR 0056 parser differential. Only native, Init-only FC fixtures are supported."""
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import time
import uuid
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
    j=0
    for cmd in /opt/qed-export/v4.33.1/bin/qed-leanchecker-export /opt/lean4lean/v4.33.1/bin/qed-lean4lean-export; do
        rc=0
        "$cmd" --rewrite < "$f" > "$i.$j" 2> "$i.$j.err" || rc=$?
        if [[ $rc != 0 && $rc != 2 ]]; then exit "$rc"; fi
        echo "$rc" > "$i.$j.exit"
        j=1
    done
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


def frame(result, data, mutation):
    canon = result["canonical"]
    if (result["export_sha256"] != hashlib.sha256(mutation).hexdigest()
            or result["export_bytes"] != len(mutation)
            or result["name_table_sha256"] != TABLE or set(result["library_imports"]) != {"Init"}
            or canon["form"] != "qed.canonical-export/v1" or not data.endswith(b"\n")
            or canon["lines"] != data.count(b"\n")
            or canon["sha256"] != hashlib.sha256(data).hexdigest()):
        raise ValueError("inconsistent reader output")
    headers = [dict(format="qed.kernel-input/v1", imports=[["Init"]], units=1),
               dict(copies=[], form=canon["form"], kind="submission", lines=canon["lines"])]
    return b"".join((json.dumps(h, sort_keys=True, separators=(",", ":"))+"\n").encode()
                    for h in headers) + data


def run(script, inputs, outputs, table, deadline):
    name = "qed-roundtrip-" + uuid.uuid4().hex
    cmd = ["docker", "run", "--name", name, "--pull=never", "--rm", "--network=none", "--read-only",
           "--cap-drop=ALL", "--security-opt=no-new-privileges", "--tmpfs=/tmp",
           "--user", f"{os.getuid()}:{os.getgid()}", "-e", "HOME=/tmp",
           "-v", f"{inputs}:/in:ro", "-v", f"{outputs}:/out:rw", "-v", f"{table}:/table:ro",
           "--entrypoint=/bin/bash", IMAGE, "-c", script, "gate", ENV, TABLE]
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("parser test exceeded its deadline")
    try:
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, timeout=remaining)
    except subprocess.TimeoutExpired:
        subprocess.run(["docker", "rm", "-f", name], capture_output=True, timeout=20)
        raise


def read_file(p):
    if p.is_symlink() or not p.is_file() or p.stat().st_size > 16 << 20:
        raise ValueError(f"invalid output {p.name}")
    return p.read_bytes()


RESPELL = """
set -eu
export LEAN_SYSROOT=/opt/lean/v4.33.1
export LEAN_PATH=$LEAN_SYSROOT/lib/lean
cd /out
for k in 0 1; do
    cmd=(/opt/qed-export/v4.33.1/bin/qed-leanchecker-export)
    if [[ $k == 1 ]]; then
        cmd=(/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export --config:whnf=1000000000 --config:lazyDelta=1000000000)
    fi
    for sample in control changed; do
        rc=0
        "${cmd[@]}" --pool Init < "/in/$sample" > "$sample.$k.log" 2> "$sample.$k.err" || rc=$?
        echo "$rc" > "$sample.$k.exit"
    done
done
"""


def respell(data):
    lines = data.splitlines(keepends=True)
    for i, line in enumerate(lines[3:], start=3):
        value = json.loads(line)
        if isinstance(value, dict) and len(value) > 1:
            lines[i] = json.dumps(dict(reversed(list(value.items()))), ensure_ascii=False,
                                  separators=(",", ":")).encode() + b"\n"
            if lines[i] != line:
                return b"".join(lines)
    raise ValueError("no line with two keys")


def rule_one(req, inputs, results, frames, outputs, table, deadline):
    spec = req["kernel_request"]
    if spec["forge"] != "respell-line" or spec["registry_modules"]:
        raise ValueError("unsupported request")
    data = read_file(Path(req["export"]))
    if hashlib.sha256(data).hexdigest() != spec["export_sha256"]:
        raise ValueError("changed projection fixture")
    (inputs / "base.delta").write_bytes(data)
    run(READ, inputs, results, table, deadline)
    obj, _ = json.JSONDecoder().raw_decode(read_file(results / "base.delta.json").decode())
    if int(read_file(results / "base.delta.exit")) or obj["outcome"] != "read":
        raise ValueError("reader did not accept the control")
    base = frame(obj, read_file(results / "base.delta.canon"), data)
    changed = respell(base)
    (frames / "control").write_bytes(base)
    (frames / "changed").write_bytes(changed)
    run(RESPELL, frames, outputs, table, deadline)
    kernels = []
    for j, name in enumerate(KERNELS):
        for sample in ("control", "changed"):
            rc = int(read_file(outputs / f"{sample}.{j}.exit"))
            log = read_file(outputs / f"{sample}.{j}.log")
            if not log.startswith(b"ready\n") or rc not in (0, 2, 10):
                raise ValueError("unexpected kernel termination")
            if sample == "control" and (rc != 0 or b"checked " not in log):
                raise ValueError("kernel did not accept the unmodified projection")
        diagnostic = read_file(outputs / f"changed.{j}.err")
        # Lean4Lean's independent parser requires sorted keys before its writer runs.
        if rc and not ((rc == 10 and b"unit 1: rule 1: line " in diagnostic) or
                       (j == 1 and rc == 2 and b"the keys are not in byte order, each once" in diagnostic)):
            raise ValueError(f"unrelated failure from {name}: {diagnostic[:200]!r}")
        kernels.append({"name": name, "exit": rc, "input_sha256": hashlib.sha256(changed).hexdigest()})
    return {"kernels": kernels}


def exercise(req, table, root):
    deadline = time.monotonic() + min(int(req["timeout_s"]), 4200) - 35
    f = req["fuzz"]
    if req["image"] != IMAGE:
        raise ValueError("the parser image differs from the corpus image")
    if req["schema"] != "qed.gate-check-request/v1" or req["submit"]["environment"] != ENV:
        raise ValueError("wrong request or environment")
    with table.open("rb") as file:
        if hashlib.file_digest(file, "sha256").hexdigest() != TABLE:
            raise ValueError("wrong name table")
    inputs, results, frames, outputs = [root / n for n in ("inputs","results","frames","outputs")]
    for d in (inputs, results, frames, outputs):
        d.mkdir()
    if req["case"] == "parser/rule-1-respelled-line":
        return rule_one(req, inputs, results, frames, outputs, table, deadline)
    bases = []
    for case in f["from"]:
        ref = f["exports"][case]
        data = read_file(Path(ref["file"]))
        if hashlib.sha256(data).hexdigest() != ref["sha256"]:
            raise ValueError("fixture changed")
        bases.append(data)
    if len(bases) != 6 or f["mutations"] != 2000 or f["seed"] != 56:
        raise ValueError("wrong fuzz parameters")
    for i, data in enumerate(mutations(bases, f["seed"], f["mutations"])):
        (inputs / f"{i}.delta").write_bytes(data)
    run(READ, inputs, results, table, deadline)
    accepted = []
    for i in range(f["mutations"]):
        def read(suffix):
            return read_file(results / f"{i}.delta.{suffix}")
        rc = int(read("exit"))
        obj, _ = json.JSONDecoder().raw_decode(read("json").decode())
        if rc == 1 and obj["outcome"] == "refused" and obj.get("code"):
            continue
        if rc != 0 or obj["outcome"] != "read":
            raise ValueError(f"reader fault on mutation {i}")
        path = frames / f"{i}.frame"
        path.write_bytes(frame(obj, read("canon"), read_file(inputs / f"{i}.delta")))
        accepted.append(path)
    if not accepted:
        raise ValueError("reader accepted no mutations")
    run(WRITE, frames, outputs, table, deadline)
    result = {}
    for j, kernel in enumerate(KERNELS):
        misses = []
        for path in accepted:
            stem = outputs / f"{path.name}.{j}"
            rc = int(read_file(Path(str(stem)+".exit")))
            if rc or read_file(stem) != path.read_bytes():
                misses.append({"input": path.name, "exit": rc, "error":
                               read_file(Path(str(stem)+".err"))[:200].decode(errors="replace")})
        result[kernel] = dict(tried=f["mutations"], read=len(accepted),
                              reproduced=len(accepted)-len(misses), examples=misses[:4])
    return {"roundtrip": result}



if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        result = exercise(json.load(sys.stdin), Path(os.environ["QED_GATE_TABLE"]).resolve(), Path(work))
        print(json.dumps({**result, "image": IMAGE, "name_table_sha256": TABLE}))
