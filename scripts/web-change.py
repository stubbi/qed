#!/usr/bin/env python3
"""Classify a complete ancestor diff. Unrecognized inputs always require full image checks."""
import re
import subprocess
import sys


def classify(base, head):
    if not all(re.fullmatch(r"[0-9a-f]{40}", value) for value in (base, head)):
        return "full"
    try:
        subprocess.run(["git", "merge-base", "--is-ancestor", base, head],
                       check=True, capture_output=True, timeout=30)
        diff = subprocess.run(["git", "diff", "--no-renames", "--name-only", "-z", base, head],
                              check=True, capture_output=True, timeout=30).stdout
        names = [name.decode("utf-8") for name in diff.split(b"\0") if name]
    except (subprocess.SubprocessError, UnicodeError, OSError):
        return "full"
    web = False
    for name in names:
        if any(ord(c) < 32 or ord(c) == 127 for c in name):
            return "full"
        # Workspace binary selection unifies dependency features across member manifests.
        if name.endswith("/Cargo.toml"):
            return "full"
        if name.startswith(("web/", "crates/qed-web/")):
            web = True
        elif not (name.startswith("docs/") or name in {
            "AGENTS.md", "CLAUDE.md", "README.md", "design.md", "LICENSE",
        }):
            return "full"
    return "web" if web else "docs"


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: web-change.py <base commit> <head commit>")
    print(classify(*sys.argv[1:]))
