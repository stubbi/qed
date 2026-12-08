#!/usr/bin/env python3
"""Read host descriptor limits and counts for one Docker sandbox (Linux).

No command lines or file names enter the evidence. The diagnostic caller samples
a dedicated, untimed replay, because counting tens of thousands of descriptors
can itself cost time. Counts are sampled high-water marks, not exact maxima.
"""
import argparse
import json
from pathlib import Path


def nofile(text):
    for line in text.splitlines():
        fields = line.split()
        if fields[:3] == ["Max", "open", "files"] and len(fields) >= 5:
            soft, hard = fields[3:5]
            return {k: "unlimited" if v == "unlimited" else int(v)
                    for k, v in (("soft", soft), ("hard", hard))}
    raise ValueError("missing Max open files in /proc/<pid>/limits")


def argv(process):
    return process.joinpath("cmdline").read_bytes().decode(errors="replace").rstrip("\0").split("\0")


def snapshot(proc, cgroup, container, sentry_pid):
    """The enforcing cgroup's processes, plus the matching containerd shim."""
    pids = {sentry_pid}
    for group in cgroup.rglob("cgroup.procs"):
        pids.update(int(pid) for pid in group.read_text().split())
    shims = set()
    parents = {}
    for process in proc.iterdir():
        if not process.name.isdecimal():
            continue
        try:
            comm = (process / "comm").read_text().strip()
            status = process / "status"
            if status.exists():
                for line in status.read_text().splitlines():
                    if line.startswith("PPid:"):
                        parents[int(process.name)] = int(line.split()[1])
                        break
            if comm.startswith("containerd-shim"):
                args = argv(process)
                if container in args or f"-id={container}" in args:
                    shims.add(int(process.name))
        except (FileNotFoundError, ProcessLookupError):
            continue
    # The shim may be a subreaper for runtime helpers. Include its descendants
    # even if a runtime placed a helper outside the enforcing cgroup.
    pids.update(shims)
    while True:
        children = {pid for pid, parent in parents.items() if parent in pids}
        if children <= pids:
            break
        pids.update(children)
    rows = []
    for pid in sorted(pids):
        process = proc / str(pid)
        try:
            comm = (process / "comm").read_text().strip()
            executable = argv(process)[0]
            if pid in shims:
                role = "shim"
            elif pid == sentry_pid or comm == "gvisor_sentry" or executable == "runsc-sandbox":
                role = "sentry"
            elif comm == "runsc-gofer" or executable == "runsc-gofer":
                role = "gofer"
            else:
                role = "other"
            rows.append({"pid": pid, "role": role, "comm": comm,
                         "nofile": nofile((process / "limits").read_text()),
                         "open_fds": sum(1 for _ in (process / "fd").iterdir())})
        except (FileNotFoundError, ProcessLookupError):
            continue
    return rows


def runtime_limits_ok(rows, limit):
    """Require evidence for shim and Sentry; if a Gofer exists check it too."""
    roles = {row["role"] for row in rows}
    if not {"shim", "sentry"} <= roles:
        return False
    for row in rows:
        if row["role"] == "other":
            continue
        soft, hard = row["nofile"]["soft"], row["nofile"]["hard"]
        # The shim's measured limit is evidence about inheritance. The actual
        # sandbox limit must be finite on Sentry and Gofer, which hold file FDs.
        if row["role"] != "shim" and (soft != limit or hard != limit):
            return False
    return True


def main():
    a = argparse.ArgumentParser(description=__doc__)
    a.add_argument("--container", required=True)
    a.add_argument("--cgroup", type=Path, required=True)
    a.add_argument("--sentry-pid", type=int, required=True)
    args = a.parse_args()
    proc = Path("/proc")
    print(json.dumps({"processes": snapshot(proc, args.cgroup, args.container, args.sentry_pid),
                      "host_file_nr": (proc / "sys/fs/file-nr").read_text().split()}))


if __name__ == "__main__":
    main()
