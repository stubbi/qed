#!/usr/bin/env python3
"""How fast and how large the two counted kernels are with `Init` and all of `Mathlib` imported
before the request, for standalone proofs. Bench only, on a disposable GitHub-hosted runner
(.github/workflows/bench-warm-mathlib.yaml). It changes nothing outside the runner.

  bench.py shard   --work DIR --out DIR --shard K --shards N    prepare and measure files
  bench.py limits  --work DIR --out DIR                         five files under memory limits
  bench.py floor   --work DIR --out DIR                         where the time after ready goes
  bench.py cold    --work DIR --out DIR                         a node without the library in memory
  bench.py summary --data DIR

A check is what production runs (crates/qed-worker/src/slots/mod.rs): `qed-verify slot --mode
resident` in a gVisor sandbox of its own, which starts the kernel with `--pool Init Mathlib`,
waits for its `ready`, reads one framed request and answers with the kernel's outcome.
"""
import argparse
import concurrent.futures as cf
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import struct
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.request
import uuid

HERE = Path(__file__).resolve().parent
VERIFY = os.environ.get("VERIFY", "")
ENV = "v4.33.1-fc-9097e2f9"
IMAGE_SHA = "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef"
TABLE = f"/opt/qed/name-tables/{ENV}.bin"
TABLE_SHA = "f9f1ddd2fb148c85488fd707b68a21b0a413949e97f6e988e08ea546847703fc"
TC = "/opt/lean/v4.33.1"
KERNELS = {"lean-4.33.1": "/opt/qed-export/v4.33.1/bin/qed-leanchecker-export",
           "lean4lean-4.33.1": "/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export"}
IMPORTS = ["Init", "Mathlib"]
CLOSURE = hashlib.sha256("".join(m + "\n" for m in IMPORTS).encode()).hexdigest()
RAW = "https://raw.githubusercontent.com/lefttosolve2/open-math-agents"
FORM = "qed.canonical-export/v1"
CG = Path("/sys/fs/cgroup")
LIMIT_FILES = ["tiny_prime", "oma142", "oma129", "oma155", "oma139"]
LIMITS = ["768m", "1g", "1280m", "1536m", "2g"]
# The files of run 51830744454 whose kernels passed 1 GB.
HEAVY_FILES = ["oma91", "oma111", "oma125"]
HEAVY_LIMITS = ["1g", "1280m", "1536m", "2g", "3g"]

TINY = {
    "tiny_prime": "theorem QedTiny.prime : Nat.Prime 1000003 := by norm_num\n",
    "tiny_omega": "theorem QedTiny.omega (a b : ℕ) (h : a + 2 * b = 100) (hb : 37 ≤ b) :\n"
                  "    a ≤ 26 ∧ (a + 0) % 2 = 0 := by\n  refine ⟨by omega, ?_⟩\n  simp\n  omega\n",
    "tiny_primes": "theorem QedTiny.exists_prime_gt (n : ℕ) : ∃ p, n < p ∧ Nat.Prime p := by\n"
                   "  obtain ⟨p, hp, h⟩ := Nat.exists_infinite_primes (n + 1)\n"
                   "  exact ⟨p, by omega, h⟩\n",
}


def log(*a):
    print(*a, flush=True)


def dumps(o):
    return json.dumps(o, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


# --- sources ---------------------------------------------------------------------------------


def split_header(text):
    """A Lean file without its import header (check-only/bench.py's `header`)."""
    lines, i, in_block = text.split("\n"), 0, False
    while i < len(lines):
        s = lines[i].strip()
        if in_block:
            in_block = "-/" not in s
        elif s.startswith("/-"):
            in_block = "-/" not in s[2:]
        elif s == "" or s.startswith("--"):
            pass
        elif not (re.match(r"^(public\s+)?(meta\s+)?import\s", s) or s in ("module", "prelude")):
            break
        i += 1
    return "\n".join(lines[i:])


def closers(text):
    """The `end` lines a file leaves to its end of file."""
    code = re.sub(r"--[^\n]*", "", re.sub(r"/-.*?-/", "", text, flags=re.S))
    stack = []
    for line in code.split("\n"):
        w = line.split()
        while w and w[0] in ("noncomputable", "public", "@[expose]"):
            w = w[1:]
        if not w:
            continue
        if w[0] in ("namespace", "section"):
            stack.append(w[1] if len(w) > 1 else "")
        elif w[0] == "mutual":
            stack.append("")
        elif w[0] == "end" and stack:
            name = w[1] if len(w) > 1 else ""
            if name and stack[-1] != name and stack[-1].endswith("." + name):
                stack[-1] = stack[-1][:-len(name) - 1]
            else:
                stack.pop()
    return "".join(f"end {n}\n" for n in reversed(stack))


def standalone(parts):
    """One file of a solution and its challenge modules. A statement module's `theorem main : T :=
    by sorry` becomes `abbrev main : Prop := T`, and `type_of% @S.main` its value (`delta%`, of
    Mathlib), so the file states the same and holds no `sorry`."""
    parts = [re.sub(r"type_of%\s+@?((?:OMA\.)?S_\w+\.main)", r"delta% @\1", x) for x in parts]
    out = ["import Mathlib\n"]
    for text in parts[:-1]:
        body = re.sub(r"\btheorem main\s*:(.*?):=\s*(?:by\s+)?sorry\b",
                      r"abbrev main : Prop :=\1", split_header(text), flags=re.S)
        out.append(f"section\n{body}\n{closers(body)}end\n")
    return "\n".join([*out, split_header(parts[-1])])


def fetch(commit, path):
    url = f"{RAW}/{commit}/{urllib.parse.quote(path)}"
    for attempt in range(5):
        try:
            with urllib.request.urlopen(url, timeout=60) as r:
                return r.read().decode()
        except OSError as e:
            log(f"{path}: {e}")
            time.sleep(3 * (attempt + 1))
    raise RuntimeError(f"could not fetch {path}")


def source(name, manifest):
    if name in TINY:
        return "import Mathlib\n\n" + TINY[name]
    f = next(f for f in manifest["files"] if f["id"] == name)
    return standalone([fetch(manifest["commit"], p) for p in [*f["challenge"], f["proof"]]])


# --- preparation: compile, delta export, reader ------------------------------------------------


class Box:
    """A long-lived runc container of the verifier image; commands run with `docker exec`."""

    def __init__(self, work, env_dir, name, memory="9g"):
        self.name = name
        subprocess.run(["docker", "rm", "-f", name], capture_output=True)
        subprocess.run(
            ["docker", "run", "-d", "--name", name, "--pull=never", "--network", "none", "--ulimit",
             "nofile=1048576:1048576", "--user", "65534:65534", "--cap-drop", "ALL",
             "--security-opt", "no-new-privileges", "--read-only", "--tmpfs", "/tmp:rw,exec,size=2g",
             "--memory", memory, "--memory-swap", memory, "-e", "HOME=/tmp",
             "-e", f"LEAN_PATH=/work/olean:/opt/env/{ENV}/lib/lean", "-e", f"LEAN_SYSROOT={TC}",
             "-v", f"{env_dir}:/opt/env/{ENV}:ro", "-v", f"{work}:/work:rw", "--workdir", "/work",
             "--entrypoint", "/bin/sh", VERIFY, "-c",
             "trap 'exit 0' TERM; while :; do sleep 3600 & wait $!; done"],
            check=True, capture_output=True)

    def run(self, script, limit=900):
        t = time.monotonic()
        try:
            p = subprocess.run(["docker", "exec", self.name, "/bin/bash", "-c", script],
                               capture_output=True, text=True, timeout=limit, errors="replace")
        except subprocess.TimeoutExpired:
            return 124, "", "time limit", limit
        return p.returncode, p.stdout, p.stderr, time.monotonic() - t

    def close(self):
        subprocess.run(["docker", "rm", "-f", self.name], capture_output=True)


READ_LINE = re.compile(r"read in (\d+) ms wall, (\d+) ms CPU, peak memory (\d+) KiB")


def read_delta(box, work, name, memory_mib):
    canon = f"canon/{name}.{memory_mib}"
    code, out, err, wall = box.run(
        f"qed-verify read-delta --table {TABLE} --environment {ENV} --name-table-sha256 {TABLE_SHA} "
        f"--export delta/{name} --canonical-out {canon} --entries-out {canon}.entries "
        f"--memory-mib {memory_mib}", limit=120)
    rec = {"exit": code, "command_wall_s": round(wall, 3)}
    m = READ_LINE.search(out)
    if m:
        rec.update(wall_ms=int(m[1]), cpu_ms=int(m[2]), peak_mib=round(int(m[3]) / 1024, 1))
    try:
        res, _ = json.JSONDecoder().raw_decode(out)
        rec["outcome"] = res.get("outcome")
        if res.get("outcome") != "read":
            rec["refusal"] = {k: str(v)[:200] for k, v in res.items() if k != "outcome"}
    except ValueError:
        res = None
        rec["outcome"] = "stopped"
        rec["stderr"] = err[-300:]
    return rec, res, work / canon


def compile_one(name, manifest, box, work):
    """Compile one file and write its delta export."""
    rec = {"file": name}
    text = source(name, manifest)
    module = "Bench_" + name
    (work / "src" / f"{module}.lean").write_text(text)
    code, out, err, wall = box.run(
        f"{TC}/bin/lean -R src -o olean/{module}.olean src/{module}.lean", limit=600)
    rec["compile_s"] = round(wall, 1)
    if code != 0:
        return {**rec, "status": "does not compile", "tail": (out + err)[:900]}
    code, _, err, wall = box.run(
        f"/opt/qed-export/v4.33.1/bin/qed-export --delta {module} > delta/{name}")
    rec["export_s"] = round(wall, 1)
    if code != 0:
        return {**rec, "status": "delta export failed", "tail": err[-600:]}
    delta = (work / "delta" / name).read_bytes()
    rec["delta_bytes"] = len(delta)
    rec["status"] = "uses sorryAx" if b"sorryAx" in delta else "exported"
    return rec


def read_one(rec, box, work):
    """Read one delta export. The record, and the canonical lines or None."""
    name = rec["file"]
    if rec["status"] != "exported":
        return rec, None
    rec["reader_512"], res, path = read_delta(box, work, name, 512)
    rec["reader_1280"], res2, path2 = read_delta(box, work, name, 1280)
    if not res or res.get("outcome") != "read":
        res, path = res2, path2
    if not res or res.get("outcome") != "read":
        return {**rec, "status": "the reader did not read it"}, None
    rec["declarations"] = len(res["declarations"])
    canon = path.read_bytes()
    rec["canonical_bytes"] = len(canon)
    # Lean records `Init` twice in the header; the kernel input keeps each import once.
    rec["library_imports"] = list(dict.fromkeys(res["library_imports"]))
    if (hashlib.sha256(canon).hexdigest() != res["canonical"]["sha256"]
            or rec["library_imports"] != IMPORTS):
        return {**rec, "status": "unexpected reading"}, None
    rec["status"] = "read"
    return rec, canon.decode().split("\n")[:-1]


# --- one check --------------------------------------------------------------------------------


def request(lines):
    """A `qed.kernel-request/v1`, as the worker sends it to a slot."""
    export = "".join(x + "\n" for x in lines).encode()
    return dumps({"schema": "qed.kernel-request/v1", "environment": ENV,
                  "library": {"image_digest": f"sha256:{IMAGE_SHA}", "name_table_sha256": TABLE_SHA},
                  "export": {"form": FORM, "sha256": hashlib.sha256(export).hexdigest(),
                             "lines": lines},
                  "imports": [{"module": m} for m in IMPORTS]}).encode()


def frame(kind, body):
    return struct.pack(">BI", kind, len(body)) + body


def slot_request(kernel, req, lease, key):
    head = {"schema": "qed.slot-request/v1", "lease": str(lease), "generation": 1, "role": "kernel",
            "kernel": kernel, "closure": CLOSURE, "argv": [KERNELS[kernel]], "env": [],
            "timeout_secs": 120, "cpu_secs": 30,
            "inputs": [{"name": "request", "bytes": len(req),
                        "sha256": hashlib.sha256(req).hexdigest()}]}
    chunks = [frame(3, req[i:i + (1 << 20)]) for i in range(0, len(req), 1 << 20)]
    return b"".join([b"QEDSLOT1", frame(1, dumps(head).encode()), frame(2, key), *chunks,
                     frame(4, b"")])


def open_answer(data, lease, key):
    """The outcome in a slot's sealed answer (crates/qed-verify/src/slot/frame.rs)."""
    from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
    aead, at, seq, plain = ChaCha20Poly1305(key), 8, 0, {}
    if data[:8] != b"QEDSLOT1":
        return {}
    while at < len(data):
        kind, n = struct.unpack(">BI", data[at:at + 5])
        aad = b"QEDSLOT1" + bytes([kind]) + lease.bytes + struct.pack(">q", 1)
        body = aead.decrypt(b"\0" * 4 + struct.pack(">Q", seq), data[at + 5:at + 5 + n], aad)
        plain[kind] = plain.get(kind, b"") + body
        at, seq = at + 5 + n, seq + 1
    return {"outcome": json.loads(plain[0x12]) if 0x12 in plain else None,
            "result": json.loads(plain[0x1f]) if 0x1f in plain else None}


def stat_file(path):
    try:
        return {k: int(v) for k, v in (x.split() for x in path.read_text().splitlines())}
    except (OSError, ValueError):
        return {}


def mib(n):
    return None if n is None else round(n / 1048576, 1)


class Slot:
    """One container, in a slice of its own whose counters outlive the container."""
    count = 0
    lock = threading.Lock()

    def __init__(self, kernel, memory, env_dir):
        with Slot.lock:
            Slot.count += 1
            n = Slot.count
        self.kernel, self.memory = kernel, memory
        self.name, self.slice, self.pin = f"qedb{n}", f"qedb{n}.slice", f"qedbpin{n}"
        self.cg = CG / self.slice
        subprocess.run(["systemd-run", "--quiet", f"--unit={self.pin}", f"--slice={self.slice}",
                        "-p", "MemoryAccounting=yes", "-p", "CPUAccounting=yes",
                        "sleep", "3600"], check=True)
        settings = json.dumps({"environment": ENV, "image_digest": f"sha256:{IMAGE_SHA}",
                               "name_table_sha256": TABLE_SHA, "imports": IMPORTS})
        self.started = time.monotonic()
        self.proc = subprocess.Popen(
            ["docker", "run", "-i", "--name", self.name, "--pull=never", "--runtime", "runsc",
             "--cgroup-parent", self.slice, "--network", "none", "--ulimit",
             "nofile=1048576:1048576", "--user", "65534:65534", "--cap-drop", "ALL",
             "--security-opt", "no-new-privileges", "--read-only", "--cpus", "2",
             "--memory", memory, "--memory-swap", memory, "-e", f"QED_EXPORT_CHECKS={ENV}",
             "-v", f"{env_dir}:/opt/env/{ENV}:ro", VERIFY, "slot", "--role", "kernel",
             "--kernel", kernel, "--binary", KERNELS[kernel], "--closure", CLOSURE,
             "--mode", "resident", "--resident", settings],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.err, self.ready_at, self.ready = b"", None, threading.Event()
        self.out, self.last = b"", None
        self.threads = [threading.Thread(target=self._stderr), threading.Thread(target=self._stdout)]
        for t in self.threads:
            t.start()

    def _stderr(self):
        for line in self.proc.stderr:
            self.err += line
            if b"qed-slot: ready as" in line:
                self.ready_at = time.monotonic()
                self.ready.set()
        self.ready.set()

    def _stdout(self):
        while b := os.read(self.proc.stdout.fileno(), 1 << 16):
            self.last = time.monotonic()
            self.out += b

    def usage(self):
        return stat_file(self.cg / "cpu.stat").get("usage_usec", 0)

    def snapshot(self):
        s = stat_file(self.cg / "memory.stat")
        try:
            cur = int((self.cg / "memory.current").read_text())
        except OSError:
            cur = 0
        return {"current": cur, "anon": s.get("anon", 0), "shmem": s.get("shmem", 0),
                "cache": s.get("file", 0) - s.get("shmem", 0), "kernel": s.get("kernel", 0)}

    def wait_ready(self, timeout=180):
        self.ready.wait(timeout)
        rec = {"kernel": self.kernel, "memory": self.memory}
        self.rec = rec
        if self.ready_at is None:
            rec["gave_up_s"] = round(time.monotonic() - self.started, 3)
            rec["gave_up_cpu_s"] = round(self.usage() / 1e6, 3)
            rec["gave_up_mib"] = {k: mib(v) for k, v in self.snapshot().items()}
            return False
        rec["ready_s"] = round(self.ready_at - self.started, 3)
        m = re.search(rb"after (\d+) ms", self.err)
        rec["ready_in_slot_ms"] = int(m[1]) if m else None
        time.sleep(1)
        rec["ready_mib"] = {k: mib(v) for k, v in self.snapshot().items()}
        rec["ready_cpu_s"] = round(self.usage() / 1e6, 3)
        try:
            rec["ready_peak_mib"] = mib(int((self.cg / "memory.peak").read_text()))
            # A write resets what later reads of this descriptor say.
            self.peak = os.open(self.cg / "memory.peak", os.O_RDWR)
            os.write(self.peak, b"reset\n")
        except OSError as e:
            rec["peak_error"] = repr(e)
            self.peak = None
        return True

    def check(self, req):
        """Send the request, and sample the memory every 5 ms until the container ends."""
        lease, key = uuid.uuid4(), os.urandom(32)
        data = slot_request(self.kernel, req, lease, key)
        top = self.snapshot()
        before = self.usage()
        sent = time.monotonic()

        def write():
            try:
                self.proc.stdin.write(data)
                self.proc.stdin.close()
            except OSError:
                pass
        w = threading.Thread(target=write)
        w.start()
        while self.proc.poll() is None and time.monotonic() - sent < 180:
            s = self.snapshot()
            if s["current"] > top["current"]:
                top = s
            time.sleep(0.005)
        ended = time.monotonic()
        rec = self.rec
        if self.proc.poll() is None:
            subprocess.run(["docker", "kill", self.name], capture_output=True)
        w.join()
        for t in self.threads:
            t.join()
        rec["cgroup_cpu_s"] = round((self.usage() - before) / 1e6, 3)
        rec["wall_s"] = round(self.last - sent, 3) if self.last else None
        rec["exit_s"] = round(ended - sent, 3)
        rec["peak_sample_mib"] = {k: mib(v) for k, v in top.items()}
        if self.peak is not None:
            rec["peak_mib"] = mib(int(os.pread(self.peak, 64, 0)))
            os.close(self.peak)
        try:
            a = open_answer(self.out, lease, key)
        except Exception as e:  # noqa: BLE001 - a bench: the exit code still says the verdict
            a = {"error": repr(e)}
        o = a.get("outcome") or {}
        for k in ("verdict", "code", "exit_code", "signal", "checked", "cpu_ms", "wall_ms"):
            if o.get(k) is not None:
                rec["kernel_" + k] = o[k]
        if o.get("verdict") != "accepted":
            rec["message"] = (o.get("message") or str(a))[-400:]

    def finish(self):
        if self.proc.poll() is None:
            subprocess.run(["docker", "kill", self.name], capture_output=True)
        self.proc.wait()
        for t in self.threads:
            t.join()
        st = subprocess.run(["docker", "inspect", "-f",
                             "{{.State.ExitCode}} {{.State.OOMKilled}}", self.name],
                            capture_output=True, text=True).stdout.split()
        ev = stat_file(self.cg / "memory.events")
        rec = self.rec
        rec["container_exit"] = int(st[0]) if st else None
        rec["oom_killed"] = ev.get("oom_kill", 0) > 0 or (len(st) > 1 and st[1] == "true")
        rec["limit_hits"] = ev.get("max", 0)
        if "kernel_verdict" not in rec:
            rec["stderr"] = self.err[-400:].decode(errors="replace")
        subprocess.run(["docker", "rm", "-f", self.name], capture_output=True)
        subprocess.run(["systemctl", "stop", self.pin, self.slice], capture_output=True)
        return rec


def verdict(r):
    if "kernel_verdict" in r:
        return r["kernel_verdict"]
    where = "before ready" if "ready_s" not in r else "after ready"
    return ("killed for memory " if r["oom_killed"] else f"failed ({r['container_exit']}) ") + where


def check_pair(lines, memory, env_dir):
    """Both kernels at once, each in a new container, as production does."""
    req = request(lines)
    slots = [Slot(k, memory, env_dir) for k in KERNELS]
    with cf.ThreadPoolExecutor(2) as ex:
        ready = list(ex.map(Slot.wait_ready, slots))
        # The pair is leased only when both are ready; a slot that died is reported as such.
        if all(ready):
            list(ex.map(lambda s: s.check(req), slots))
        elif any(ready):
            list(ex.map(lambda x: x[0].check(req) if x[1] else None, zip(slots, ready)))
    recs = [s.finish() for s in slots]
    for r in recs:
        r["verdict"] = verdict(r)
        r["request_bytes"] = len(req)
    return recs


def corrupt(name, lines):
    """False proofs with well-formed canonical lines: (what changed, lines)."""
    def swap(old, new):
        hits = [i for i, x in enumerate(lines) if old in x]
        assert len(hits) == 1 and not any(new in x for x in lines), (old, hits)
        out = list(lines)
        out[hits[0]] = out[hits[0]].replace(old, new)
        return out
    if name == "tiny_prime":  # 1000001 = 101 * 9901
        return "Nat.Prime 1000003 -> Nat.Prime 1000001", swap('"1000003"', '"1000001"')
    if name == "tiny_primes":
        return ("the used constant Nat.exists_infinite_primes -> Nat.exists_prime_and_dvd",
                swap('"exists_infinite_primes"', '"exists_prime_and_dvd"'))
    if name == "tiny_omega":
        return "the bound 26 of the statement's `a ≤ 26` -> 23", swap('"natVal":"26"', '"natVal":"23"')
    return None


def setup(args):
    work, out = Path(args.work), Path(args.out)
    for d in ("src", "olean", "delta", "canon"):
        (work / d).mkdir(parents=True, exist_ok=True)
        os.chmod(work / d, 0o777)
    out.mkdir(parents=True, exist_ok=True)
    try:
        import cryptography
        log("cryptography", cryptography.__version__)
    except ImportError as e:
        log("answers stay sealed, only exit codes are read:", e)
    cpu = next(x for x in Path("/proc/cpuinfo").read_text().splitlines() if "model name" in x)
    log("machine:", cpu, os.cpu_count(), "CPUs;", os.uname().release)
    return work, out, json.loads((HERE / "files.json").read_text())


def prepared(names, manifest, box, work):
    """Compile four files at a time, then read the exports one after another."""
    def one(name):
        try:
            rec = compile_one(name, manifest, box, work)
        except Exception as e:  # noqa: BLE001 - one file must not end the bench
            rec = {"file": name, "status": f"failed: {e!r}"[:500]}
        log("compiled " + dumps(rec))
        return rec
    with cf.ThreadPoolExecutor(4) as ex:
        recs = list(ex.map(one, names))
    todo = []
    for rec in sorted(recs, key=lambda r: r.get("delta_bytes", 0)):
        todo.append(read_one(rec, box, work))
        log("prepared " + dumps(todo[-1][0]))
    return todo


def emit(out, rec):
    rec["machine"] = next(x.split(":")[1].strip() for x in
                          Path("/proc/cpuinfo").read_text().splitlines() if "model name" in x)
    with (out / "records.jsonl").open("a") as f:
        f.write(dumps(rec) + "\n")
    log("RECORD " + dumps(rec))


def shard(args):
    work, out, manifest = setup(args)
    names = [*TINY, *(f["id"] for f in manifest["files"])]
    names = names[args.shard::args.shards]
    box = Box(work, args.env_dir, "qedbox")
    # All preparation ends before the first check, so nothing else uses the runner's CPUs.
    todo = prepared(names, manifest, box, work)
    box.close()
    first = next((lines for _, lines in todo if lines), None)
    if first:  # discarded: the first sandbox reads the library into the page cache
        log("WARMUP " + dumps(check_pair(first, "4g", args.env_dir)))
    for rec, lines in todo:
        rec["kind"], rec["checks"] = "file", []
        if lines:
            for _ in range(2):
                pair = check_pair(lines, "4g", args.env_dir)
                rec["checks"].append(pair)
                if max((r.get("wall_s") or 0) for r in pair) > 8:
                    break
        emit(out, rec)
        try:
            bad = corrupt(rec["file"], lines) if lines and rec["file"] in TINY else None
        except AssertionError as e:
            log(f"no corruption of {rec['file']}: {e}")
            bad = None
        if bad:
            emit(out, {"kind": "corrupt", "file": rec["file"], "change": bad[0],
                       "checks": [check_pair(bad[1], "4g", args.env_dir)]})


def limits(args):
    work, out, manifest = setup(args)
    box = Box(work, args.env_dir, "qedbox")
    files, memories = (HEAVY_FILES, HEAVY_LIMITS) if args.heavy else (LIMIT_FILES, LIMITS)
    todo = prepared(files, manifest, box, work)
    box.close()
    for rec, lines in todo:
        if not lines:
            emit(out, {**rec, "kind": "limit", "checks": []})
            continue
        for memory in reversed(memories):
            pairs = []
            for _ in range(2):
                pairs.append(check_pair(lines, memory, args.env_dir))
                if max((r.get("wall_s") or 0) for r in pairs[-1]) > 8:
                    break
            emit(out, {"kind": "limit", "file": rec["file"], "delta_bytes": rec["delta_bytes"],
                       "memory": memory, "checks": pairs})
    # A node that has not read the library yet: the slot is charged for the page cache it fills.
    lines = next((x[1] for x in todo if x[1]), None)
    for memory in () if args.heavy else ("1g", "2g"):
        if lines:
            subprocess.run(["sync"], check=True)
            Path("/proc/sys/vm/drop_caches").write_text("3")
            emit(out, {"kind": "cold", "file": todo[0][0]["file"], "memory": memory,
                       "checks": [check_pair(lines, memory, args.env_dir)]})


# --- a node that has not read the library -------------------------------------------------------


def cold(args):
    """Drop the page cache, then start pairs one after another until one gets ready: a slot is
    charged for the library pages it is the first to read."""
    work, out, manifest = setup(args)
    box = Box(work, args.env_dir, "qedbox")
    (rec, lines), = prepared(["tiny_prime"], manifest, box, work)
    box.close()
    for memory in ("12g", "4g", "2g", "1g"):
        subprocess.run(["sync"], check=True)
        Path("/proc/sys/vm/drop_caches").write_text("3")
        for attempt in range(1, 5):
            pair = check_pair(lines, memory, args.env_dir)
            emit(out, {"kind": "cold", "file": f"tiny_prime attempt {attempt}", "memory": memory,
                       "checks": [pair]})
            if all(x["verdict"] == "accepted" for x in pair):
                break


# --- where the time after `ready` goes -----------------------------------------------------------


def floor(args):
    """The kernels alone, without the slot, on inputs that end at three places after `ready`:
    `malformed` (read the input, exit), `other closure` (also parse the proof and walk the import
    closure of `Init` alone, then exit) and `proof` (also walk Mathlib's closure, and check)."""
    work, out, manifest = setup(args)
    box = Box(work, args.env_dir, "qedbox")
    (rec, lines), = prepared(["tiny_primes"], manifest, box, work)
    box.close()

    def kernel_input(imports):
        heads = [{"format": "qed.kernel-input/v1", "imports": [[m] for m in imports], "units": 1},
                 {"copies": [], "form": FORM, "kind": "submission", "lines": len(lines)}]
        return "".join(x + "\n" for x in [*map(dumps, heads), *lines]).encode()
    inputs = {"malformed": b"x\n", "other closure": kernel_input(IMPORTS[:1]),
              "proof": kernel_input(IMPORTS)}
    extra = {"lean4lean-4.33.1": ["--config:whnf=1000000000", "--config:lazyDelta=1000000000"]}
    n = 0
    for rep in range(6):
        for runtime in ("runsc", "runc"):
            for kernel, binary in KERNELS.items():
                for what, data in inputs.items():
                    n += 1
                    p = subprocess.Popen(
                        ["docker", "run", "-i", "--rm", "--name", f"qedf{n}", "--pull=never",
                         "--runtime", runtime, "--network", "none", "--ulimit",
                         "nofile=1048576:1048576", "--user", "65534:65534", "--cap-drop", "ALL",
                         "--security-opt", "no-new-privileges", "--read-only", "--cpus", "2",
                         "--memory", "4g", "--memory-swap", "4g",
                         "-e", f"LEAN_PATH=/opt/env/{ENV}/lib/lean:{TC}/lib/lean",
                         "-e", f"LEAN_SYSROOT={TC}", "-v", f"{args.env_dir}:/opt/env/{ENV}:ro",
                         "--entrypoint", binary, VERIFY, *extra.get(kernel, []), "--pool", *IMPORTS],
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    ready = p.stdout.readline()
                    time.sleep(1)
                    t = time.monotonic()
                    p.stdin.write(data)
                    p.stdin.close()
                    said, printed = p.stdout.readline(), time.monotonic()
                    err = p.stderr.read()
                    p.stdout.read()
                    done = time.monotonic()
                    # The first repetition warms the page cache.
                    if rep:
                        emit(out, {"kind": "floor", "runtime": runtime, "kernel": kernel,
                                   "input": what, "ready": ready.decode().strip(),
                                   "exit": p.wait(), "answer_s": round(printed - t, 3),
                                   "end_s": round(done - t, 3),
                                   "said": (said + err).decode(errors="replace")[:160]})
                    else:
                        p.wait()


# --- summary ----------------------------------------------------------------------------------


def med(xs):
    xs = [x for x in xs if x is not None]
    return round(statistics.median(xs), 3) if xs else None


def best(rec, kernel, key):
    """The median over a file's repetitions."""
    f = key if callable(key) else (lambda r: r.get(key))
    return med([f(r) for pair in rec["checks"] for r in pair if r["kernel"] == kernel])


def row(cells):
    log("| " + " | ".join("-" if c is None else str(c) for c in cells) + " |")


def summary(args):
    recs = [json.loads(x) for p in sorted(Path(args.data).rglob("records.jsonl"))
            for x in p.read_text().splitlines()]
    files = sorted((r for r in recs if r["kind"] == "file"), key=lambda r: r.get("delta_bytes", 0))
    row(["file", "delta KB", "decls", "reader ms wall/CPU/MiB (1280)", "reader 512", "lean wall s",
         "lean CPU s", "lean4lean wall s", "lean4lean CPU s", "verdicts", "ready s", "MiB at ready",
         "peak MiB"])
    row(["---"] * 13)
    slow, ks = [], list(KERNELS)
    for r in files:
        rd, rs = r.get("reader_1280", {}), r.get("reader_512", {})
        ok = bool(r["checks"])
        flat = [x for p in r["checks"] for x in p]
        w = [best(r, k, "wall_s") for k in ks] if ok else [None, None]
        c = [best(r, k, "cgroup_cpu_s") for k in ks] if ok else [None, None]
        verdicts = "/".join(sorted({x["verdict"] for x in flat})) or r["status"]
        row([r["file"], round(r.get("delta_bytes", 0) / 1000, 1), r.get("declarations"),
             f"{rd.get('wall_ms')}/{rd.get('cpu_ms')}/{rd.get('peak_mib')}",
             rs.get("outcome"), w[0], c[0], w[1], c[1], verdicts,
             med([x.get("ready_s") for x in flat]),
             med([x["ready_mib"]["current"] for x in flat if "ready_mib" in x]),
             max((x.get("peak_mib") or 0 for x in flat), default=None)])
        if ok and all(x["verdict"] != "accepted" for x in flat) or not ok:
            continue
        slow.append((max(w), r))
    n = len(slow)
    log(f"\nfiles with a verdict: {n}")
    for t in (0.5, 1, 3):
        k = sum(1 for s, _ in slow if s < t)
        log(f"slower kernel under {t} s after ready: {k}/{n}")
    if slow:
        log("median of the slower kernel:", med([s for s, _ in slow]))
    flat = [x for r in files for p in r["checks"] for x in p]
    for k in ks:
        xs = [x for x in flat if x["kernel"] == k]
        log(k, "median wall", med([best(r, k, "wall_s") for _, r in slow]), "CPU",
            med([best(r, k, "cgroup_cpu_s") for _, r in slow]), "| ready s median",
            med([x.get("ready_s") for x in xs]), "max", max((x.get("ready_s") or 0 for x in xs), default=0),
            "| at ready MiB", {f: med([x["ready_mib"][f] for x in xs if "ready_mib" in x])
                               for f in ("current", "anon", "shmem", "cache", "kernel")},
            "| peak MiB max", max((x.get("peak_mib") or 0 for x in xs), default=0))
    log("\ncorrupted proofs")
    for r in recs:
        if r["kind"] == "corrupt":
            log(r["file"], r["change"], [(x["kernel"], x["verdict"], x.get("kernel_exit_code"),
                                          (x.get("message") or "")[:200]) for x in r["checks"][0]])
    log("\nwhere the time after ready goes: median s to the answer line, to the end of the process")
    keys = sorted({(r["runtime"], r["kernel"], r["input"]) for r in recs if r["kind"] == "floor"})
    for key in keys:
        rs = [r for r in recs if r["kind"] == "floor"
              and (r["runtime"], r["kernel"], r["input"]) == key]
        log(*key, "|", med([r["answer_s"] for r in rs]), med([r["end_s"] for r in rs]),
            "| exits", sorted({r["exit"] for r in rs}), "| n", len(rs))
    log("\nmemory limits")
    row(["file", "delta KB", "limit", "lean", "lean4lean", "peak MiB lean/lean4lean", "wall s",
         "ready s", "limit hits"])
    row(["---"] * 9)
    for r in recs:
        if r["kind"] in ("limit", "cold"):
            by = {k: [x for p in r["checks"] for x in p if x["kernel"] == k] for k in ks}
            row([r["file"] + (" (cold cache)" if r["kind"] == "cold" else ""),
                 round(r.get("delta_bytes", 0) / 1000, 1), r.get("memory"),
                 *(", ".join(x["verdict"] for x in by[k]) for k in ks),
                 "/".join(str(max((x.get("peak_mib") or 0 for x in by[k]), default=None)) for k in ks),
                 "/".join(str(med([x.get("wall_s") for x in by[k]])) for k in ks),
                 "/".join(str(med([x.get("ready_s") for x in by[k]])) for k in ks),
                 max((x["limit_hits"] for k in ks for x in by[k]), default=None)])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["shard", "limits", "floor", "cold", "summary"])
    ap.add_argument("--work")
    ap.add_argument("--out")
    ap.add_argument("--data")
    ap.add_argument("--env-dir")
    ap.add_argument("--heavy", action="store_true")
    ap.add_argument("--shard", type=int, default=0)
    ap.add_argument("--shards", type=int, default=1)
    args = ap.parse_args()
    {"shard": shard, "limits": limits, "floor": floor, "cold": cold,
     "summary": summary}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
