# 0027: Step pods and gVisor's file access for mounts

Status: proposed, 7 Dec 2026. Decisions 2 and 3 take effect with this change: QED sets no gVisor
mount hint, and the measurements and their harness are in `scripts/bench/gvisor-imports`. Decision
1, a runsc setting in stubbi/cloud, is not proposed for rollout until the measurement it names
shows a gain worth rolling a shared component. Follows #163 and ADR 0022. ADR 0032 (#178) acts on
the larger cost this found. Answers #171's (ADR 0025, decision 2) question about runsc settings and
the page cache.

## Context

Every build, export and module kernel step of a library run starts a Lean process that imports the
library's closure. In production on 7 Dec 2026 an import cost about 25 to 30 s under gVisor: a
one-module counted kernel step took 39 s, while the advisory kernels, which read only an export
file, took 11 to 23 s. A pair has about 19 such steps.

**What an import asks of the file system.** `lean` on a file whose only line is `import Mathlib`,
in `v4.33.1-fc-9097e2f9`, traced natively with `strace -f`, counting the calls on the toolchain,
the library and the work directory (`trace.py`):

- 10,498 modules, each with five files (`.olean`, `.olean.server`, `.olean.private`, `.ir.sig`,
  `.ir`): 52,518 `openat` calls and 52,490 fixed-address maps.
- 311,309 `statx` calls, 269,316 of which fail. Lean finds a module by trying each directory of
  `LEAN_PATH` in turn (`SearchPath.findWithExt`, two calls for each directory without the module),
  and it does that twice for each module, once for its `.olean` and once for its IR
  (`Environment.lean:2079,2094`). The toolchain and seven packages come before Mathlib's directory,
  so a Mathlib module costs 32 failed calls.
- 363,827 calls in all, 312,766 of them on a path in the library's image volume.

**How gVisor serves them** (runsc 20261012.0, the release `stubbi/cloud` pins):

- Each call is a trap into the Sentry, on systrap, runsc's default platform, which production
  uses.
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
- A second Lean process in the same sandbox reuses what the Sentry cached for the root. On a shared
  mount it reuses little: every lookup is checked again and failed lookups are not remembered, and
  the file data is in the node's page cache for both processes alike. In #163 most lookups were on
  the library's mount, so four module processes in one pod took about the same time each.

## Measurements

With the harness in `scripts/bench/gvisor-imports`; its README.md has the command for every cell.
A run is one container started with `runsc run --ignore-cgroups --network=none`: uid and gid
65534, the host's root read-only with the toolchain, the library read-only at `/opt/env/<id>`, the
work directory and `/tmp` read-write, on a 2 vCPU Firecracker VM with Linux 6.18 that other agents
shared. CPU time is the run's cgroup's (application, Sentry and gofer). The cells of one table ran
interleaved in rounds; each table gives the load average during its rounds.

The VM limits a process to 20,000 open files, and with directfs each mapped file holds two host
descriptors in the Sentry, so the whole `import Mathlib` closure (about 105,000) cannot be mapped
under runsc here. Two workloads stand in for it: the 363,827 calls of `import Mathlib` replayed
(`replay.c`: `stat`; `open`, `fstat`, a 64-byte read, `close`; nothing mapped), and a real import
that fits, `import Mathlib.Algebra.Ring.Basic` (1,540 modules, 7,728 files, 1.46 GiB).

**Shared against exclusive on the lookups of `import Mathlib`**, today's `LEAN_PATH`, 13 rounds at
load averages of 2.4 to 8.4:

| Runner | Runs | CPU s, min / median / max | Wall s, min / median / max |
| --- | --- | --- | --- |
| native | 5 | 0.36 / 0.59 / 0.77 | 0.38 / 1.07 / 2.06 |
| runsc, production flags | 13 | 9.37 / 18.44 / 21.91 | 5.63 / 20.54 / 46.31 |
| runsc, `file-access-mounts=exclusive` | 13 | 5.35 / 16.97 / 19.53 | 3.33 / 20.86 / 39.34 |

Exclusive over shared in the same round: CPU 0.51 / 0.88 / 1.64, wall 0.38 / 0.87 / 3.27
(min / median / max of 13 rounds).

**Every setting on the Ring import**, with the toolchain after the library on `LEAN_PATH` so that
each module is probed through the library's mount, as a Mathlib module is in production; six
rounds at load averages of 4.0 to 5.6:

| Runner | CPU s, min / median / max | Wall s, min / median / max | CPU over production flags, per round |
| --- | --- | --- | --- |
| native | 0.64 / 0.66 / 0.76 | 0.69 / 1.17 / 1.35 | |
| production flags | 5.38 / 6.37 / 7.12 | 8.64 / 10.64 / 12.96 | |
| `file-access-mounts=exclusive` | 5.28 / 5.53 / 6.55 | 7.58 / 9.13 / 11.73 | 0.74 / 0.94 / 1.05 |
| `overlay2=none` | 5.34 / 5.62 / 6.05 | 7.56 / 8.18 / 11.45 | 0.75 / 0.91 / 1.05 |
| `directfs=false` | 10.23 / 11.61 / 12.71 | 10.83 / 18.94 / 22.10 | 1.73 / 1.78 / 1.93 |
| `dcache=8000` | 5.45 / 6.25 / 8.15 | 7.19 / 10.66 / 11.27 | 0.86 / 0.98 / 1.29 |
| exclusive and `dcache=8000` | 4.37 / 5.22 / 5.92 | 5.29 / 8.27 / 9.60 | 0.66 / 0.81 / 1.07 |
| an empty file (`prelude`), production flags | 0.47 / 0.52 / 0.56 | 0.50 / 0.84 / 0.91 | |
| an empty file, exclusive | 0.45 / 0.52 / 0.57 | 0.53 / 0.70 / 1.01 | |

`overlay2=none` cannot change anything here, since the root has no overlay, and it moved the
median by as much as exclusive mounts did: at this load that is the noise. `directfs=false` makes
every lookup a message to the gofer process and costs 1.8 times the CPU.

A reviewer's rerun with `import Lean.Elab.Command` (978 modules) on separate mounts: the median
CPU of six runs at load 6.7 to 9.4 was 3.77 s shared against 3.44 s exclusive, 9 % less, and over
eight rounds at load 2 to 4 the wall time showed no gain (5.06 s against 5.58 s).

So exclusive mounts took about 6 to 13 % of the CPU time out of the sandbox: 8 % on the lookups by
the medians and 12 % by the median per-round ratio, 13 % and 6 % on the Ring import. The noise
control, `overlay2=none`, moved the Ring import's CPU by 9 to 12 % the same ways. The setting's
gain is not shown to exceed the noise, and no wall-time gain is detectable under load on this VM.

**Memory.** The Sentry's memory file (`shmem` of the run's cgroup) peaked at 77 MiB for the Ring
import with every setting, against 1.46 GiB of module files. The pages come from the node's page
cache.

**The page cache.** A read under gVisor goes to the node's file, so it fills the node's page cache,
and the pages stay after the sandbox ends. The Ring import's page cache filled (`cache` minus
`shmem` of its cgroup, so pages someone else had cached do not count), two runs each, production
flags, load 2.7 to 5.7:

| Before the import | Page cache the import filled |
| --- | --- |
| a cold page cache (`drop_caches`) | 1,208 and 1,208 MiB (native: 1,156 and 489 MiB) |
| `cat` of the closure's files under gVisor, cold, 64 MiB memory limit | 454 and 656 MiB |
| the same under a 2 GiB limit | 0 and 0 MiB |
| the import itself, just before | 0 and 0 MiB |

Under the 64 MiB limit the reading cgroup hit its limit 138,010 and 171,199 times and the read took
124 to 127 s: the kernel reclaimed the cgroup's own page cache as it read. Other processes on the
VM read the same toolchain files, which is why the native cold run filled less the second time.

## Decision

1. **Exclusive file access for QED's mounts, proposed only if it passes one gate.** The setting is
   `file-access-mounts = "exclusive"` in `runsc.toml` on nodes of the `qed-lean` pool only. The
   gate:
   - Where: a Hetzner server of the QED Lean pool's type, outside the cluster, running nothing but
     the harness. A node's open-file limit allows the whole import, so the cells are
     `lean-mathlib`, in the layout ADR 0032 builds (`c-tlast`): #178 removes most of the failed
     lookups that exclusive mode would cache, so the gate measures what is left.
   - Runs: 20 rounds (`bench.py rounds`), each running `lean-mathlib:shared:c-tlast`,
     `lean-mathlib:exclusive:c-tlast` and the control `lean-mathlib:overlay-none:c-tlast` in turn. A
     round in which any run's `load_before` is 1.0 or more is dropped and replaced by another.
   - Metric: the median over rounds of the ratio of sandbox CPU time (`cpu_s`), exclusive over
     shared in the same round. On this VM the load moved between 2.4 and 8.4 within a session,
     while the runs of one round ran within a minute of each other: a per-round ratio compares
     runs under the same conditions.
   - Pass: that median is 0.85 or less, and the control's median ratio over shared is between
     0.95 and 1.05.
     Wall time is reported and not gated.
   - The threshold stays at 15 %: below it the gain does not pay for rolling a shared component.
     After ADR 0032, 7,232 failed lookups remain of 269,316, and on this VM the per-round CPU ratio
     of the lookups in that layout was 0.94 (0.38 to 2.18, 13 rounds). The gate is not expected to
     pass; if it fails, the setting is dropped.
   - Before a pass can lead to a rollout, #169 must keep the rule of decision 3 for parent
     directories.

   Until then the cost of the rollout outweighs the gain measured here:
   - Any edit to `install-gvisor.sh` changes the ConfigMap's hash and rolls the shared
     `gvisor-installer` DaemonSet on every kernels, Lean, Asm runtime and QED Lean node
     (stubbi/cloud `kustomization.yaml`, `daemonset.yaml`).
   - On the QED Lean nodes `write_if_changed` then restarts k3s-agent, although the shim reads
     `runsc.toml` again at every container create (gVisor `pkg/shim/v1/runsc`). Running sandboxes
     keep their mode; containers created later take the new one. A rollback is a revert, which
     restarts k3s-agent once more.
   - The cloud change needs a test that the setting is written for exactly `pool=qed-lean` (by
     equality, not a prefix or a pattern), a test that every other runsc RuntimeClass selects
     another pool, and a row in stubbi/cloud's `docs/guarantees.md`. The RuntimeClasses' node
     selectors keep the `gvisor`, `gvisor-lean` and `gvisor-asm` pods off QED Lean nodes; the taint
     does not. A pod in any namespace that names `gvisor-qed` runs there, in this mode.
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
3. **What exclusive would mean for each mount, and the rule it depends on.** In exclusive mode the
   Sentry assumes that nothing outside the sandbox changes what it reads under a mount while the
   sandbox runs, and caches names, failed lookups and attributes. The mode changes no mount,
   permission or path the sandbox can reach, so it does not touch what keeps a step from another
   run's data, from writing the library, or from the node.
   - The library's image volume is immutable and read-only.
   - A step pod: the worker copies its inputs before its Job starts and reads its outputs after the
     Job ends. Steps of one run run one at a time today. When they run at once (ADR 0024, #169), a
     step waits until no other step of the run writes what it reads or writes.
   - A `collect` pod mounts the whole run volume read-write. With #169, other pods of the run write
     their own paths while it runs, and the kubelet creates `subPath` directories there, so the
     premise does not hold for the volume as a whole. It holds only for what the pod touches, and
     only if two things are true. A `collect` reads and writes its plan's paths, and no live pod
     writes those (#169's claims). It also looks up and creates their parent directories
     (`transfer::parents`, `transfer.rs:317-331`), and #169's claims compare whole paths and their
     subtrees (`places::overlaps`), so two copies onto `exports/challenge.ndjson` and
     `exports/solution.ndjson`, or the kubelet's `subPath` setup for another step, can create
     `exports` at the same time. In exclusive mode a failed lookup stays cached when the Sentry's
     own creation then fails with the node's EEXIST (`doCreateAt`, `gofer/filesystem.go:458-520`):
     the pod no longer finds the directory, and looking again does not help. So the parent
     directories of every path a pod touches must exist before the pod starts. The #169 change this
     needs: the worker creates on the volume every directory a run's pods mount or write under, with
     its parents, before it starts pods that run at once. In shared mode the same race is a latent
     #169 bug: `parents` fails on EEXIST; it should take an existing directory as made and look
     again. `docs/verification.md` states the rule that #169 and later changes must keep.
   - `/tmp` is the pod's own `emptyDir`.
   - The admission policy (`qed-verify-sandboxed`) allows no volume the kubelet changes during a
     pod's life: no service account token, ConfigMap or Secret.

   Writes: the Sentry caches written data only for a file it holds no read-write host descriptor
   for (`ensureSharedHandle`, `gofer.go`). Closing such a file does not write its dirty pages
   (`regular_file.go`, `OnClose`); they are written when the inode is destroyed or the filesystem
   is released (`gofer.go`, `destroy` and `Release`). Two tests on the VM, 50 MB written by shell
   redirection and a file read and then rewritten through a write-only descriptor, found every byte
   on the node while the sandbox still ran, in both modes; neither took that cached path.

## Consequences

- With today's measurements, exclusive mounts save CPU in the sandbox by no more than the noise,
  and no detectable wall time under load. Decision 1 is the gate that would change that.
- Most of the cost is the number of calls. An import under gVisor makes about 364,000 traps into
  the Sentry, and exclusive mode removes only the node's system calls behind them. ADR 0032 (#178)
  cuts the calls of `import Mathlib` to 101,743 by putting the library in one `LEAN_PATH`
  directory. The order of `LEAN_PATH` is a rule of ADR 0005 (decision 3) and
  `docs/verification.md` ("What the kernels load"), which ADR 0032 amends with a proof. A sandbox
  restored from a snapshot taken after the import (ADR 0018, decision 2; ADR 0025, decision 4)
  would skip the import altogether.
- For #171's page cache warm-up: a read through the library's volume under gVisor fills the node's
  page cache, and the pages outlive the sandbox. A reader whose memory limit is smaller than what it
  reads keeps little of it: under 64 MiB the next import still filled 454 to 656 MiB of the 1.46 GiB
  Ring closure, under 2 GiB nothing. A warm-up therefore needs a memory limit of at least what it
  reads, which counts toward the namespace's quota. `qed-library-warm` reads only `library.json`
  today, with a 64 MiB limit (stubbi/cloud `warm.yaml`). The 2 GiB result covers the Ring closure
  only; the whole library is about 5.6 GiB of module files.
- Not verified:
  - the setting in a cluster, and its effect on production steps' times;
  - this harness is one container under `runsc run --ignore-cgroups` with bind mounts; production
    has a pause sandbox with the step as a subcontainer, `systemd-cgroup` with the pod's CPU and
    memory limits, an image volume and Hetzner's CPUs;
  - the whole `import Mathlib` closure mapped under runsc (the VM's open-file limit);
  - write-back with a `collect` Job, as opposed to the two tests on the VM;
  - the k3s-agent restart of decision 1;
  - pulling the library image onto a new node.
