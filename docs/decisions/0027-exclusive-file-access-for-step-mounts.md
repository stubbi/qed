# 0027: Step pods cache the lookups on their mounts

Status: proposed, 7 Dec 2026. Takes effect with one runsc setting on the QED Lean nodes, which
stubbi/cloud owns (decision 1). Follows issue #163 and ADR 0022. Answers the measurement that
#171 (ADR 0025, decision 2) asks for, for the runsc settings and the page cache.

## Context

Every build, export and module kernel step of a library run starts a Lean process that imports the
library's closure. In production on 7 Dec 2026 an import cost about 25 to 30 s under gVisor: a
one-module counted kernel step took 39 s, while the advisory kernels, which read only an export
file, took 11 to 23 s. A pair has about 19 such steps.

**What an import asks of the file system.** `lean` on a file whose only line is `import Mathlib`,
in `v4.33.1-fc-9097e2f9`, traced natively with `strace -f`:

- 10,498 modules, each with five files (`.olean`, `.olean.server`, `.olean.private`, `.ir.sig`,
  `.ir`): 52,527 `openat` and 52,549 `mmap` calls.
- 311,309 `statx` calls, 269,316 of which fail. Lean finds a module by trying each directory of
  `LEAN_PATH` in turn (`SearchPath.findWithExt`, two calls for each directory without the module),
  and it does that twice for each module, once for its `.olean` and once for its IR. The toolchain
  and seven packages come before Mathlib's directory, so a Mathlib module costs 32 failed calls.
- 312,766 of the 363,827 calls name a path on the library's image volume.

**How gVisor serves them** (runsc 20261012.0, the release `stubbi/cloud` pins):

- Each call is a trap into the Sentry, on systrap, runsc's default platform, which production
  uses. In the lookup replay below a call took about 15 µs under runsc and 0.9 µs natively.
- The pod's root, the verifier image with the toolchain, gets `--file-access`, whose default is
  `exclusive`. runsc puts no overlay on a read-only root (`runsc/container/container.go`, the
  `Root.Readonly` check), so `--overlay2` does not apply to step pods.
- Every other mount gets `--file-access-mounts`, whose default is `shared`: the gofer mount option
  `cache=remote_revalidating` (`runsc/boot/vfs.go`, `goferMountData`). The library's image volume,
  the run's volume and `/tmp` are such mounts. In that mode the Sentry checks every cached
  component of a path against the node on each lookup (`pkg/sentry/fsimpl/gofer/revalidate.go`,
  `revalidatePath`) and keeps no entry for a name that does not exist (`directory.go`,
  `cacheNegativeLookupLocked`). Each failed probe becomes several system calls on the node.
- File contents are not copied. When the gofer has a host descriptor for a file and page caching
  in the Sentry is not forced, a mapping of the file is a mapping of the node's file
  (`regular_file.go`, `Translate`). Lean's `.olean` pages come from the node's page cache in both
  modes.

## Measurements

On a 2 vCPU Firecracker VM with Linux 6.18 and 8 GiB, with the runsc 20261012.0 release whose
SHA-512 matches `install-gvisor.sh`, systrap, `--network=none --ignore-cgroups` and otherwise the
production flags (`runsc.toml` sets only `systemd-cgroup`). The OCI bundle runs as uid and gid
65534 on the host's root, read-only, with the toolchain at `/opt/lean/v4.33.1`. The library's
compiled files, extracted from the pinned image `qed-env@sha256:55057dd8…`, are a read-only bind
mount at `/opt/env/v4.33.1-fc-9097e2f9`, as the image volume's `subPath` is. The work directory and
`/tmp` are read-write bind mounts. Each run had its own memory and CPU cgroup. Other agents shared
the VM; the tables use runs made while its load average was between 1.1 and 1.8, the median of
three to five runs interleaved with the others.

The VM limits a process to 20,000 open files. With directfs, each mapped file holds two host
descriptors in the Sentry, so a sandbox cannot map the whole `import Mathlib` closure (about
105,000). Two workloads stand in for it:

- **Ring.** A real import, `import Mathlib.Algebra.Ring.Basic`: 1,540 modules, 7,728 files,
  1.46 GiB. `LEAN_PATH` has the toolchain after the library's directories, so each module is found
  by probing the library's mount, as a Mathlib module is in production. The roots are unique across
  these directories, so the same files load.
- **Lookups.** The 363,827 `statx` and `openat` calls of the native `import Mathlib` trace,
  replayed in order by a small static program: `stat` for each `statx`; `open`, `fstat`, a 64-byte
  read and `close` for each `openat`. Nothing is mapped.

| Workload | Native | runsc, production flags | `file-access-mounts=exclusive` |
| --- | --- | --- | --- |
| Ring, wall | 0.59 s | 2.76 s | 2.23 s |
| Ring, CPU | 0.56 s | 3.90 s | 2.96 s |
| Lookups, wall | 0.33 s | 5.60 s | 4.01 s |
| Lookups, CPU | 0.31 s | 9.61 s | 6.16 s |
| An empty file (`prelude`), wall | 0.06 s | 0.60 s | |

Without the sandbox's start, the Ring import takes 2.2 s with the production flags and 1.6 s with
exclusive mounts. The lookups of a whole Mathlib import take 1.6 s less.

The other settings, as times relative to the production flags in the same round: Ring, six
rounds at load averages of 3.9 to 9.5. At that load the absolute times are not comparable, and a
setting that cannot change anything moved by 16 %, so differences of that size are noise.

| Setting | Ring, wall | Ring, CPU | Why |
| --- | --- | --- | --- |
| `file-access-mounts=exclusive` | 0.89 | 0.88 | as above, smaller under load (see Consequences) |
| `overlay2=none` | 0.84 | 0.95 | no effect possible: runsc adds no overlay to a read-only root |
| `directfs=false` | 2.35 | 2.36 | every lookup becomes a message to the gofer process |
| `dcache=8000` | 1.05 | 1.00 | a larger dentry cache does not help while every entry is checked again |
| `dcache=8000` with exclusive mounts | 0.84 | 0.90 | no gain over exclusive mounts alone |

**Memory.** The Sentry's memory file peaked at 77 MiB for the Ring import with every setting, and
the sandbox's cgroup at 160 to 195 MiB with a warm page cache. A run with a cold page cache charged
the 0.9 to 1.3 GiB it read to its cgroup as page cache, the same as the native run.

**The page cache.** Ring with a cold page cache (`echo 3 > /proc/sys/vm/drop_caches`) against a
warm one, two runs each, starting at a load average of 1.4: natively 2.1 to 2.4 s against 0.6 to
0.7 s, under runsc with the production flags 6.1 to 7.5 s against 3.9 to 4.2 s, with exclusive
mounts 4.3 to 5.1 s against 1.7 to 4.0 s. The files read under runsc stay in the node's page cache
after the sandbox ends (checked with `mincore`), and a later sandbox reads none of them from disk.

**Several imports in one sandbox.** Three Ring imports in a row in one sandbox, with the toolchain
first on `LEAN_PATH`, took 2.17, 1.70 and 1.48 s with the production flags, against 0.53 to
0.61 s natively. A later process reuses what the Sentry cached for the root, which is exclusive.
On a shared mount it reuses little: every lookup is checked again, failed lookups are not
remembered, and the file data is in the node's page cache for every process alike. In #163 most
lookups were on the library's mount, so four module processes in one pod took about the same time
each.

## Decision

1. **The QED Lean nodes run runsc with `file-access-mounts = "exclusive"`.** stubbi/cloud's
   `deploy/infrastructure/gvisor/install-gvisor.sh` writes it into `/etc/containerd/runsc.toml` on
   nodes of the `qed-lean` pool only. Every pod that runs under runsc there names `gvisor-qed`: the
   RuntimeClass schedules its pods onto the pool, and the pool's taint keeps other pods off. The
   kernel, Lean and Asm runtime nodes keep the default.
2. **QED sets no `dev.gvisor.*` annotation on its pods.** A per-pod mount hint cannot select this
   mode for QED's volumes:
   - containerd passes a pod's annotations to runsc only when the runtime lists them in
     `pod_annotations`, which stubbi/cloud's containerd template does not;
   - the runsc shim finds a hinted volume under `/var/lib/kubelet/pods/<uid>/volumes/*/<name>`
     (`pkg/shim/v1/utils/volumes.go`), and fails the container when it is not there. The kubelet
     makes no directory for an image volume (its `image` plugin's `SetUp` does nothing; containerd
     mounts the image), and a claim's directory is named after its PersistentVolume;
   - the hint values that mean exclusive (`share: container` or `pod`) also put an overlay backed by
     a file on the mount (`runsc/container/container.go`). On the read-only library volume the
     sandbox then does not start (reproduced: "failed to create whiteout to hide self overlay
     filestore: read-only file system"). On the run's volume the step's writes would stay in the
     overlay, where no `collect` Job finds them.

   `spec::tests::no_pod_carries_a_gvisor_hint` fails if a step or `collect` Job gets one.
3. **What exclusive means, and why it holds for each mount.** In exclusive mode the Sentry assumes
   that nothing outside the sandbox changes the files under a mount while the sandbox runs. It
   caches names, failed lookups and attributes. A write goes to the node's file at once unless the
   Sentry holds the written range in its own cache (`regular_file.go`, `WriteFromBlocks`), which
   happens only for pages it read itself after the file was opened write-only. It writes those back
   when the file or the mount is released. Tested in both modes, with directfs on and off: 50 MB
   written by shell redirection, and a file read and then rewritten through a write-only
   descriptor, were on the node in full while the sandbox still ran. The mode changes no mount,
   permission or path the sandbox can reach, so it does not touch what keeps a step from another
   run's data, from writing the library, or from the node.
   - The library's image volume is immutable and read-only.
   - The run's volume: the worker copies a step's inputs before its Job starts and reads its outputs
     after the Job ends. Steps of one run run one at a time today. When they run at once (ADR 0024,
     #169), a step waits until no other step of the run writes what it reads or writes.
   - `/tmp` is the pod's own `emptyDir`.
   - The admission policy (`qed-verify-sandboxed`) allows no volume the kubelet changes during a
     pod's life: no service account token, ConfigMap or Secret.

## Consequences

- Expected effect: in a quiet period on this VM the lookups of an import got 28 % faster, and the
  whole import, without the sandbox's start, 25 %. The production gain has to be measured from the
  attestations of build and export steps before and after the change, as #171 plans for its own
  measurements.
- Most of the cost stays. An import under gVisor makes about 364,000 traps into the Sentry, and
  exclusive mode removes only the node's system calls behind them. Under CPU contention a trap
  waits for both the application thread and the Sentry to run: in the six rounds at load averages
  of 3.9 to 9.5 the lookup replay took 18 to 40 s with the production flags and 16 to 37 s with
  exclusive mounts, a median gain of 5 %. Contention on a node may be part of the 25 to 30 s seen
  in production.
- Fewer traps would help more. With Mathlib's directory right after the toolchain's on
  `LEAN_PATH`, the native trace has 81,077 `statx` calls (39,084 failed) instead of 311,309, and
  133,595 calls in all instead of 363,827. In the same six rounds its replay took a median of 15 s
  against 29 s with the production flags. Changing the order changes which directory Lean tries
  first. It loads the same files only while no root is in two directories, and ADR 0021 relies on
  the order. That needs its own decision. A sandbox restored from a snapshot taken after the
  import (ADR 0018, decision 2; ADR 0025, decision 4) would skip the import altogether.
- For #171's page cache warm-up: under gVisor a read through the library volume fills the node's
  page cache, and the pages stay after the sandbox ends. A sandbox whose memory limit is smaller
  than what it reads keeps almost nothing: the kernel reclaims the cgroup's own page cache as it
  reads.
  Reading the Ring closure (1,463 MiB) under a 64 MiB limit, the `qed-library-warm` DaemonSet's,
  hit the limit 159,921 times, and the next import still read 507 MiB from disk, about as much as
  with no warm-up (533 MiB). Under a 2 GiB limit the whole closure was resident afterwards, and the
  next import read nothing from disk. The warm-up needs a limit at least the library's size, or a
  container that ends after reading.
- Not verified: the setting in the cluster, its effect on the production steps' times, and the full
  `import Mathlib` closure under runsc (the VM's open-file limit).
