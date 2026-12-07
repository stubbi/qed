# Lean imports under gVisor

The measurements of ADR 0027 (file access of step mounts) and ADR 0032 (one library directory) come
from this harness. It runs `lean`, or a replay of the file calls of a Lean import, natively and
under runsc with the mounts a QED step pod has, and reports system call counts, CPU time, wall time
and memory per run.

## What it models, and what it does not

A run is one runsc container started with `runsc run --ignore-cgroups --network=none` and an OCI
bundle (`config.example.json` is one): uid and gid 65534, the host's root read-only (it holds the
toolchain at `/opt/lean/v4.33.1`, as the verifier image does), the library read-only at
`/opt/env/<id>` (as the image volume's `subPath` is), and the work directory and `/tmp` read-write
(as the run volume's `subPath`s and the `emptyDir` are). The runsc release and its flags are
production's: `runsc.toml` in stubbi/cloud sets only `systemd-cgroup`.

Production differs: a pause container with the step as a subcontainer, `systemd-cgroup` with the
pod's CPU and memory limits, an image volume mounted by containerd, and Hetzner's CPUs. Numbers from
here compare variants on one machine; they do not predict production times.

A host that limits a process to 20,000 open files cannot map the whole `import Mathlib` closure
under runsc: with directfs each mapped file holds two host descriptors in the Sentry (about 105,000).
Hence two stand-ins: a real import that fits (`lean-ring`, `import Mathlib.Algebra.Ring.Basic`,
1,540 modules), and a replay of the file calls of the whole `import Mathlib` (`lookups-mathlib`).

## Setup

Needs root, cgroup v1 (memory and cpuacct controllers), curl, zstd, tar, strace, a C compiler, about
6.5 GB in `$GVI_WORK` (default `/var/tmp/gvisor-imports`), and Lean v4.33.1 at `/opt/lean/v4.33.1`
whose `lean --githash` is the library's (`819816b2…`, checked).

```sh
python3 setup.py
```

It downloads runsc 20261012.0 and checks the SHA-512 that stubbi/cloud pins, streams the one layer
of the pinned library image `qed-env@sha256:55057dd8…` into `$GVI_WORK/env` (module files and
`library.json` only) and checks the layer digest, builds the two extra layouts next to the
packages' directories (`lib/lean`: hard links of every package's entries; `lib/roots`: one
relative symbolic link per entry), and compiles `replay.c`.

## Layouts

`common.py` defines each `LEAN_PATH` as directories in order (`T` is the toolchain's `lib/lean`;
Lean appends it once more after `LEAN_PATH` in every layout):

| Layout | `LEAN_PATH` |
| --- | --- |
| `a` | `T`, then the library's nine directories in Lake's order: the worker's composition before ADR 0032 |
| `a-tlast` | the nine directories, then `T` |
| `b` | `T`, then the nine ordered by how many modules of `import Mathlib` each holds |
| `b-tsecond` | Mathlib's directory, `T`, then the other eight by size |
| `c`, `c-tlast` | `T` and `lib/lean`, in either order |
| `d`, `d-tlast` | `T` and `lib/roots`, in either order |

## Counting the calls

```sh
python3 trace.py mathlib a a-tlast b b-tsecond c c-tlast d d-tlast
python3 trace.py ring a b-tsecond c-tlast d-tlast
```

`trace.py` runs `lean` natively under `strace -f` and prints, per layout, the `statx` calls (and how
many failed, split by whether the module root is the toolchain's), the `openat` calls, the calls
on a path in the library (`on_library`) and Lean's fixed-address maps of module files, counting
only calls on the toolchain, the library and the work directory. It writes the calls to `$GVI_WORK/ops/<source>-<layout>.ops` for the replay. The
counts depend only on Lean, the library and the layout. `traces/mathlib-a.ops.gz` is the trace of
layout `a` (SHA-256 of the uncompressed file
`7446ddd454e92ff567a7627352097e8ff91c6764e1d447fe500f8ce0f1d7d98f`); to use it without tracing:

```sh
gunzip -c traces/mathlib-a.ops.gz > "$GVI_WORK/ops/mathlib-a.ops"
```

## Timing

```sh
# one run of each cell
python3 bench.py run lean-ring:native:a lean-ring:shared:a lean-ring:exclusive:a
# N rounds, each with every cell once, interleaved
python3 bench.py rounds 6 out.jsonl lookups-mathlib:native:a lookups-mathlib:shared:a \
    lookups-mathlib:exclusive:a lookups-mathlib:shared:c-tlast lookups-mathlib:exclusive:c-tlast
python3 bench.py summary out.jsonl
```

A cell is `WORKLOAD:RUNNER:LAYOUT[:cold][:mem=BYTES]`:

- `lean-<source>` runs `lean` on `empty` (a `prelude` file: the sandbox's start), `ring` or
  `mathlib`; `lookups-<source>` replays the recorded calls (`replay.c`: `stat` for each `statx`;
  `open`, `fstat`, a 64-byte read and `close` for each `openat`; nothing is mapped);
  `read-<source>` runs `cat` on every file the recorded calls open, as a page cache warm-up would.
- `native` runs on the host. `shared` is runsc with production's flags; `exclusive` adds
  `--file-access-mounts=exclusive`; `overlay-none`, `directfs-off`, `dcache` and
  `exclusive-dcache` are the other single changes of ADR 0027.
- `cold` drops the host's page cache first; `mem=` sets the run's memory limit.

Each run gets its own memory and cpuacct cgroup. It reports:

- `wall_s`: from start to the container's end, the sandbox's start included;
- `cpu_s`, `user_s`, `sys_s`: `cpuacct.usage` and `cpuacct.stat` of the run's cgroup: the
  application, the Sentry and the gofer;
- `memory_file_mib`: the peak of `shmem` in `memory.stat`, polled every 100 ms. runsc keeps the
  Sentry's memory file in a memfd, so its pages are `shmem`;
- `page_cache_filled_mib`: the peak of `cache` minus `shmem`: page cache the run brought in. A
  page someone else already cached is not charged again, so with a warm cache it is near zero, and
  after a warm-up it is what the warm-up left out;
- `limit_hits`: `memory.failcnt`, the times the run reached its memory limit;
- `load_before`, `load_after`: the host's one-minute load average.

`summary` prints, per cell, the number of runs, min/median/max of wall and CPU time, the largest
peaks, and the load range. On a shared machine, compare cells of the same rounds; the call counts
are the results that do not depend on load.

## The tables of ADR 0027

```sh
python3 trace.py mathlib a
# shared against exclusive on the lookups of import Mathlib (13 rounds)
python3 bench.py rounds 13 lookups.jsonl lookups-mathlib:native:a lookups-mathlib:shared:a \
    lookups-mathlib:exclusive:a
# every setting on the Ring import, the toolchain after the library, and an empty file (6 rounds)
python3 bench.py rounds 6 ring.jsonl lean-empty:native:a lean-empty:shared:a \
    lean-empty:exclusive:a lean-ring:native:a-tlast lean-ring:shared:a-tlast \
    lean-ring:exclusive:a-tlast lean-ring:overlay-none:a-tlast lean-ring:directfs-off:a-tlast \
    lean-ring:dcache:a-tlast lean-ring:exclusive-dcache:a-tlast
python3 bench.py summary lookups.jsonl ring.jsonl
```

The per-round ratios divide a runner's `cpu_s` by `shared`'s in the same round: the n-th line of
each cell in the output file belongs to round n.

## The tables of ADR 0032

```sh
python3 trace.py mathlib a a-tlast b b-tsecond c c-tlast d d-tlast
python3 trace.py ring a b-tsecond c c-tlast d-tlast
cells=""
for layout in a b-tsecond c c-tlast d-tlast; do
  for runner in native shared exclusive; do cells="$cells lookups-mathlib:$runner:$layout"; done
done
for layout in a b-tsecond c-tlast d-tlast; do
  for runner in native shared exclusive; do cells="$cells lean-ring:$runner:$layout"; done
done
python3 bench.py rounds 5 layouts.jsonl $cells
python3 bench.py rounds 8 paired.jsonl lookups-mathlib:shared:a lookups-mathlib:shared:c-tlast \
    lookups-mathlib:exclusive:a lookups-mathlib:exclusive:c-tlast lean-ring:shared:a \
    lean-ring:shared:c-tlast
```

## Page cache warm-up

```sh
python3 trace.py ring a-tlast
for i in 1 2; do
  python3 bench.py run read-ring:shared:a-tlast:cold:mem=67108864 lean-ring:shared:a-tlast
  python3 bench.py run read-ring:shared:a-tlast:cold:mem=2147483648 lean-ring:shared:a-tlast
  python3 bench.py run lean-ring:shared:a-tlast:cold lean-ring:shared:a-tlast
  python3 bench.py run lean-ring:native:a-tlast:cold lean-ring:native:a-tlast
done
```

In the first two lines of the loop, the first cell reads the Ring closure under gVisor with a
64 MiB or 2 GiB limit, from a cold page cache; the second imports it. The third line imports from a
cold page cache, then again ("the import itself, just before"); the fourth does the same natively.
`page_cache_filled_mib` of an import is what was not in the host's page cache before it.
