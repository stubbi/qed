# 0055: An interactive tier for small checks

Status: proposed, 19 Dec 2026. Builds on ADR 0018 (warm capacity, decisions 2 and 3), ADR 0023
(module records), ADR 0024 (steps as a graph, "What the trust model keeps"), ADR 0025 (decision 3,
reuse; decision 4, what a warm path must keep), ADR 0026 and ADR 0047 (module replay in one
process), ADR 0038 (terminal status) and ADR 0048 (sealed library replays). Amends ADR 0025
decision 4 (decision 3 here) and what the trusted side reads for a pair in this tier (decision 5).
Touches verdict soundness and the trust boundary (decisions 2 to 7). The owner, GitHub user stubbi,
reviews it, and a second reviewer accepts it. ADR 0053 (proposed, stubbi/qed#320) adopts a stopped
worker's step Jobs. A leased ready sandbox of a stopped worker is not adopted: its lease is
uncertain, so it is deleted (decision 2).

## Context

**The target.** The owner set it on 19 Dec 2026: a proof sent to qedsquare.com, at any time and under
any load, verifies about as fast as Lean itself checks it. Left to Solve's own check of one proof
(the "Compile and audit axioms" step of its GitHub workflow) takes 13 to 61 s, median 18.5 s, on
`ubuntu-latest`, inside a job of 70 to 202 s of which 40 to 88 s restore a cache. QED's live pair
canaries took 173 to 175 s. On 19 Dec a course check on `/learn/lean-4-from-scratch/0.1` waited
2,070 s for a sandbox. The status API showed 7,917 verify jobs queued, the oldest from 15 Dec, and 3
running. Course checks queue at priority 300, behind all registry work
(`crates/qed-core/src/db/learn.rs`). The public log showed 100 private verifications between 07:14
and 10:38, about 29 an hour.

**Where one small check's time goes.** `scripts/bench/small-check` (branch
`bench/small-check-latency`) runs each phase of a check in a container of its own, under Docker's
runc and under the pinned gVisor (`runsc` release-20261012.0, systrap), with `--network none`, 2
CPUs, 10 GB, a read-only root and user 65534. It uses production's images of 19 Dec: the verifier
`ghcr.io/stubbi/qed-verify@sha256:2d769da4…` and the library `ghcr.io/stubbi/qed-env@sha256:ab24a654…`
(`v4.33.1-fc-9097e2f9`, Mathlib `0df444a3`). Runners are GitHub-hosted, 4 vCPU, 16 GB. "Process" is
the command's own wall time; "container" adds the container's start and stop. Medians of 2 (library)
or 3 (core) repetitions.

For a pair in `v4.33.1-fc-9097e2f9` (run 50485237382): the solution `proofs/mo-269103.lean`
(3,811 bytes) of `lefttosolve2/open-math-agents` at `c5b018af`, and its challenge
`OMAStatements.S_mo_269103` from `statements/mo-269103.lean`. Together they import seven Mathlib
modules (`Mathlib.Analysis.Convex.Function`, `Mathlib.Data.Real.Basic`, `Mathlib.Analysis.Convex.Mul`,
`Mathlib.Algebra.Order.BigOperators.Ring.Finset` and three tactics). The first choice,
`proofs/mo-288037.lean`, has no statement file at that commit, so the bench took the smallest proof of
at least 3,000 bytes in a fixed sample of 40 whose statement is there. The rows for all of Mathlib
import `Mathlib` alone: the bench found no `FormalConjectures.Util.ProblemImports` under the image's
`lib/lean`.

| Phase | runc, process | runsc, process | runsc, container |
| --- | ---: | ---: | ---: |
| Sandbox start and stop (`/bin/true`) | 3 ms | 6 ms | 302 ms |
| Import of the seven modules, cold page cache | 8.67 s | 11.19 s | 11.59 s |
| Same, warm page cache | 1.08 s | 2.35 s | 2.65 s |
| `import Mathlib`, all of it, cold page cache (run 50487968609) | 33.7 s | 47.2 s | 47.7 s |
| Same, warm page cache | 3.55 s | 8.84 s | 9.14 s |
| `build:challenge` (import, then the statement) | 1.14 s | 2.44 s | 2.62 s |
| `build:solution` (import, then the proof) | 2.00 s | 3.35 s | 3.52 s |
| Elaboration of the proof alone, library and challenge already imported | 1.11 s | 1.25 s | |
| Elaboration of the statement's source and the proof, library already imported | 1.00 s | 1.16 s | |
| Re-import of library and challenge in a process that has the library | 3.1 to 3.4 s | 5.8 to 8.6 s | |
| `check:modules` | 0.17 s | 0.26 s | 0.42 s |
| Counted `qed-leanchecker`, module replay of the challenge / the solution | 0.93 / 0.79 s | 2.13 / 1.97 s | |
| of which import (same imports, no run module) | 0.77 s | 1.93 s | |
| Counted `qed-lean4lean`, module replay of the challenge / the solution | 0.90 / 0.77 s | 2.07 / 1.94 s | |
| of which import | 0.71 s | 1.88 s | |
| `export:solution`, closure (34.3 MB, 651,892 lines) | 2.69 s | 4.71 s | 5.05 s |
| of which import | 1.19 s | 2.66 s | |
| Analysis (`qed-verify inspect` of that export) | 0.51 s | 0.56 s | |
| Advisory `leanchecker` 4.36 on the closure | 3.83 s | 4.31 s | |

Lean's own work on this pair is the elaboration of the proof, 1.1 s natively and 1.25 s under gVisor,
and each counted kernel's check of the run's declarations, 0.02 to 0.2 s. Everything else is import.
A pair imports the same library in six to eight steps today, about 2 s each under gVisor with a warm page cache
and 11 s with a cold one. A second import in a process that already has the library costs a full
import or more.

For v4.36.0-core, a course file (task 1 of lesson `P.5` of `lean-4-from-scratch`) and a trivial
theorem (runs 50480433815 and 50481606474):

| Phase | runc, process | runsc, process | runsc, container |
| --- | ---: | ---: | ---: |
| Sandbox start and stop (`/bin/true`) | 1 ms | 5 ms | 136 ms |
| `lean --version` (process start) | 28 ms | 78 ms | 200 ms |
| `import Init` (an empty file) | 170 ms | 395 ms | 535 ms |
| `lean -o`, course file | 191 ms | 424 ms | 572 ms |
| Elaboration alone, in a process with `Init` imported | 40 ms | 50 ms | |
| Same, trivial theorem | 15 ms | 20 ms | |
| Re-import of `Init` and the run's module in that process | 440 ms (fresh: 418) | 733 ms (fresh: 712) | |
| `qed-verify run`, all 11 steps in one container | 906 ms | 1,782 ms | 1,924 ms |
| of which `build:project` | 232 ms | 593 ms | |
| of which `export:project` (closure of `Init`) | 323 ms | 660 ms | |
| of which the six counted kernels, each | 6 to 48 ms | 11 to 59 ms | |
| of which `analyze` and `seal` | under 1 ms | under 1 ms | |

The whole check, every step and every counted kernel, is under 2 s of work under gVisor in one
container. Elaboration of the file itself is 50 ms.

**What a check pays around that work today.** A source run is 12 Jobs: 8 steps and 4 copies
(`crates/qed-worker/src/kube`). From code and ADRs, for one check on an idle cluster:

| Item | Today | Source |
| --- | --- | --- |
| Queue | behind every registry job of lower priority value; 2,070 s on 19 Dec | `learn.rs`, status API |
| Claim | poll every 2 s when idle, 5 s after an error; room read every 10 s | `crates/qed-worker/src/app.rs` |
| No room | retry after 30 s, doubling to 300 s | `crates/qed-core/src/db/jobs.rs` |
| Pod start, per Job | 4 to 7 s; Pod start to container start median 7 s, max 121 s; scheduling max 181 s | ADR 0024, ADR 0041 |
| Copy Job, per copy | median 10.2 s for 79 bytes; 14 to 41 s elsewhere | ADR 0044, ADR 0037 |
| Memory admission of a counted kernel | median 19.6 s, max 288.9 s | ADR 0041 |
| Terminal status | 250 ms polls for 2 s, then 2 s | ADR 0038, `terminal_poll.rs` |
| Learner page | polls after 1.2 s, ×1.3, up to 5 s | `web/static/learn.js` |

The chain is build, export, analyze, then six kernels. With pods and copies at their medians, a check
spends about 85 to 110 s outside its 2 s of work, before any queue.

**Checkpoint and restore.** The bench checkpointed a runsc sandbox whose Lean process had imported its
environment and waited for a signal, then restored it, once and several at a time (runs
50480433815, 50481606474, 50485237382, 50487968609):

| Process under runsc | Host memory | Image | Checkpoint | Restore | Restore, several at once (each) | Host memory per restored sandbox |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| core: waiting, `Init` imported | 82 MB | 35 MB | 0.22 s | 0.16 s | 0.33 s (4) | 121 MB; 86 MB proportional (4) |
| core: the bench's elaboration process, `Init` imported | 511 MB | 497 MB | 1.04 s | 0.67 s | 1.53 s (4) | 650 MB; 611 MB proportional (4) |
| library: waiting, the pair's seven modules imported | 132 MB | 148 MB | 1.17 s | 0.67 s | 0.78 s (2) | 313 MB; 289 MB proportional (2) |
| library: the bench's elaboration process, `Lean` and the seven modules imported | 2.16 GB | 2.27 GB | 1.70 s | 1.24 s | 1.79 s (2) | 2.46 GB; 2.44 GB proportional (2) |
| library: waiting, all of `Mathlib` imported | 312 MB | 452 MB | 5.36 s | 2.57 s | 2.95 s (2) | 900 MB; 876 MB proportional (2) |

A waiting `lean` process maps the library's `.olean` files from the host. Their pages stay in the
host's page cache, shared by every sandbox on the node, and the checkpoint does not copy them. The
bench's elaboration process, a script run by Lean's interpreter, holds its environment in anonymous
memory. Its image is that memory, and restored copies of it share nothing.

So restore time grows with a process's anonymous memory, and restores share only what the host's
page cache already shares: four restores of the 497 MB image took 2.1 GB of the host's available
memory. The first elaboration after a restore is slower than before the checkpoint (105 ms against
75 ms for the course file, 1.69 s against 0.12 s for a process that had imported `Lean`), since
pages come back as they are touched. For the library, restoring a waiting process is 3.5 times
faster than importing with a warm page cache and 17 times faster than with a cold one: 0.67 s
against 2.35 s and 11.19 s for the pair's imports, 2.57 s against 8.84 s and 47.2 s for all of
Mathlib. Kubernetes has no restore path for a pod under k3s's containerd and the runsc shim today.

**Repeats.** A course draft is keyed by its revision digest under the course identity
(`native::enqueue`). "The same file sent again, by anyone, shares its verification"
(`learn.rs`): a repeat is the submit transaction and a read of the settled verification, with no Lean
run, well under a second. Other native drafts are shared only within one owner and project. ADR 0025
decision 3's reuse by resolved key is not built, so a pair sent twice runs twice.

**What earlier decisions left open.** ADR 0018 (decision 2) allows "a prepared sandbox adapter" with
"idle, submission-free instances" or "a snapshot made after loading trusted libraries". It forbids
reusing "a long-lived Lean REPL across untrusted submissions". ADR 0024 set pre-started pods aside
because a pod's mounts are fixed when it is made. ADR 0025 (decision 4) lists the rules every warm
path keeps and leaves restore open, because "every step except the first challenge build also
imports the run's own modules". The bench answers that question: a second import in a warm process
costs what a fresh import costs (table above). A warm step gains only where its own work does not
import again. Two steps qualify: elaboration on top of the library, and a counted kernel that adds
the run's declarations to an environment that already holds the library.

## Decision

### 1. An interactive lane

Checks that fit the tier go to a lane of their own. A check fits when:

- its environment and import set have a ready pool (decision 2);
- its source is at most 256 KiB, it has at most one module of its own besides an admitted challenge,
  and it uses no package outside the environment;
- the account is within its interactive allowance (a token bucket per account, and at most 4 checks
  in flight per account).

A check that does not fit, or that reaches a tier limit (30 s of CPU in any step, an output over 64
MiB), runs on the existing path from its first step. No partial result crosses between the two.

The lane has its own capacity, its own claim and its own room. Registry work cannot take its
sandboxes, and it does not wait behind registry work. A new interactive job wakes the claim at once
through Postgres `LISTEN`/`NOTIFY`; the 2 s poll stays as a fallback. The result reaches the learner
page and API callers as server-sent events. The poll remains for clients without them.

### 2. Ready sandboxes, one per step, each used once

A pool has the identity of ADR 0018 (decision 3): verifier image digest, environment descriptor and
image digests, kernel profile, runtime class, resource class and step role. A pool of warm build
sandboxes adds its exact library import set, and for a pair the challenge's module record (decision
4).

A ready sandbox is a pod of its own under `gvisor-qed`. It is made from QED's pinned images. It has no
volume, no secret and no service account token. NetworkPolicy denies all its traffic. Its entrypoint is
trusted: `qed-verify slot --role <role>`, which loads the trusted state of decision 4 and then blocks
on its standard input. Ready sandboxes count against the `qed-verify` quota, ready or busy (ADR 0018,
decision 4).

A lease binds a ready sandbox to one step of one attempt, with a generation of its own, in the
allocator of ADR 0018 (decision 3). The worker records a step's result only in the transaction that
still holds the job (`jobs::lock_running`) and checks the lease there. The command runs once. Then the
process exits, the container ends (`restartPolicy: Never`), and the worker deletes the pod and makes a
new one. A sandbox whose command may have started is never leased again. One with an uncertain lease,
such as a lease of a worker that stopped, is deleted. Counted kernels keep a pod each, never shared with another kernel or with the build (ADR
0024).

### 3. Inputs and outputs travel as byte streams through the API server

The container has `stdin: true` and `stdinOnce: true`. The worker attaches to it through the API
server (`pods/attach`). It writes one framed request: the step's plan and its input files, each with
its SHA-256. It reads framed outputs from standard output of the same stream; standard error is the
step's log. The worker hashes every output itself, bounds its size, and keeps it only while the lease
holds. A malformed frame or an oversized output faults the step, and the check runs again on the
existing path.

This amends ADR 0025 decision 4, which says files move "in a sandbox of their own under gVisor, as
`collect` Jobs do, never through a process on the node". The reasons for that rule still hold here.
No credential or pre-signed URL enters the command's sandbox. Nothing in that sandbox moves files.
Nothing on the node opens a path the step made, since a byte stream has no paths or links. The bytes
cross kubelet and containerd as an opaque stream, as the step's log does today. The owner decides
whether that is acceptable. If it is not, the alternative that keeps the rule's wording is a volume
per slot with a ready collector pod per slot (Alternatives).

The exit code comes from the container's status in the API server, as `outcome_of` reads it today,
through a watch. Kubelet notices a container's exit at its next relist, once a second, unless
`EventedPLEG` is on. The qed-lean pool turns it on (k3s with its containerd, through `stubbi/cloud`),
after a measurement on one Lean node shows the exit-to-watch time.

### 4. Warm state is trusted state, loaded before the lease

A ready sandbox may hold, before its lease:

- QED's pinned binaries;
- the admitted library delivery (ADR 0031), imported into the slot's Lean process;
- for a build sandbox of a pair, the challenge's module record (ADR 0023), imported with the
  library, when the pool is made for that challenge.

It holds no run data and no credential. A challenge's module record is built once by QED from the
statement's source and shared by every account's runs of that source (ADR 0023, ADR 0046), so a pool
per hot challenge adds no data that a run of another account could not already read.

The slot's process imports at pod start, before any lease, and maps the library's `.olean` files
from the image so that their pages are shared through the node's page cache. It does not restore a
snapshot in this decision. At lease time a restore is no faster than an import already done. Restore
does refill a library sandbox 3.5 times faster than an import, and a waiting library process's image
is 148 MB for the pair's imports and 452 MB for all of Mathlib. That makes it the way to refill pools and to keep images per challenge (Left open), after a
restore path for runsc pods is qualified under ADR 0018.

A warm build sandbox serves a check only when the check's library imports equal the sandbox's import
set exactly. Then the source elaborates in the environment that `importModules` of its own header
would give. Any other check takes another pool or the existing path.

### 5. The steps of a small check in the tier

For a source in v4.36.0-core (a course file):

1. `build`: a warm build sandbox with `Init` imported receives the source, elaborates it, and writes
   the compiled module and the build's messages to its output.
2. `export`: an export sandbox receives the compiled module and runs `qed-export` as today. A warm
   exporter (with `Init` imported, adding the module's constants as data) is a later change, compared
   with today's exporter byte for byte on the attack corpus before it is used.
3. The six counted kernels: six kernel sandboxes, each in its own pod, receive the export at once and
   check it as today (`--from-export`).
4. `analyze` and `seal` run in the worker, as today.

For a pair in a library environment (`v4.33-module-replay+v4.36-advisory`):

1. `build:challenge` is the module record (ADR 0023): no step. A challenge without a record builds
   first, in a build sandbox that imports its library on demand (2.44 s measured).
2. `build:solution`: a warm build sandbox for the environment, the import set and the challenge
   receives the solution and elaborates it. Without such a pool, a ready build sandbox imports library
   and challenge on demand (2.4 s), then elaborates.
3. `check:modules`, then each counted kernel in a sandbox of its own. A counted kernel's sandbox has the
   library imported. It receives the challenge's and the solution's compiled modules and adds their
   declarations through its own kernel to that environment. This is module replay as ADR 0026 does it
   (`finalizeImport` of the same closure, then the run's modules in order). Only the run's
   declarations are checked. The slot mode of `qed-leanchecker` and `qed-lean4lean` is new code, and
   `deploy/lean/replay/same-verdicts.sh` gains it before it is used.
4. `export` for analysis, beside the kernels: the challenge's and the solution's own declarations,
   read from their compiled modules without an import, with each library constant they refer to
   named under the library image whose sealed replay covers it (ADR 0048). The library's axioms per
   constant are computed once per image and kept with its replay. The trusted analysis resolves the
   names against them instead of reading the closure (34 MB for the measured pair, 70 to 83 MB in ADR
   0024). This changes what the trusted side reads, so it needs the second reviewer named above.
5. The advisory kernels (the v4.36 export kernels and `lake comparator`) do not count. They run after
   the counted verdict. The tier answers when the counted kernels and the analysis are done, with
   `sealed: false`. The attestation is sealed when the advisory results arrive or their time limit
   passes, as today's attestation records them.

### 6. Counted kernels stay independent

No step of the tier merges two steps across a trust boundary, skips an export that the profile uses,
or puts a preliminary check in place of a counted verdict (ADR 0018, decision 2). The build, which runs
submitted code, never shares a sandbox with a kernel. The verdict rule does not change: every counted
kernel of the profile accepts, and the analysis passes.

### 7. A cache for identical inputs

The key is the environment, the kernel profile, the verifier image digest and the input's digest: the
revision for a source, the challenge's and the solution's digests for a pair. A hit gives the caller a
record of their own that points to the existing attestation. It costs one indexed read. Acceptances and
rejections are cached; faults are not. A hit tells the caller nothing about who sent the input
before. The course reference file, checked once per lesson, is the first hit of every later learner.

### 8. Capacity

CPU per check under runsc, measured (user and system time), for the work and for refilling the
sandboxes the check used:

| Check | Counted path | Advisory | Sandboxes |
| --- | ---: | ---: | ---: |
| Course file, v4.36.0-core | build 0.57 s, export 0.62 s, six kernels 0.20 s, six kernel starts about 0.5 s: 1.9 s | none | 8 |
| Measured pair, library | build 3.4 s, two kernels 2 × 2.1 s, module check 0.26 s, delta export about 0.1 s: 8 s | closure export 4.9 s and five export kernels at the measured 4.2 s each: about 26 s, comparator not measured | 5, and 6 advisory |

A pair whose challenge imports all of Mathlib costs about 8.6 s of CPU per library import instead
of 2.2 s, about 27 s on its counted path. Pod creation and deletion cost CPU in kubelet, containerd
and the API server. It is not measured;
the model takes 0.3 s per pod until Work step 3 measures it. Refilling a library sandbox is mostly its
import, so a warm pool moves that CPU off the critical path without removing it.

The pool's ceiling is the qed-lean pool's CPU divided by CPU per check. At its authorised maximum of 16
cpx52 nodes (192 vCPU, about 180 allocatable):

| Check | CPU per check | Ceiling, 16 nodes | Ceiling, today's `requests.cpu: 24` |
| --- | ---: | ---: | ---: |
| Course file | 4.3 s | 42 per second, 150,000 an hour | 5.6 per second |
| Pair, counted path and analysis | 10 s | 18 per second, 65,000 an hour | 2.4 per second |
| Pair, with advisory kernels | 38 s | 4.7 per second, 17,000 an hour | 0.6 per second |

Today QED finishes about 25 to 30 verify jobs an hour. Three other limits come first:

- **The pod quota.** `qed-verify` allows 50 pods. A check uses 8 to 11, each for its refill time
  (4 to 7 s per pod, ADR 0024) plus its work, so 50 pods carry about one course check a second, or
  half a pair. The quota grows with the pools, in `stubbi/cloud`.
- **Memory requests.** Each step requests `QED_STEP_MEMORY` (10 GiB) today, which fits two pods on a
  node. A ready sandbox requests its measured need instead: a waiting library process takes 0.13 GB
  of host memory (0.31 GB with all of Mathlib) beside the library's pages in the page cache, and an export kernel needs about
  512 MiB, the measured need an advisory export kernel requests today (`docs/verification.md`). A
  busy library build may grow to the 2.5 GB its process maps (7.9 GB with all of Mathlib), most of it
  the shared pages.
- **Pod churn.** A course check makes 8 pods and a pair 11. The rate at which kubelet, k3s and the
  scheduler make and delete pods on 16 nodes is not measured. At 5 a second per node, 80 a second
  caps course checks at 10 a second and pairs at 7.

Pool sizes follow demand: ready sandboxes per role at least the arrival rate times the refill time,
plus a margin, within the quota. Above the ceiling, checks queue.

### 9. Targets

Measured from the request's arrival at the API to the result on its event stream, for a check that
fits the tier and finds a ready sandbox:

Course file, v4.36.0-core:

| Phase | Basis | p50 | p95 |
| --- | --- | ---: | ---: |
| API to lease | `NOTIFY`, allocator | 10 ms | 50 ms |
| Source into the build sandbox | attach, write | 20 ms | 60 ms |
| Elaboration | 50 ms measured | 60 ms | 150 ms |
| Export, today's exporter | 660 ms measured | 700 ms | 1.0 s |
| Six counted kernels at once | slowest 59 ms measured | 100 ms | 250 ms |
| Three exits seen by the worker | with `EventedPLEG` | 150 ms | 600 ms |
| Analysis, seal, event | under 1 ms measured | 20 ms | 60 ms |
| **Total** | | **1.1 s** | **2.2 s** |

With a warm exporter the total is 0.45 s at p50 and 1.3 s at p95.

The measured pair, its challenge in a warm pool:

| Phase | Basis | p50 | p95 |
| --- | --- | ---: | ---: |
| API to lease, solution into the build sandbox | as above | 30 ms | 110 ms |
| Elaboration | 1.25 s measured | 1.3 s | 2.5 s |
| Module check | 0.26 s measured | 0.3 s | 0.5 s |
| Two counted kernels at once, slot mode | 0.04 to 0.2 s measured beyond import | 0.3 s | 0.6 s |
| Delta export and analysis, beside the kernels | not measured | 0.2 s | 0.4 s |
| Three exits seen by the worker | with `EventedPLEG` | 150 ms | 600 ms |
| **Total** | | **2.1 s** | **4 s** |

A challenge outside the pools adds its import, 2.4 s at p50, or 8.8 s if it imports all of Mathlib. Without slot modes and the delta export
(pre-started pods running today's commands), the pair takes about 9 s: build 3.35 s, then the closure
export 4.7 s and analysis 0.56 s beside the module check and the kernels. A repeat answered from the
cache (decision 7) takes 10 ms at p50 and 50 ms at p95 of server time.

A miss (no ready sandbox in the pool) waits for one. The tier reports the miss rate per pool, and the
reserved minimum follows it (ADR 0018, "Measurements and qualification").

## The floor

Under the trust rules a check cannot finish faster than the sum of these, measured under gVisor:

- Lean's elaboration of the submission, in a sandbox of its own: 50 ms for the course file, 1.25 s
  for the pair (1.1 s natively).
- For a pair whose challenge is in no warm pool, the import of library and challenge into that
  process, since Lean adds no module to an environment it has imported: 2.4 s with a warm page cache,
  8.8 s for a challenge that imports all of Mathlib.
- For a library pair, the module check of the build's output in another sandbox: 0.26 s.
- The slowest counted kernel's check of what the run declares, each kernel in a sandbox of its own,
  all at once: 59 ms for the course file (the closure of `Init`, from its export), 0.04 to 0.2 s for
  the pair on a library already imported.
- For v4.36.0-core, an export in a sandbox other than the build's, since the build runs submitted
  code: 660 ms with today's exporter, most of it importing `Init`.
- One hand-off per stage: three stages, tens of milliseconds each with `EventedPLEG`, up to a second
  each without it.

That is about 0.9 s for the course file with today's exporter and 0.3 s with a warm one, and about
1.9 s for the pair with its challenge warm and 4.3 s without. Lean itself, natively and outside any
sandbox, takes 0.19 s for `lean -o` of the course file and 2.0 s for the solution (1.1 s of it
import).

Under load the floor holds only while every step finds a ready sandbox. Each check uses its
sandboxes up, and making new ones costs CPU, so past the ceilings of decision 8 checks queue. No
design under these rules avoids that.

## Qualification

ADR 0018's qualification applies: start time and memory on a Lean node, the attack corpus through the
tier, verdicts equal to the existing path's on the same inputs, and the sandbox baseline in the
attestation. In addition:

- the attach channel: a frame longer than announced, a truncated frame, output after the end frame, a
  closed stream before the end frame, and stdin data after the request;
- a lease taken by a later attempt while the first still runs;
- `EventedPLEG` off and on, with the exit-to-watch time per pod;
- the slot mode of both counted kernels against `same-verdicts.sh`, and the delta export against the
  closure export on the attack corpus.

## Alternatives considered

- **Checkpoint and restore at lease time.** Measured above: no faster than a process that has already
  imported, and slower on first use. Restores share only the mapped library pages. It is kept for
  refills (decision 4).
- **A zygote per account and role.** One gVisor pod imports the library once and forks a child per
  check, each child in a nested sandbox of its own used once, as ADR 0046 runs a batch pod's members.
  Children share the library's pages copy-on-write, so memory per check would be the child's own
  writes, and a new child costs a fork. ADR 0046 accepted nested sandboxes only for one account's
  private items, and the exit code would come from a supervisor in the same gVisor sandbox. It makes
  no pod per check, so it is the next step if pod churn or the pod quota limits the tier (decision
  8), with its own ADR.
- **A volume and a ready collector pod per slot.** It keeps ADR 0025's wording for transfers. Each slot
  then needs a volume attached in advance (Hetzner volumes take seconds to attach) and a second ready
  pod that polls the staging bucket for its plan.
- **All steps of a small check in one sandbox.** The bench shows it would take under 2 s for a course
  file. It puts the build, which runs submitted code, beside the kernels. ADR 0024 and ADR 0018 rule it
  out.
- **A long-lived Lean server for all submissions.** ADR 0018 rules it out.

## Left open

- Pools for import sets other than the library's most common one, and for challenges outside the hot
  set: a check with a cold import set takes the existing path.
- A warm exporter for v4.36.0-core (decision 5, step 2).
- Restore as a refill mechanism and for images per challenge (148 MB each for the measured pair's
  imports), after a restore path for runsc pods and a measurement on a Lean node.
- Whether the interactive allowance is paid.

## Work

Each step is one pull request:

1. The interactive lane: its own claim woken by `NOTIFY`, its room, course checks moved to it, and
   server-sent events for the learner page (decision 1). This alone removes the queue.
2. The cache for identical inputs (decision 7).
3. Measure on one Lean node: ready pod start, attach round trip, exit-to-watch with and without
   `EventedPLEG`, memory of a ready sandbox per role, pods created per second.
4. `qed-verify slot`, the allocator and the attach channel, for v4.36.0-core, behind a setting that is
   off (decisions 2 and 3). Qualification above.
5. Slot modes of the counted kernels and the delta export for library pairs (decision 5), with the
   second reviewer.
6. Pools per hot challenge (decision 4) and the advisory kernels after the verdict (decision 5).
