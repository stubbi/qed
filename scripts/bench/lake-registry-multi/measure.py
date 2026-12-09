#!/usr/bin/env python3
"""Measure an inherited dependency and two direct dependencies with stock Lake 4.33.1.

Only local source packages and loopback HTTP are used. No QED service or verdict.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


TOOLCHAIN = "leanprover/lean4:v4.33.1"
LEAN_COMMIT = "819816b2e0a3bf405af45ae5c7af2491d8f5bee6"
PACKAGES = ("base", "mid", "alt")
FILES = {
    "base/lakefile.toml": '''name = "base"
defaultTargets = ["Base"]
[[lean_lib]]
name = "Base"
globs = ["Base.+"]
''',
    "base/Base/Core.lean": "theorem Base.zero_add (n : Nat) : 0+n=n := Nat.zero_add n\n",
    "base/Base/Unused.lean": "theorem Base.unused (n : Nat) : n=n := rfl\n",
    "mid/lakefile.toml": '''name = "mid"
defaultTargets = ["Mid"]
[[require]]
name = "base"
path = "../base"
[[lean_lib]]
name = "Mid"
globs = ["Mid.+"]
''',
    "mid/Mid/Core.lean": "import Base.Core\ntheorem Mid.zero_add (n : Nat) : 0+n=n := Base.zero_add n\n",
    "mid/Mid/Unused.lean": "import Base.Unused\ntheorem Mid.unused (n : Nat) : n=n := Base.unused n\n",
    "alt/lakefile.toml": '''name = "alt"
defaultTargets = ["Alt"]
[[lean_lib]]
name = "Alt"
globs = ["Alt.+"]
''',
    "alt/Alt/Core.lean": "theorem Alt.add_zero (n : Nat) : n+0=n := Nat.add_zero n\n",
    "alt/Alt/Unused.lean": "theorem Alt.unused (n : Nat) : n=n := rfl\n",
    "client/lakefile.toml": '''name = "client"
defaultTargets = ["Client"]
[[require]]
name = "mid"
path = "../mid"
[[require]]
name = "alt"
path = "../alt"
[[lean_lib]]
name = "Client"
''',
    "client/Client.lean": "import Mid.Core\nimport Alt.Core\ntheorem fresh (n : Nat) : 0+(n+1)+0=n+1 := (Alt.add_zero (0+(n+1))).trans (Mid.zero_add (n+1))\n",
}


def run(args, cwd, env):
    start = time.monotonic()
    result = subprocess.run(args, cwd=cwd, env=env, text=True, capture_output=True, timeout=120)
    output = result.stdout + result.stderr
    if result.returncode:
        raise RuntimeError(f"{args}: {output}")
    return time.monotonic() - start, output


def setup(root, env):
    for name, contents in FILES.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents)
    for pkg in (*PACKAGES, "client"):
        (root / pkg / "lean-toolchain").write_text(TOOLCHAIN + "\n")
    revisions = {}
    for pkg in PACKAGES:
        directory = root / pkg
        run(["git", "init", "-q", "--template="], directory, env)
        run(["git", "add", "."], directory, env)
        run(["git", "-c", "user.name=QED", "-c", "user.email=research@example.invalid",
             "commit", "-qm", pkg], directory, env)
        revisions[pkg] = run(["git", "rev-parse", "HEAD"], directory, env)[1].strip()
    return revisions


def sha(data):
    return hashlib.sha256(data).hexdigest()


def build_names(log, kind):
    return set(re.findall(rf"\b{kind} ([A-Za-z.]+)(?: \(|\n)", log))


def measure(lake, root, rounds):
    # Do not inherit user credentials, config, hooks, Lean paths or proxies.
    home = root / "home"
    temp = root / "temp"
    home.mkdir()
    temp.mkdir()
    env = {
        "PATH": str(lake.parent) + os.pathsep + os.defpath,
        "HOME": str(home),
        "TMPDIR": str(temp),
        "LC_ALL": "C",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_TERMINAL_PROMPT": "0",
    }
    env["LAKE_ARTIFACT_CACHE"] = "true"
    env["LAKE_CONFIG"] = str(root / "lake.toml")
    (root / "lake.toml").write_text("")
    env["LAKE_CACHE_DIR"] = str(root / "producer-cache")
    version = run([str(lake), "--version"], root, env)[1].strip()
    commit = run([str(lake.parent / "lean"), "--githash"], root, env)[1].strip()
    if (f"5.0.0-src+{LEAN_COMMIT[:7]} (Lean version 4.33.1)" not in version
            or commit != LEAN_COMMIT):
        raise RuntimeError(f"Expected Lean {LEAN_COMMIT}, got {version} ({commit})")
    producer = root / "producer"
    revs = setup(producer, env)
    for pkg in (*PACKAGES, "client"):
        run([str(lake), "update"], producer / pkg, env)
    served = {}
    for pkg in PACKAGES:
        mapping = root / f"{pkg}.jsonl"
        run([str(lake), "--no-cache", "-v", "build", pkg.title(),
             "-o", str(mapping)], producer / pkg, env)
        data = mapping.read_bytes()
        served[f"/r/{pkg}/{revs[pkg]}.jsonl"] = data
        rows = data.splitlines()[1:]
        if len(rows) != 2:
            raise RuntimeError(f"Expected two modules in {pkg}, got {len(rows)}")
        for row in rows:
            _, file = json.loads(row)
            if not re.fullmatch(r"[0-9a-f]{16}\.ltar", file):
                raise RuntimeError(f"Unexpected artifact name {file}")
            served[f"/a/{pkg}/{file[:16]}.art"] = (
                root / "producer-cache" / "artifacts" / file).read_bytes()
    manifest = {name: sha(data) for name, data in served.items()}
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            data = served.get(self.path)
            if data is None or sha(data) != manifest.get(self.path):
                requests.append((self.path, -1))
                self.send_error(404)
                return
            requests.append((self.path, len(data)))
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            port = server.server_port
            config = f'''cache.defaultService = "qed"
[[cache.service]]
name = "qed"
kind = "s3"
artifactEndpoint = "http://127.0.0.1:{port}/a"
revisionEndpoint = "http://127.0.0.1:{port}/r"
'''
            (root / "lake.toml").write_text(config)
            trials = []
            for i in range(rounds):
                result = {}
                # Alternate the baseline ordering to reduce warm-host bias.
                for mode in (("cold", "lazy") if i % 2 == 0 else ("lazy", "cold")):
                    dest = root / f"{mode}-{i}"
                    shutil.copytree(producer, dest, ignore=shutil.ignore_patterns(".lake"))
                    env["LAKE_CACHE_DIR"] = str(root / f"cache-{mode}-{i}")
                    start_requests = len(requests)
                    if mode == "lazy":
                        mapping_seconds = sum(run(
                            [str(lake), "cache", "get", "--service=qed", f"--scope={pkg}",
                             f"--rev={revs[pkg]}", "--mappings-only"],
                            dest / pkg, env)[0] for pkg in PACKAGES)
                        if len(requests) - start_requests != len(PACKAGES):
                            raise RuntimeError("Expected three mapping requests before build")
                        result["mapping_seconds"] = mapping_seconds
                    command = [str(lake), "-v", "build"]
                    if mode == "cold":
                        command.insert(1, "--no-cache")
                    seconds, log = run(command, dest / "client", env)
                    result[f"{mode}_build_seconds"] = seconds
                    if mode == "cold":
                        if build_names(log, "Built") != {"Base.Core", "Mid.Core", "Alt.Core", "Client"}:
                            raise RuntimeError(log)
                        if len(requests) != start_requests:
                            raise RuntimeError("Cold build unexpectedly fetched artifacts")
                        continue
                    if build_names(log, "Fetched") != {"Base.Core", "Mid.Core", "Alt.Core"} or build_names(log, "Built") != {"Client"}:
                        raise RuntimeError(log)
                    fetched = requests[start_requests:]
                    expected_maps = {f"/r/{pkg}/{revs[pkg]}.jsonl" for pkg in PACKAGES}
                    actual_maps = {p for p, _ in fetched if p.startswith("/r/")}
                    actual_packages = sorted(p.split("/")[2] for p, _ in fetched if p.startswith("/a/"))
                    if (len(fetched) != 2 * len(PACKAGES) or any(n < 0 for _, n in fetched)
                            or actual_maps != expected_maps or actual_packages != sorted(PACKAGES)):
                        raise RuntimeError(f"Expected exactly three maps and three archives: {fetched}")
                    result["mapping_bytes"] = sum(n for p, n in fetched if p.startswith("/r/"))
                    result["artifact_bytes"] = sum(n for p, n in fetched if p.startswith("/a/"))
                    for pkg in PACKAGES:
                        for part in ("olean", "ilean", "c"):
                            section = ".lake/build/ir" if part == "c" else ".lake/build/lib/lean"
                            path = Path(pkg) / section / pkg.title() / f"Core.{part}"
                            if sha((producer / path).read_bytes()) != sha((dest / path).read_bytes()):
                                raise RuntimeError(f"Restored artifact differs: {path}")
                    # The next theorem is new; it is not an exact-result cache hit.
                    (dest / "client/Client.lean").write_text(FILES["client/Client.lean"].replace("theorem fresh ", "theorem other "))
                    before = len(requests)
                    seconds, log = run([str(lake), "-v", "build"], dest / "client", env)
                    if build_names(log, "Built") != {"Client"} or len(requests) != before:
                        raise RuntimeError(f"Warm edit rebuilt dependencies or fetched artifacts: {log}")
                    result["warm_edit_seconds"] = seconds
                trials.append(result)
                print(json.dumps(result), flush=True)
            return {"version": version, "rounds": rounds,
                    "median_seconds": {k: statistics.median(t[k] for t in trials)
                                       for k in trials[0] if k.endswith("seconds")},
                    "available_archives": 6, "available_archive_bytes": sum(len(v) for k, v in served.items() if k.startswith("/a/"))}
        finally:
            server.shutdown()
            thread.join()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", type=Path, required=True, help="Path to the pinned native Lake binary")
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    with tempfile.TemporaryDirectory(prefix="qed-lake-registry-") as directory:
        print(json.dumps(measure(args.lake.absolute(), Path(directory), args.rounds), indent=2))


if __name__ == "__main__":
    main()
