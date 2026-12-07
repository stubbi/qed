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
   node and serves any number of pods there. Every Job of a run keeps #165's preferred affinity to
   the node of the run's last Job, and it stays a preference: when that node is full or gone, the
   pod is placed elsewhere and waits until the run's other pods let the volume go, and a pod
   that cannot start within its Job's deadline faults the step, which is retried. Required affinity
   would leave a run's pods pending until their deadline when the node is gone, and would never make
   the autoscaler add a node. The run's memory bound below keeps a run's concurrent pods within one
   node.
6. **The executor keeps concurrent steps apart.** `KubeExecutor` holds the run's volume record only
   to read or change it, never for a Job. A step first waits for its share of the run's memory
   (`QED_RUN_MEMORY`, `QED_STEP_MEMORY` by default), then until no step of the run writes what it
   reads or writes, or reads what it writes. Copies onto the volume go one at a time, so two steps
   never copy the same file; a copy waits while a running step reads a path it would change. A step
   that waits for memory holds no path, and a step that holds paths never waits for memory, so the
   waits cannot form a cycle. The two exports write their declaration descriptions to separate
   directories (`exports/describe-challenge`, `exports/describe-solution`) so that they can run at
   once.
7. **Steps request the memory measured for them.** A step that loads the library's compiled modules
   (builds, exports, module and fresh kernels) requests `QED_STEP_MEMORY`, as before. A step that
   reads only exports requests 512 MiB plus eight times their size: 1.3 GiB for the 96 MB export
   above, 3.5 times the largest peak measured. `check:modules` requests 1 GiB. A request is at least
   `QED_STEP_MEMORY_MIN` (1 GiB) and at most `QED_STEP_MEMORY`. Setting `QED_STEP_MEMORY_MIN` to
   `QED_STEP_MEMORY` restores equal requests without a release.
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
kernel waits for the first; neither is on the chain, which stays at 266 s.

The default settings keep one step of a run at a time: this change alone does not alter what a run
asks of the cluster. The gain comes when stubbi/cloud sets `QED_RUN_STEPS` and `QED_RUN_MEMORY`
(see Consequences).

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

- A run's steps can need more of the cluster at once. Per run at most `QED_RUN_STEPS` step pods
  (each step's copy Jobs run in turn with its own Job, so it is one pod at a time per step) and at
  most `QED_RUN_MEMORY` requested by them. With the defaults (1 and `QED_STEP_MEMORY`) a run needs
  what it needed before: one pod, 10 GiB in production. A pair needs at most six steps at once, the
  export kernels and the comparator. Production takes `QED_RUN_STEPS=6`, `QED_RUN_MEMORY=20Gi` and
  `QED_CLASSES` M=3 together: 3 runs × 20 GiB = 60 GiB within the namespace's 80 GiB, and 3 × 6
  step pods with the 4 warm pods need the pod quota raised from 16 to 24. The pool's four cpx52
  nodes then hold about one such run each.
- A failing run can run more steps than before (decision 3). They are sandboxed like every step and
  bounded by the same limits; only their records differ, and they say what ran.
- In a run whose steps run one after another, the order between independent steps can differ from
  before. Their places in the record do not.
- `Command` has two new fields, `scratch` and `memory`. A local run binds `scratch` writable like
  `rw` and ignores `memory`.
- Tests: `places.rs` checks the path and memory waits; the pipeline tests check the records'
  order and that the independent steps overlap.
