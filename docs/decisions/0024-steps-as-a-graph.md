# 0024: A run's steps run as a graph

Status: proposed, 7 Dec 2026. Builds on PR #165 (a run's Jobs prefer its volume's node) and
PR #164 (module replay without a search-path scan). Takes part of ADR 0018, decision 4 (admission
within a run); leaves its pre-started single-use pods for later.

## Context

On 7 Dec 2026, 13 finished pairs of a 92-pair batch of Formal Conjectures pairs took 35.6 minutes
each (median) in production. GitHub's CI took 120 to 134 seconds for the same pull requests. Every
step ran after the one before it: `Recorder::exec` in `crates/qed-verify/src/pipeline.rs` awaited
each command, and `KubeExecutor::run` held the run's volume for the whole of a step. Median step
times, with pod starts and copies:

| Step | Production | Native, 2 vCPU |
| --- | --- | --- |
| `build:challenge`, per module (1 to 7 per pair) | 102 s | 29 s |
| `export:challenge` | 130 s | 18 s |
| `build:solution` | 112 s | 18 s |
| `check:modules` | 55 s | 0.2 s |
| `export:solution` | 88 s | 8 s |
| `kernel:lean-4.33.1`, `kernel:lean4lean-4.33.1` (module replay) | 580 s, 568 s | a few seconds per module after #164 |
| five advisory v4.36 export kernels | 18 to 51 s | 5 to 20 s |
| `compare:comparator` | up to 133 s | |

A step that runs a command is up to three Jobs: a `collect` Job that copies its inputs onto the
run's volume, the step's own Job, and a `collect` Job that copies its outputs back. A pod started
in 4 to 7 s, or 19 to 32 s when the run's ReadWriteOnce volume had to move to another node, which
#165 mostly prevents.

Most steps do not read each other's outputs. The two exports and the solution's build need only the
sealed challenge. The counted kernels of module replay need only the module check. The export
kernels and the comparator need only the exports and QED's analysis of them.

Native measurements on 7 Dec 2026, on a 2 vCPU VM with the Formal Conjectures library image of
production (`v4.33.1-fc-9097e2f9`), peak resident memory of one process:

| Command | Wall | Peak |
| --- | --- | --- |
| `qed-export` of `FormalConjectures.Wikipedia.AgohGiuga` (96 MB export) | 155 s, cold page cache | 4.5 GiB |
| `lean` importing that module | 45 s | 4.2 GiB |
| v4.36 `leanchecker --from-export`, that export | 18 s | 262 MiB |
| v4.36 `leanchecker-paranoid` | 20 s | 222 MiB |
| v4.36 `nanoda` | 5 s | 156 MiB |
| v4.36 `con-leche --jobs=2` (declined the file's `sorryAx`) | 11 s | 197 MiB |
| v4.36 `con-ron --jobs=2` (declined) | 16 s | 369 MiB |
| `qed-modcheck`, the corpus's good pair (reads the run's modules only) | 0.1 s | 79 MiB |

ADR 0021 measured 5.3 GiB for one module kernel process on this library.

## Decision

1. **The pair pipeline is a graph.** After the challenge's build, a step starts once the steps it
   reads from have finished:

   ```
   challenge ─┬─ export:challenge ──────────────────────┐
              └─ build:solution ─┬─ export:solution ────┴─ analyze ─┬─ export kernels
                                 │                                  └─ compare:comparator
                                 └─ check:modules ─ module and fresh kernels
   ```

   The challenge's build stays as it is. The kernels of a project run and of an environment replay
   run at once too, after the steps before them.
2. **Records keep their places.** Every step has the index it has in a run that takes the steps one
   after another, and the attestation lists the steps in that order, whenever each ran. Each step
   has its own record with its own times, exit code and log. The live record gets each step when it
   starts and when it ends, by index.
3. **A step is skipped only when a step it depends on decided the run.** Before, any earlier step's
   rejection or fault skipped every later step. Now a step on another branch runs. The kernels are
   independent checks, so none skips because of another's verdict. This does not depend on how many
   steps run at once, so a witness that runs steps one after another records the same steps. For the
   same step outcomes: a run that passed one after another passes with the same records; one that
   failed fails; one that faulted faults, or fails where a step on another branch, which used to be
   skipped, rejects. `RunResult::of_steps` and `reason_of` are unchanged.
4. **The executor says how many steps of a run run at once** (`Executor::steps_at_once`). It is one
   for local runs (a local sandbox has no memory limit; `qed-verify run --steps-at-once N` raises
   it) and `QED_RUN_STEPS` in Kubernetes, one by default. With one place the graph runs its steps
   one after another.
5. **Concurrent steps of a run share its volume on one node.** A ReadWriteOnce volume attaches to one
   node and serves any number of pods there; a pod of the run on another node waits in
   `ContainerCreating` until every pod of the run on the first node has ended, while its deadline
   runs. So while a pod of the run is live, every other Job of the run requires that pod's node. The
   worker reads the node once the pod is placed (`Cluster::node_of`, every 250 ms), and a Job made
   while a live pod of the run is not placed yet waits until it is placed or has ended. With no pod
   of the run live, a Job keeps #165's preference for the node of the run's last Job, so a full or
   lost node does not hold the run. A required pod that has no room on that node waits there within
   its Job's deadline; the run's memory bound below keeps a run's concurrent pods within one node.
   When that node is lost, the run's live pods end with it, and a Job that requires it faults at its
   deadline and the run is retried. A collect Job's pre-signed URLs are made after this placement
   wait so their validity covers its Job deadline.
6. **The executor keeps concurrent steps apart.** `KubeExecutor` holds the run's volume record only
   to read or change it, never for a Job. A step first waits for its share of the run's memory
   (`QED_RUN_MEMORY`, `QED_STEP_MEMORY` by default), then until no step of the run writes what it
   reads or writes, or reads what it writes. Copies onto the volume go one at a time, so two steps
   never copy the same file; a copy waits while a running step reads a path it would change. A step
   that waits for memory holds no path, and a step that holds paths never waits for memory, so the
   waits cannot form a cycle. The two exports write their declaration descriptions to separate
   directories (`exports/describe-challenge`, `exports/describe-solution`) so that they can run at
   once.
7. **Advisory export readers request what was measured for them.** They request 512 MiB plus
   eight times the exports' size: 1.3 GiB for the 96 MB export above, 3.5 times the largest peak
   measured natively for the v4.36 kernels on that one export. The advisory comparator uses the
   same estimate for the sum of the two exports it actually receives, including a renamed solution
   for a pair when needed. Every counted comparator keeps `QED_STEP_MEMORY`, as do the steps that
   load compiled modules, the counted export kernels and `check:modules` (measured on the corpus's
   good pair only). A request is at least `QED_STEP_MEMORY_MIN` (1 GiB) and at most
   `QED_STEP_MEMORY`; setting `QED_STEP_MEMORY_MIN` to `QED_STEP_MEMORY` restores equal requests
   without a release. A container the kernel ends for its memory is recorded as out of memory, with
   its limit, and faults the step. A step that asked for less than `QED_STEP_MEMORY` first runs once
   more with it: its log says so, and the step records the smaller limit
   (`earlier_attempt_out_of_memory_bytes`). Pod memory requests and run budgets are rounded up
   to whole MiB, so admission, the run's memory permits and the recorded limits use the same units.

   On 8 Dec 2026, hosted profile run [47989372369](https://github.com/stubbi/qed/actions/runs/47989372369)
   ran the comparator in gVisor under Docker with 2 CPU, 10 GiB and swap disabled, using two
   exports of 57,372,407 bytes each. It finished in 9.798 s with 335,656 KiB process peak RSS
   (0.320 GiB) and a cgroup peak of 367,632,384 bytes (0.342 GiB). The estimate for those two
   files is 1,454,829,424 bytes, rounded to 1,388 MiB for the pod and its run reservation.
   The pinned verifier was
   `sha256:d27fb97538f2b9a189795a59e0dd9a4e1833951e2b056e447554a1dbc5e4ff00`; the library
   was `sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6`.
   This was one hosted sample, not a production memory measurement.

   In an isolated warm production run started at 04:56:57 UTC that day, the advisory
   comparator waited 11,996 ms for its 10 GiB memory request. The whole run took 276.691 s
   from execution start to finish. The verifier was
   `sha256:c7bdccd3cfb4c2b71337a4222edad14485fce570497007865a4380f3c94835be`, the worker
   `sha256:02424588a3729f153cb6ab9a8be88dd9de1a7f89f2e6d87331bcfa9384ad9688`, and the same
   library was mounted. The production timing record has no trusted peak-memory sample.

   Qualify the advisory comparator hint before claiming a latency gain: repeat the same ordinary
   pairs and project comparisons at the actual Kubernetes step limits and concurrency, before and
   after, with the same pinned inputs and toolchains. Compare the memory reservation and wait,
   comparator time, whole run time, verdicts and out-of-memory retries. Measure peak cgroup memory
   on the actual step pods. Any increase in faults or a change in counted verdicts fails
   qualification; setting the minimum equal to the full step limit restores the old reservation.

8. **Two copies fewer.** `check:modules` mounts its root directory writable only where a counted
   kernel is fresh; in module replay nothing comes back, so no copy-back Job runs. The comparator's
   temporary directory is an empty directory of its own pod (`Command::scratch`), which nobody reads
   afterwards, so its copy-back Job is gone too.

## What the trust model keeps

- Every step keeps a pod of its own, and no two kernels share one. Containers of one pod share a
  gVisor sandbox, its IPC and its network namespace, so a kernel that a crafted export took over
  could change what another kernel in the same pod reports, and two counted kernels must stay
  independent. A step's exit code still comes from its own container's status in the API server.
- No file transfer moves into a pod that runs a command. Copies stay in `collect` Jobs, which run
  only `qed-verify collect` and never beside a step in one pod.
- Concurrent steps of a run share only its volume, and each mounts only its own paths: what it reads
  read-only, what it writes writable, and no step's writable path is mounted by another step at the
  same time (decision 6). The solution's build, which runs submitted code, can run while the
  challenge's export reads the sealed challenge; the build has that directory read-only. A step that
  escaped gVisor could already change the volume for every later step of its run, and the pods of
  other runs on its node, so running steps at once adds no reach to such an escape.
- The trusted side reads the same exports, exit codes and hashes, after the steps that produce them
  have finished. The attestation's format does not change.

## Effect on the critical path

The arithmetic for one pair with one challenge module in `v4.33.1-fc-9097e2f9`, after #164 and
#165, with each step's work in gVisor taken as 1.5 times native, each Job's start and end as 8 s
(4 to 7 s measured for a pod, and up to 2 s until the worker sees it end), and each 70 to 83 MB
export copy as 5 s. The comparator's work has no measurement yet and is taken as twice `leanchecker` on one
export: 54 s. The kernels in module replay are taken as 5 s per module in gVisor, from ADR 0022's
runsc measurement.

| Step | Jobs, before | One after another | As a graph, from |
| --- | --- | --- | --- |
| `build:challenge` | 3 | 68 s | start |
| `export:challenge` | 3 | 56 s | the challenge, beside `build:solution` |
| `build:solution` | 3 | 51 s | the challenge |
| `check:modules` | 3, now 2 | 25 s, now 17 s | `build:solution` |
| `export:solution` | 2 | 33 s | `build:solution`, beside `check:modules` |
| `analyze` | trusted | 5 s | both exports |
| module kernels, two | 1 each | 36 s | `check:modules`, beside the exports |
| export kernels, five | 2 each | 195 s | `analyze` |
| `compare:comparator` | 3, now 2 | 83 s, now 75 s | `analyze`, beside the export kernels |
| **Run** | | **552 s** | **about 270 s** |

As a graph the longest chain is the challenge's build (68 s), the solution's copy-in behind the
challenge export's (16 s), its build and copy-back (43 s), the copy of the sealed solution (8 s), the
solution's export with its copy-back (33 s), the analysis (5 s), the comparator's copy-in behind the
export kernels' (31 s) and the comparator (62 s): 266 s. At its peak the run requests 30 GiB, when
both module kernels run beside the solution's export. With `QED_RUN_MEMORY=20Gi` the second module
kernel waits for the first; neither is on the chain, which stays at 266 s. The five advisory export
kernels and the comparator request 5 × 1.3 + 10 = 16.5 GiB together, within 20 GiB.

The default settings keep one step of a run at a time, and a run asks for no more than before: one
pod at a time and at most `QED_STEP_MEMORY`; the advisory export kernels ask for less. The gain comes
when stubbi/cloud sets `QED_RUN_STEPS` and `QED_RUN_MEMORY` (see Consequences).

## Left for later

Reaching 134 s needs 132 s more off the graph's chain. In order of the time each saves:

- **Compiled challenge modules from the registry** (branch `feat/reusable-modules`): the challenge's
  build leaves the chain where the registry has it, about 58 s. That section of the pipeline is
  left to that change.
- **One copy-in for steps that start together**: the steps that start at the same moment get their
  inputs in one `collect` Job instead of one each: about 26 s (the solution's build behind the
  challenge's export, and the comparator behind the export kernels).
- **The step's pod starts during its copy-in**, its command waiting for a file the copy writes last:
  about 6 s for each step on the chain with a copy-in, 18 s.
- **The comparator's input made on the volume**, or a copy-back and the next copy-in in one
  `collect` pod: about 13 s. Both change who computes what the trusted side reads and need their own
  decision.
- **Seeing a pod end sooner**: the worker polls a finished pod every 2 s; 0.5 s saves about 1 s for
  each of 9 Jobs on the chain. It touches the executor's wait, which #167 changes; it follows once
  #167 has merged.
- **A shared admission limit** across the worker's runs (ADR 0018, decision 4), so that a lone run can
  use the pool and many runs stay within the namespace's quota. The reliability work owns quota
  refusals; this needs it first.

Together these take about 124 s off, which leaves about 142 s. The largest term that is not
measured is the comparator's 54 s. The comparator stays on the chain until its time is measured in
production; if it is on the chain, whether it leaves it, for example as a step recorded in a later
attestation, needs a decision of its own. The model's other guesses (1.5 times
native in gVisor, 8 s a Job) are checked the same way: the attestations record each step's times.

ADR 0018's pre-started single-use pods are not taken now. A pod's mounts are fixed when it is made,
so a pod started before its run exists cannot mount the run's volume, and starting a step's own pod
during its copy-in (above) saves the same pod start for steps on the chain without a pool, an
allocator or a lease.

## Consequences

- A run's steps can need more of the cluster at once. Per run at most `QED_RUN_STEPS` pods (each
  step's copy Jobs run in turn with its own Job, and request no more than it, so a step holds one
  pod at a time), at most `QED_RUN_MEMORY` of memory and `QED_RUN_STEPS` × `QED_STEP_CPU` of CPU.
  With the defaults (1 and `QED_STEP_MEMORY`) a run needs what it needed before: one pod, 10 GiB
  and one CPU in production. A pair needs at most six steps at once: the five export kernels and the
  comparator.
- Production settings, over every class. All classes share one executor, and `QED_RUN_*` applies
  to every run; today `QED_CLASSES` is `S=1,M=6,L=1`, eight runs. Two warm DaemonSets run on each of
  the pool's four nodes: eight pods, 80m of CPU and 512 MiB. The quota of `qed-verify` holds 16
  pods, 24 CPU and 80 GiB. With `QED_RUN_STEPS=6`, `QED_RUN_MEMORY=20Gi` and `QED_STEP_CPU=1` a run
  needs 6 pods, 6 CPU and 20 GiB, and the quota then holds, for runs: by memory
  (80 − 0.5) / 20 = 3, by CPU (24 − 0.08) / 6 = 3, by pods (16 − 8) / 6 = 1. With the pod quota
  raised to 26, (26 − 8) / 6 = 3. So three runs at once over all classes: 60 GiB of the pool's
  4 × 22.3 GiB and 18 of its 48 vCPU, about one run per node. Today's runs need 1 pod, 1 CPU and
  10 GiB, and memory holds seven of them at once. In the model, seven runs of 552 s each finish
  0.0127 pairs a second and three runs of 266 s 0.0113: about 11% less at full load, each pair in
  half the time.
- How this fits #167. #167 leases a run only while the quota has room for what one run needs, and
  takes that from one step: one pod and the larger of a step's and a `collect` Job's requests
  (`spec::run_need`). With this change a run needs `QED_RUN_STEPS` pods, `QED_RUN_MEMORY` of memory
  and `QED_RUN_STEPS` times the larger of the step and collect CPU requests; `run_need` accounts
  for the entire run. A step reserves at least the collect Job's memory. Its `room::Watched` wraps the executor and must pass `steps_at_once` through,
  or every run takes one step at a time. Before #167 is deployed, `QED_CLASSES` must hold the runs
  to three (`S=1,M=1,L=1`); after it, its room check does, and the classes can stay as they are.
- A failing run can run more steps than before (decision 3). They are sandboxed like every step and
  bounded by the same limits; only their records differ, and they say what ran.
- In a run whose steps run one after another, the order between independent steps can differ from
  before. Their places in the record do not.
- `Command` has two new fields, `scratch` and `memory`. A local run binds `scratch` writable like
  `rw` and ignores `memory`.
- Tests: `places.rs` checks the path, memory and placement waits; `kube/tests.rs` the copies'
  turns and waits, the required node and the retry after running out of memory; the pipeline's
  graph tests check that independent steps overlap, that each step waits for its inputs, which
  steps a rejection or fault skips, and that the attestation does not depend on how many steps
  ran at once.
