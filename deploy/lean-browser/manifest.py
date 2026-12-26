"""Write manifest.json for a bundle that deploy/lean-browser/build.sh made.

usage: python3 -I manifest.py <bundle-dir> <variant> <lean-tag> <lean-commit> <emsdk> <qed-commit>

The manifest names every file of the bundle with its size and SHA-256, so the page can check what
it fetched, and records the download a learner pays: the module and the library compressed as one
archive each, with gzip and, when the `brotli` tool is there, with brotli.
"""

import gzip
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile


def compressed(data):
    sizes = {"gzip": len(gzip.compress(data, compresslevel=9, mtime=0))}
    if shutil.which("brotli"):
        out = subprocess.run(["brotli", "-c", "-q", "11"], input=data, capture_output=True, check=True)
        sizes["brotli"] = len(out.stdout)
    return sizes


def main():
    root, variant, tag, commit, emsdk, qed = sys.argv[1:7]
    files = []
    for d, _, names in os.walk(root):
        for n in sorted(names):
            path = os.path.join(d, n)
            rel = os.path.relpath(path, root)
            if rel == "manifest.json":
                continue
            with open(path, "rb") as f:
                data = f.read()
            files.append({"path": rel, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()})
    files.sort(key=lambda f: f["path"])
    lib = io.BytesIO()
    with tarfile.open(fileobj=lib, mode="w") as tar:
        for f in files:
            if f["path"].startswith("lib/"):
                tar.add(os.path.join(root, f["path"]), arcname=f["path"][4:], recursive=False)
    with open(os.path.join(root, "qedlean.wasm"), "rb") as f:
        wasm = f.read()
    manifest = {
        "variant": variant,
        "lean": {"tag": tag, "commit": commit},
        "emscripten": emsdk,
        "qed": qed,
        "files": files,
        "bytes": sum(f["bytes"] for f in files),
        "download": {"qedlean.wasm": compressed(wasm), "lib.tar": compressed(lib.getvalue())},
    }
    with open(os.path.join(root, "manifest.json"), "w") as f:
        json.dump(manifest, f, indent=1)
        f.write("\n")
    mb = 1 << 20
    print(f"{variant}: {len(files)} files, {manifest['bytes'] / mb:.1f} MiB; download "
          + ", ".join(f"{k} {v / mb:.1f} MiB" for k, v in {
              "gzip": manifest["download"]["qedlean.wasm"]["gzip"] + manifest["download"]["lib.tar"]["gzip"],
              **({"brotli": manifest["download"]["qedlean.wasm"]["brotli"]
                  + manifest["download"]["lib.tar"]["brotli"]} if "brotli" in manifest["download"]["lib.tar"] else {}),
          }.items()))


if __name__ == "__main__":
    main()
