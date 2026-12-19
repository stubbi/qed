"""Run commands one after another, stop at the first that fails, and print the wall time and peak
RSS of each as one JSON line. Commands are separated by `--`.

    python3 wrap.py <command> [-- <command> ...]

measure.py runs it natively or inside a runsc sandbox, where the host cannot see the processes.
"""

import json
import os
import sys
import time


def main() -> None:
    commands, current = [], []
    for arg in sys.argv[1:]:
        if arg == "--":
            commands.append(current)
            current = []
        else:
            current.append(arg)
    if current:
        commands.append(current)
    runs = []
    start = time.time()
    for command in commands:
        t = time.time()
        pid = os.fork()
        if pid == 0:
            null = os.open("/dev/null", os.O_WRONLY)
            os.dup2(null, 1)
            os.execv(command[0], command)
        _, status, usage = os.wait4(pid, 0)
        code = os.waitstatus_to_exitcode(status)
        runs.append({
            "command": " ".join([os.path.basename(command[0]), *command[1:]]),
            "exit": code,
            "wall_s": round(time.time() - t, 2),
            "maxrss_mib": round(usage.ru_maxrss / 1024),
        })
        if code != 0:
            break
    print(json.dumps({"total_s": round(time.time() - start, 2), "runs": runs}))


if __name__ == "__main__":
    main()
