# 0055: An interactive tier for small checks

Status: accepted, 19 Dec 2026, by the owner (stubbi), at e659f596 while review round 3 ran. The
round 3 findings are fixed here. Builds on ADR 0018 (warm capacity, decisions 2 and 3), ADR 0023
(module records), ADR 0024 (steps as a graph, "What the trust model keeps"), ADR 0025 (decision 3,
reuse, which binds decision 7 here; decision 4, what a warm path must keep), ADR 0026 and ADR 0047
(module replay in one process), ADR 0038 (terminal status), ADR 0048 (sealed library replays), ADR
0052 (re-checks) and stubbi/qed#319 (checks a person waits for before batch work). Amends ADR 0025
decision 4 (decision 3 here), ADR 0003 decision 5 (decision 5, step 5) and what the trusted side
reads for a pair in this tier (decision 5, step 4). Touches verdict soundness and the trust boundary
(decisions 2 to 7): the second reviewer reviews the pull requests of Work 2 and 5. ADR 0053
(proposed, stubbi/qed#320) adopts a stopped worker's step Jobs. A leased ready sandbox of a stopped
worker is not adopted: its lease is uncertain, so it is deleted (decision 2). The tier needs ADR
0053's adoption to cover a run that has answered and is not sealed (decision 5, step 5).

The owner's answers to the first draft's questions were relayed on 19 Dec 2026. They are recorded
here as review rounds 1 and 2 amended them:

- The attach stream is allowed. `pods/attach` amends ADR 0025 decision 4 (decision 3).
- The delta export goes ahead, with the second reviewer (decision 5, step 4).
- A pair is answered before its advisory kernels, while the run is unsealed (`sealed: false`),
  through a counted result of its own (decision 5, step 5).

Three parts go beyond what the owner approved and stay open. Two are resolved here and marked "owner
to confirm": output frames encrypted to a per-lease key (decision 3), and `EventedPLEG` turned on
only through its own pull request (decision 3). The third is marked "owner decides the reserved
room": how much room the lane keeps for itself (decision 1), which is 0 until then.

Amended on 19 Dec 2026 by the owner's decisions for Work 4 (stubbi/qed#353):

- QED verifies and does not compile. Slots for the kernel roles come first; build slots for
  course files and source builds come later.
- Work 3, the measurement on one Lean node, is skipped. The owner: "skip the measurement for which
  you'd need the ssh key. go ahead bring it live to prod and verify from there e2e". Slots are
  qualified in production behind their settings, on a canary share of runs
  (`QED_SLOT_SHARE`), and their metrics take Work 3's place: ready slots per pool, refill time,
  attach round trip, exit to watch and lease outcomes (operations.md, "Metrics"). CI runs a slot
  pod's round trip under the pinned runsc on every pull request.
- `EventedPLEG` stays off. The exit-to-watch metric shows what it would save.
- ADR 0056 is accepted: its counted kernels run in these slots under gVisor (`runsc`), with 30 s of
  kernel CPU per check (`QED_SLOT_CPU_SECS`) and an in-flight cap per account, 4 by default.
- Output frames are sealed under a per-lease key (decision 3), as built in Work 4.

Amended on 25 Dec 2026. The owner asked for warm pods and sub-second checks for everyone. A
standalone account check runs only in a warm pair and has no other path (ADR 0056), so with
`QED_FC_ACCESS=accounts-init-v1` the worker keeps two ready slots of each counted kernel from its
start. This is standing ready room, which decision 1 leaves at 0 by default: it stays 0 for every
other pool. The cost is 2 CPU and 4Gi requested while the worker runs. The proposed mode
`accounts-library-v1` (ADR 0056) keeps a second pair, for Mathlib: 2 CPU and 4Gi more
requested, with a higher limit (`QED_SLOT_LIBRARY_MEMORY`).

## Context

**The target.** The owner set it on 19 Dec 2026: a proof sent to qedsquare.com, at any time and under
any load, verifies about as fast as Lean itself checks it. Left to Solve's own check of one proof
(the "Compile and audit axioms" step of its GitHub workflow) takes 13 to 61 s, median 18.5 s, on
`ubuntu-latest`, inside a job of 70 to 202 s of which 40 to 88 s restore a cache. QED's live pair
canaries took 173 to 175 s. On 19 Dec a course check on `/learn/lean-4-from-scratch/0.1` waited
2,070 s for a sandbox. The status API showed 7,917 verify jobs queued, the oldest from 15 Dec, and 3
running. Course checks then queued at priority 300, behind all registry work. The public log showed
100 private verifications between 07:14 and 10:38, about 29 an hour. stubbi/qed#319 (46c343c6,
merged 13:35 UTC) changed the queue. Checks a person waits for (course checks, workspace drafts, the
API and MCP) now queue at -100 (`jobs::INTERACTIVE_PRIORITY`), each sender's first jobs within a
share (three for an owner, two for a learner) and later ones in an overflow band at -50, all ahead
of batch work. Both claim paths take them first and borrow the idle S slot. Batch work keeps a turn:
when no batch verify job runs and the run that ended last was interactive, batch work goes first for
that claim. No slot is kept idle for checks. A check now waits for at most one batch run, about 7
minutes, and then pays the overhead below.

**Where one small check's time goes.** `scripts/bench/small-check` (branch
`bench/small-check-latency`) runs each phase of a check in a container of its own, under Docker's
runc and under the pinned gVisor (`runsc` release-20261012.0, systrap), with `--network none`, 2
CPUs, 10 GB, a read-only root and user 65534. It uses production's images of 19 Dec: the verifier
`ghcr.io/stubbi/qed-verify@sha256:2d769da4…` and the library
`ghcr.io/stubbi/qed-env@sha256:ab24a654…` (`v4.33.1-fc-9097e2f9`, Mathlib `0df444a3`). Runners are
GitHub-hosted, 4 vCPU, 16 GB. "Process" is the command's own wall time; "container" adds the
container's start and stop. Medians of 2 (library) or 3 (core) repetitions.

For a pair in `v4.33.1-fc-9097e2f9` (run 50485237382): the solution `proofs/mo-269103.lean` (3,811
bytes) of `lefttosolve2/open-math-agents` at `c5b018af`, and its challenge
`OMAStatements.S_mo_269103` from `statements/mo-269103.lean`. Together they import seven Mathlib
modules (`Mathlib.Analysis.Convex.Function`, `Mathlib.Data.Real.Basic`,
`Mathlib.Analysis.Convex.Mul`, `Mathlib.Algebra.Order.BigOperators.Ring.Finset` and three tactics).
The first choice, `proofs/mo-288037.lean`, has no statement file at that commit, so the bench took
the smallest proof of at least 3,000 bytes in a fixed sample of 40 whose statement is there. The
rows for all of Mathlib import `Mathlib` alone: the bench found no
`FormalConjectures.Util.ProblemImports` under the image's `lib/lean`.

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
A pair imports the same library in six to eight steps today, about 2 s each under gVisor with a
warm page cache and 11 s with a cold one. A second import in a process that already has the library
costs a full import or more.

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
| Queue | before #319, behind every registry job, 2,070 s on 19 Dec; since #319, at most one batch run, about 7 min | #319, status API |
| Claim | poll every 2 s when idle, 5 s after an error; room read every 10 s | `crates/qed-worker/src/app.rs` |
| No room | retry after 30 s, doubling to 300 s | `crates/qed-core/src/db/jobs.rs` |
| Pod start, per Job | 4 to 7 s; Pod start to container start median 7 s, max 121 s; scheduling max 181 s | ADR 0024, ADR 0041 |
| Copy Job, per copy | median 10.2 s for 79 bytes; 14 to 41 s elsewhere | ADR 0044, ADR 0037 |
| Memory admission of a counted kernel | median 19.6 s, max 288.9 s | ADR 0041 |
| Terminal status | 250 ms polls for 2 s, then 2 s | ADR 0038, `terminal_poll.rs` |
| Learner page | polls after 1.2 s, ×1.3, up to 5 s | `web/static/learn.js` |

The chain is build, export, analyze, then six kernels. With pods and copies at their medians, a check
spends about 85 to 110 s outside its 2 s of work, before any queue.

**Checkpoint and restore.** The bench checkpointed a runsc sandbox whose Lean process had imported
its environment and waited for a signal, then restored it, once and several at a time (runs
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

A check that does not fit, or that reaches a tier limit (30 s of CPU in any step, an output over its
role's cap in decision 3) or faults in the tier, runs on the existing path from its first step. No
partial result crosses between the two. A check that falls back counts against the account's
interactive allowance, its run on the existing path included.

The lane borrows room as #319's claim borrows slots. Its claim takes interactive jobs (priority
below zero) before batch work, wakes at once through Postgres `LISTEN`/`NOTIFY`, and keeps the 2 s
poll as a fallback. Ready sandboxes are made from room that batch work leaves idle, and a batch
claim that needs the room deletes ready sandboxes outside the reserved room. Batch work keeps #319's
turn. The result reaches the learner page and API callers as server-sent events. The poll remains
for clients without them.

Reserved room is a setting, 0 by default: the number of course checks whose ready sandboxes stay
even when batch work waits. The owner decides the reserved room. Its cost at today's quota (decision
8) is an estimate until the lane's pull request measures it. All 50 pods are spoken for, 18 for
three batch runs of six and 32 for image holders, so one check's 8 sandboxes take 8 of the 18 pods
the batch runs share, more than one run's six. In memory, with per-role requests, one check's 8
sandboxes take about 4 GB (estimate: 0.5 GB each) against 10Gi for one batch step and 20Gi for a
batch run. The quota changes of decision 8 lower both costs. With reserved room 0, the targets of
decision 9 hold only while batch work leaves room.

### 2. Ready sandboxes, one per step, each used once

A pool has the identity of ADR 0018 (decision 3): verifier image digest, environment descriptor and
image digests, kernel profile, runtime class, resource class and step role. A pool whose sandboxes
import before the lease adds the exact set of modules they import:

- a warm build sandbox: the exact imports of the source's header, which for a pair include the
  challenge's module, from the challenge's image (decision 4);
- a counted kernel sandbox for a pair: the exact import closure of the solution, which is every
  library module it reaches and the challenge's module from its record (decision 5, step 3).

A check uses such a pool only when its own modules give that set exactly. Any other check takes a
ready sandbox that imports after the lease, or the existing path. No sandbox replays a module in an
environment that holds more than that module's own closure. A union of the run modules' closures is
the design ADR 0026 rejected: it accepts `QedO1 QedU3`, refuses `QedU2 QedL1`, and judges #176's
`QedModules.toReplay` against imports the module does not have.

A ready sandbox is a bare pod under `gvisor-qed`. It is made from QED's pinned images. It mounts no
volume except image volumes of admitted `qed-env` images, as steps do today, and has no secret and
no service account token. NetworkPolicy denies all its traffic. Its entrypoint is trusted:
`qed-verify slot --role <role>`, which loads the trusted state of decision 4 and then blocks on its
standard input. Ready sandboxes count against the `qed-verify` quota's pods, CPU and memory, ready
or busy (ADR 0018, decision 4). They are not Jobs, so `count/jobs.batch` does not apply.

A lease binds a ready sandbox to one step of one attempt, with a generation of its own, in the
allocator of ADR 0018 (decision 3). The worker records a step's result only in the transaction that
still holds the job (`jobs::lock_running`) and checks the lease there. The command runs once. Then
the process exits, the container ends (`restartPolicy: Never`), and the worker deletes the pod and
makes a new one. A sandbox whose command may have started is never leased again. One with an
uncertain lease, such as a lease of a worker that stopped, is deleted. Counted kernels keep a pod
each, never shared with another kernel or with the build (ADR 0024).

### 3. Inputs and outputs travel as byte streams through the API server

The container has `stdin: true` and `stdinOnce: true`. The worker attaches to it through the API
server (`pods/attach`). It writes one framed request: the step's plan and its input files, each with
its SHA-256. It reads framed outputs from standard output of the same stream; standard error is the
step's log. The worker hashes every output itself and bounds its size. Each role has a cap: 64 MiB
for a build, a kernel and the delta export, and 256 MiB for a closure export, the course file's and
the advisory one of a pair (34 MB measured, 70 to 83 MB in ADR 0024). The worker keeps outputs in
memory while the lease holds. For an answer before the seal, each step of the counted path is
journaled first (decision 5, step 5). A malformed frame or an oversized output faults the step, and
the check runs again on the existing path.

Containerd also writes a container's standard output and standard error to the pod's log under
`/var/log/pods` on the node, whether or not anyone attaches. Step logs reach the node's logs this
way today. To keep a private run's outputs off the node's disk, the trusted `qed-verify slot`
entrypoint encrypts each output frame to a per-lease key that the worker sends in the request.
Containerd does not log standard input, so `/var/log/pods` holds the outputs only as ciphertext
for sandboxes that do not run submitted code: kernels, exporters and the module check. A build
sandbox runs submitted code as the same user, and that code can read the key from `/proc`. A build's
frames hold only the run's own data, which that code already has.
Standard error, the step's log, stays as step logs are today. The log is bounded by the role's
output cap, by kubelet's rotation at k3s's defaults (10 MiB and 5 files), and by the pod's life: the
worker deletes the pod once the step's result is recorded, and kubelet removes its log with it. No
log collector in `stubbi/cloud` reads `/var/log/pods` (checked 19 Dec 2026). Adding one needs this
decision revisited. The owner allowed the stream. The encryption goes beyond that approval: owner to
confirm.

The exit code comes from the container's status in the API server, as `outcome_of` reads it today,
through a watch. Kubelet notices a container's exit at its next relist, once a second, unless
`EventedPLEG` is on. It is turned on only through its own `stubbi/cloud` pull request that the owner
approves, after a measurement on one node outside production scheduling, and preferably on a
separate pool of slot nodes rather than the whole qed-lean pool. This also goes beyond the owner's
approval: owner to confirm.

### 4. Warm state is trusted state, loaded before the lease

A ready sandbox may hold, before its lease:

- QED's pinned binaries;
- the admitted library delivery (ADR 0031), imported into the slot's Lean process;
- in a pool for one challenge, the challenge's module record (ADR 0023), imported with the library.

It holds no run data and no credential. Pools use public records only. A challenge enters a pool only
when its statement is public. Its module record is built once by QED from the statement's source and
shared by every account's runs of that source (ADR 0023, ADR 0046), so its pool adds no data that a
run of another account could not already read. A private challenge never enters a pool. Its checks
import it after the lease.

An image per challenge is the only way a challenge reaches a sandbox before its lease. QED's trusted
image build publishes the record's files as a `qed-env` image, pinned by digest and mounted beside
the library's, and the pool's identity names that digest. The admission policy `qed-verify-sandboxed`
admits only the `qed-env` digests listed in the `qed-verify-image` ConfigMap, so each challenge image
needs a GitOps change in `stubbi/cloud` before its pool exists. A ready sandbox has no volume beyond
its admitted images, its standard input carries one
request (`stdinOnce`), and the namespace allows two ConfigMaps, both in use. Without an image for its
challenge, a pair's sandboxes import library and challenge after the lease (decision 9).

The slot's process imports at pod start, before any lease, and maps the library's `.olean` files
from the image so that their pages are shared through the node's page cache. It does not restore a
snapshot in this decision. At lease time a restore is no faster than an import already done. Restore
does refill a library sandbox 3.5 times faster than an import, and a waiting library process's image
is 148 MB for the pair's imports and 452 MB for all of Mathlib. That makes it the way to refill
pools, and a second way to bring a challenge into a sandbox before the lease (Left open), after a
restore path for runsc pods is qualified under ADR 0018.

A warm build sandbox serves a check only when the source's imports equal the sandbox's import set
exactly. Then the source elaborates in the environment that `importModules` of its own header would
give.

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
   first, in a build sandbox that imports its library after the lease (2.44 s measured).
2. `build:solution`: a warm build sandbox from the challenge's pool receives the solution and
   elaborates it. Without such a pool, a ready build sandbox receives the challenge's module with the
   solution, imports library and challenge (2.4 s), then elaborates.
3. `check:modules`, then each counted kernel in a sandbox of its own. `check:modules` stays a
   counted step, and its refusal fails the run (`docs/verification.md`, "Step verdicts and the run's
   result"). The worker also uses its listing to pick the pool. The closure the kernels replay in
   does not rest on that listing: a forged `.olean` that breaks `qed-modcheck` through Lean's reader
   could make it report the pool's closure, so each kernel reads the modules itself. A kernel
   sandbox of the challenge's pool has read the modules of the solution's exact import closure, as
   ADR 0026's shared import does, and holds two environments, each `finalizeImport` of one exact
   closure: the challenge's imports, and the solution's imports. At the lease it receives the
   challenge's and the solution's compiled modules and reads their headers with its own reader. It
   exits non-zero unless those headers give exactly the closures it imported and the challenge's
   SHA-256 is its record's. It then replays the challenge in the first environment and the solution
   in the second, through its own kernel, as a process per module would (ADR 0026, "Why each
   module's replay is the one a process of its own gives"). Only the run's declarations are checked.
   A run that no pool matches takes the existing path. Without a pool for the challenge, a ready
   kernel sandbox receives the challenge's module and the imports of the solution's header when the
   build starts, imports while the build runs, and checks the headers in the same way. The slot mode
   of `qed-leanchecker` and `qed-lean4lean` is new code. Before it is used, it passes
   `deploy/lean/replay/same-verdicts.sh` in slot mode: every case the script holds at the pinned
   verifier, with the `QedDup*` fixtures. The script gains forged cases in the shape of a slot: a
   solution whose header names a closure other than the slot's, a challenge whose bytes differ from
   its record, and a module forged so that `qed-modcheck` reports the slot's closure while its
   header names another.
4. `export` for analysis, beside the kernels: a delta export. It reads the challenge's and the
   solution's compiled modules without an import and writes their own declarations and each module's
   imports. It makes `qed-export`'s second-line check on each module it reads, and refuses a module
   whose two lists differ in length, disagree on a name or hold a name twice
   (`docs/verification.md`), so the delta and the kernels cannot bind one name to two entries
   (`n19_name_twice`). The trusted analysis computes each module's closure from those imports and
   the library's module graph in the library name table, and faults the run unless the closures are
   the ones the kernels imported. Each name a module refers to resolves in this order: first the
   declarations of that module and of the run modules in its closure; then the library modules in
   its closure, by module and name, through the table. The library name table maps each name of a
   library image to every module that declares it, each with its `closure_sha256` and its axioms,
   and holds the image's module graph. A name that several modules of a closure declare resolves
   only when their `closure_sha256` values are identical (`Quotient.lift.congr_simp` is declared in
   a Std module and six Mathlib modules). A name the image has only outside the module's closure
   does not resolve. A name that does not resolve faults the run. Trusted code builds the table once
   per image, under the key of the image's sealed replay (ADR 0048). It is content-addressed, and
   the attestation names its SHA-256. `statement_sha256` and the pair check take each library
   constant's `closure_sha256` from the table. The trusted analysis reads the delta and the table
   instead of the closure (34 MB for the measured pair, 70 to 83 MB in ADR 0024). The attack corpus
   gains the shadowing cases: a run module that declares a name the image has outside the module's
   closure, as in `QedU2 QedL1`, and one that refers to such a name. This changes what the trusted
   side reads. The owner said yes with the second reviewer named above (relayed 19 Dec 2026).
5. The advisory kernels (the v4.36 export kernels and `lake comparator`) do not count. They run
   after the counted kernels. The tier answers when the counted kernels and the analysis are done,
   and the owner said yes to that answer first, while the run is unsealed (relayed 19 Dec 2026). A
   new field, `counted_result`, carries `pass` or `fail` from the counted steps and the analysis.
   Before the answer, the worker journals each step of the counted path as ADR 0053 decision 5
   journals an ended attempt: its identity, how its pod ended, the SHA-256 and length of its log,
   with the log's bytes in the staging bucket, and its outputs (the compiled modules and the delta
   export) there too, checked against the hashes the worker computed. In the transaction that sends
   the answer, it records `counted_result` with those journal entries. Only the requester sees
   `counted_result`: in their API JSON, their event stream and the learner page. Every other reader
   of the unsealed run, `/v/{id}` and public readers included, sees it as an unsealed run is seen
   today: `result` is `running` and `sealed` is false (`crates/qed-web/src/api.rs`, and
   `get_verification` in `crates/qed-web/src/mcp.rs`). `/v/{id}/events` (`live_update` in
   `crates/qed-web/src/pages/run.rs`) streams every step's status of a public running run to anyone
   today. For a tier run it sends no step status until the seal, so no kernel's `ok` shows the
   counted result early. The seal carries `counted_result` unchanged into `result`. Nothing is
   listed, indexed or badged before the seal, and no reuse answers from an unsealed run (decision
   7). This amends ADR 0003 decision 5, under which no verdict is shown before its attestation is in
   the log.

   A worker can stop after answering. Its leases are then uncertain and its sandboxes are deleted
   (decision 2). An attestation needs every step's exit code, image and log SHA-256. ADR 0053 clears
   a run's `run_steps` and log chunks when it takes the run up, and reruns every step when the
   verifier pin has moved, about 9 times a day (decision 7). So recovery seals only from the
   journal. Once ADR 0053 covers tier runs, the adopting worker reads each journaled step back,
   checks its log and outputs against the journal, and takes it only when its identity matches the
   identity the worker would give that step now. It then runs the advisory steps from the journaled
   modules on the existing path and seals under the same run id. When an identity does not match or
   a blob does not check out, the check runs again from its first step, under the same run id or
   linked to it through `of_run`. A result that differs, or a fault, clears `counted_result` in the
   transaction that records it and goes out on the event stream. No run reads `fault` while it
   carries a `counted_result`, and none keeps a `pass` without an attestation once its recovery
   ends.

### 6. Counted kernels stay independent

No step of the tier merges two steps across a trust boundary, skips an export that the profile uses,
or puts a preliminary check in place of a counted verdict (ADR 0018, decision 2). The build, which
runs submitted code, never shares a sandbox with a kernel. The verdict rule does not change: every
counted step is `ok`, which means `check:modules` where the profile has it, every counted kernel of
the profile and the analysis (`docs/verification.md`, "Step verdicts and the run's result").

### 7. Reuse of a sealed result

ADR 0025 decision 3 binds the tier. A repeat is answered from an earlier run only through that
decision's resolved verification key. For the tier the key holds at least:

- the normalized spec: for a source its revision digest, for a pair its configuration (`target`,
  `target_module`, `candidates`, `style`, `theorem_names`) and the challenge's and the solution's
  digests;
- the environment, closure and image digests, as ADR 0025 lists them;
- the worker's verifier binary and the step image, by digest, `kernels_sha256`, and the axiom,
  comparator and replay policies;
- `evidence.reference_sha256`, the sealed replay record the run names (ADR 0048) and the library name
  table of decision 5;
- the re-checks of ADR 0052: a run that an active `may_accept` record affects answers no new request.

The answer is the latest sealed QED run with that key whose result is `pass` or `fail`. A fault never
answers, and an unsealed run never does. The response names it as `reused_from`, with the original
verification, its attestation and its date. A private request may reuse its owner's runs of any
visibility. A public request reuses only public runs, so no private run answers a public request,
even its owner's. Across owners, only public verifications and the public course answer. A lookup
never consults another owner's private runs. Requests with `fresh: true` and sweeps never hit. A hit
costs one indexed read.

The key holds the worker's verifier binary, so reuse starts again at every release. QED's `Images`
workflow succeeded on main 9 times on 18 Dec and 9 times on 19 Dec. The course reference file,
checked once per lesson and release, is the first hit of the learners who follow it until the next
release. Reuse is among the decisions that touch soundness, so Work 2 waits for this record's
acceptance with the second reviewer.

### 8. Capacity

The bench ran on GitHub-hosted 4-vCPU runners: AMD EPYC 9V74 for the library rows, Intel Xeon for the
core rows. A cpx52 thread is about 1.7 times slower (ADR 0008: Geekbench single-core 1,893 against
3,000 to 3,400). ADR 0046 measured 18.4 s of CPU for `import Mathlib` under runsc (#173), against
8.6 s here. Every figure in this decision and every target in decision 9 is provisional until Work 3
measures it on a Lean node.

CPU per check on the runners, as user and system time from `records.jsonl` in each bench run's
artifact (the log lines print `user_s` only):

| Check | Counted path and analysis | Advisory | Pods |
| --- | ---: | ---: | ---: |
| Course file, v4.36.0-core | build 0.57 s, export 0.62 s, six kernels 0.20 s, six kernel starts about 0.5 s: 1.9 s | none | 8 |
| Measured pair, library | build 3.4 s, two kernels 2 × 2.1 s, module check 0.26 s, delta export about 0.1 s, analysis 0.56 s: 8.5 s | closure export 4.9 s and five export kernels at the measured 4.2 s each: about 26 s, comparator not measured | 5, and 6 advisory |

A pair whose challenge imports all of Mathlib costs about 8.6 s of CPU per library import instead of
2.2 s, about 27 s on its counted path. Pod creation and deletion cost CPU in kubelet, containerd and
the API server. It is not measured; the model takes 0.3 s per pod. Refilling a library sandbox is
mostly its import, so a warm pool moves that CPU off the critical path without removing it.

On cpx52 the model takes 1.7 times the runners' CPU plus 0.3 s per pod. The ceiling is the qed-lean
pool's CPU divided by that. At its authorised maximum of 16 cpx52 nodes (192 vCPU, about 180
allocatable):

| Check | Runners | Pods | cpx52 model | Ceiling, 16 nodes |
| --- | ---: | ---: | ---: | ---: |
| Course file | 1.9 s | 8 | 5.6 s | 32 a second, 115,000 an hour |
| Pair, counted path and analysis | 8.5 s | 5 | 16 s | 11 a second, 40,000 an hour |
| Pair, with advisory kernels | 34.5 s | 11 | 62 s | 2.9 a second, 10,000 an hour |

Today QED finishes about 25 to 30 verify jobs an hour. The `qed-verify` quota in `stubbi/cloud`
(`deploy/apps/qed/namespaces.yaml`) and the scrape of its pods bind long before the CPU ceiling. The
limits, in the order they bind, and what lifts each:

- **Memory: not one course check today.** `requests.memory` and `limits.memory` are 81Gi. Each step
  requests `QED_STEP_MEMORY`, 10Gi (`deploy/apps/qed/worker.yaml`). After the holders' 2Gi that
  leaves 79Gi, or 7 sandboxes. A course check's 8 ready sandboxes would need 80Gi, so not one
  check's set fits. The LimitRange gives a container that names no request 8Gi: 79Gi then holds 9
  sandboxes, one course check's 8 and one more. A busy library sandbox, build or counted kernel,
  peaks at about 2.5 GB RSS for the measured pair (7.9 GB with all of Mathlib), most of it the
  shared `.olean` pages, and a course-file sandbox at about 0.5 GB. At requests that follow those
  peaks, 81 GiB holds about 30 busy library sandboxes or about 160 course-file sandboxes. Per-role
  requests from Work 3, a lower LimitRange default and a larger quota lift it. They are
  prerequisites of Work 4. 16 cpx52 offer 357 GiB a pod can request.
- **Pods: about 18.** `pods: 50` holds three runs of six pods and the two image-holder DaemonSets on
  each of up to 16 nodes, 32 pods. About 18 are left for sandboxes, shared with the existing path.
  With per-role memory, this binds next. A course check holds 8 pods, each for its refill (4 to 7 s,
  ADR 0024) and its work, so 18 pods carry about 0.35 course checks a second, and fewer pairs.
  Raising `pods` lifts it, once the series below are dealt with.
- **CPU requests: about 23 sandboxes.** `requests.cpu: 24` with `QED_STEP_CPU=1` per step and 32
  holders at 10m. Requests per role from Work 3 lift it, with the quota raised toward the pool's
  allocatable CPU.
- **Series in VictoriaMetrics.** The quota's comment ties more pods to more new series a day in the
  shared VictoriaMetrics store. Each pod adds 3 cAdvisor series (job `kubelet-cadvisor-qed-verify`)
  and 5 `kube_pod_status_phase` series from kube-state-metrics. One course check a second makes
  about 700,000 pods a day, so about 5.5 million new series, or 1.36 GB, a day. The store's 10Gi
  volume fills in about 8 days, and its 1Gi memory limit is at risk. Dropping the per-pod series of
  slot pods in both jobs lifts it, with the worker's own pool metrics in place of
  `QedVerificationPodPending` for slots.
- **Pod churn.** The rate at which kubelet, k3s and the scheduler make and delete pods is not
  measured. At 5 a second per node, 80 a second on 16 nodes caps course checks at 10 a second and
  pairs with advisory kernels at 7. Work 3 measures it. The zygote of Alternatives lifts it.

Pool sizes follow demand: ready sandboxes per role at least the arrival rate times the refill time,
plus a margin, within the room batch work leaves and the reserved room of decision 1. Above the
ceiling, checks queue.

### 9. Targets

Measured from the request's arrival at the API to the result on its event stream, for a check that
fits the tier and finds a ready sandbox. With reserved room 0 (decision 1), a ready sandbox is there
only while batch work leaves room. The rows use the runners' times. All targets are provisional
until Work 3 measures on a Lean node. On a cpx52 thread the work rows take about 1.7 times as long,
about 1.7 s for the course file and 3.5 s for the pair at p50.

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

The measured pair, with an image and a pool for its challenge:

| Phase | Basis | p50 | p95 |
| --- | --- | ---: | ---: |
| API to lease, solution into the build sandbox | as above | 30 ms | 110 ms |
| Elaboration | 1.25 s measured | 1.3 s | 2.5 s |
| Module check | 0.26 s measured | 0.3 s | 0.5 s |
| Two counted kernels at once, slot mode | 0.04 to 0.2 s measured beyond import | 0.3 s | 0.6 s |
| Delta export and analysis, beside the kernels (not added) | not measured | 0.2 s | 0.4 s |
| Three exits seen by the worker | with `EventedPLEG` | 150 ms | 600 ms |
| Journal of the counted path in the staging bucket, before the answer | not measured, estimate | 80 ms | 300 ms |
| **Total** | | **2.2 s** | **4.6 s** |

The 2.2 s depends on an image per challenge (decision 4). Without one, the build sandbox and the
kernel sandboxes import library and challenge after the lease, the kernels while the build runs, and
the pair takes about 4.6 s at p50. A challenge that imports all of Mathlib makes that import 8.8 s
instead of 2.4 s. Without slot modes and the delta export (pre-started pods running today's
commands), the pair takes about 9 s: build 3.35 s, then the closure export 4.7 s and analysis 0.56 s
beside the module check and the kernels. A repeat answered from a sealed run (decision 7) takes 10
ms at p50 and 50 ms at p95 of server time.

A miss (no ready sandbox in the pool) waits for one. The tier reports the miss rate per pool, for the
owner's choice of the reserved room (decision 1).

## The floor

Under the trust rules a check cannot finish faster than the sum of these, measured under gVisor on
the runners:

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
import). On a cpx52 thread the work in these sums takes about 1.7 times as long (decision 8).

Under load the floor holds only while every step finds a ready sandbox. Each check uses its
sandboxes up, and making new ones costs CPU, so past the limits of decision 8 checks queue. No
design under these rules avoids that.

## Qualification

ADR 0018's qualification applies: start time and memory on a Lean node, the attack corpus through the
tier, verdicts equal to the existing path's on the same inputs, and the sandbox baseline in the
attestation. In addition:

- the attach channel: a frame longer than announced, a truncated frame, output after the end frame, a
  closed stream before the end frame, and stdin data after the request;
- a step's output in the node's `/var/log/pods`: ciphertext only, gone once the pod is deleted;
- a lease taken by a later attempt while the first still runs;
- `EventedPLEG` off, with the exit-to-watch time per pod (`qed_slot_exit_to_watch_seconds`; amended
  19 Dec 2026: it stays off);
- the attack corpus's `n14_parts_written_during_build`, `n18_constants_swapped` and
  `n19_name_twice` through the tier, each with the existing path's verdict;
- the slot mode of both counted kernels: `same-verdicts.sh` in slot mode, every case at the pinned
  verifier with the `QedDup*` fixtures and the forged cases in the shape of a slot (decision 5, step
  3), and a solution whose closure differs from its pool's by one module, which takes the existing
  path;
- the delta export against the closure export on the attack corpus, with the shadowing cases of
  decision 5, a name that library modules declare with different `closure_sha256` values, a name
  that does not resolve, and imports in the delta whose closure is not the kernels';
- reuse: ADR 0025 decision 3's acceptance tests, another owner's identical request that does not find
  a private run, a public request that does not find its owner's private run, and `fresh: true` and a
  sweep that do not hit;
- the counted result: seen by the requester only, as `running` at `/v/{id}`, and with no step status
  on `/v/{id}/events`; a worker stopped after answering, with its journal intact, with a journaled
  identity that no longer matches, and with a blob missing; and a rerun whose result differs.

Amended 19 Dec 2026: with Work 3 skipped, the start time, attach round trip, exit to watch and
lease outcomes are measured in production, on a canary share of runs, by the slot metrics. A slot
pod's round trip under the pinned runsc runs in CI on every pull request. The share grows while
`qed_slot_faults_total` stays flat and the verdicts of slot-served steps match those of Jobs.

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
- **A volume and a ready collector pod per slot.** It keeps ADR 0025's wording for transfers. Each
  slot then needs a volume attached in advance (Hetzner volumes take seconds to attach) and a second
  ready pod that polls the staging bucket for its plan.
- **All steps of a small check in one sandbox.** The bench shows it would take under 2 s for a
  course file. It puts the build, which runs submitted code, beside the kernels. ADR 0024 and ADR
  0018 rule it out.
- **A long-lived Lean server for all submissions.** ADR 0018 rules it out.

## Left open

- Pools for import sets other than the library's most common one, and for public challenges outside
  the hot set: a check with a cold import set takes the existing path.
- A warm exporter for v4.36.0-core (decision 5, step 2).
- Restore as a refill mechanism and as a second way to bring a public challenge into a sandbox before
  the lease (148 MB per image for the measured pair's imports), after a restore path for runsc pods
  and a measurement on a Lean node.
- Whether the interactive allowance is paid.

## Work

Each step is one pull request. The owner accepted this record, so steps 1 and 3 can ship now; step
1 ships with reserved room 0 until the owner decides it. Step 2 needs the second reviewer (decision
7). Step 4 needs the access, admission and scrape changes in `stubbi/cloud` (stubbi/cloud#494). Its
slots request their own memory (`QED_SLOT_MEMORY`), and `EventedPLEG` stays off (amendment above). Step 5
needs the second reviewer for decision 5, steps 3 and 4. Step 6 waits on ADR 0053 covering tier runs
and on the journal of decision 5, step 5.

1. The interactive lane: its claim woken by `NOTIFY`, borrowing room as #319 does, the reserved room
   as a setting at 0 with its measured cost, and server-sent events for the learner page (decision
   1).
2. Reuse of sealed results under ADR 0025 decision 3, with the key and scopes of decision 7 and
   `reused_from`.
3. Skipped by the owner on 19 Dec 2026 (see the amendment above). The slot metrics measure in
   production, on a canary share, what this step would have measured on one node.
4. `qed-verify slot`, the allocator, the attach channel and encrypted output frames, for
   v4.36.0-core, behind a setting that is off (decisions 2 and 3). It needs the worker's access to
   `pods` and `pods/attach`, a step label for slot pods in `qed-verify-sandboxed`, and the scrape
   changes of decision 8, all in `stubbi/cloud`. Qualification above. Built for the kernel roles
   first (stubbi/qed#353, with stubbi/cloud#494): an export kernel of a run with one export runs
   in a slot when one is ready. Its slot mode of decision 5 is step 5.
5. Slot modes of the counted kernels, the delta export with its second-line check and the library
   name table for library pairs (decision 5), with the second reviewer.
6. Images and pools per hot public challenge (decision 4), and the counted result before the advisory
   kernels with its journal (decision 5).
