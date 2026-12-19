# 0048: Replay a library image's own modules, root by root, and list on it

Status: proposed, 13 Dec 2026. Amends ADR 0021, decision 3 (a run that took a library as given
lists only on a recorded environment replay), and ADR 0005, decision 4 (the single-part rule, for
library modules). Implements stubbi/qed#158. In the plan of stubbi/qed#175 it is a bridge for the
legacy signed library image until step 61 replaces it with sealed package checks: it does now, for
the one pinned image, what steps 28 (the parts check) and 34 (replay batches) do for registry
packages, and step 44 supersedes its listing rule. Amended 14 Dec 2026: a root's steps that use
all of the step memory run once more with 16 GiB (decisions 2 and 6); a root's record names its
attempt (decision 3); a run cut off by a worker that stopped, or by no room for that retry, uses
no attempt of its root, up to a cap of its own, and a root reads lean4lean's error lines as it
reads qed-leanchecker's (decision 4). Amended again 14 Dec 2026: a root's kernel steps mount the
root's empty `scratch` directory (decision 2), under `RULES` 3 (decision 3). Amended 15 Dec 2026:
a root's step that the cluster's runtime ended with exit code 128 runs again as after a memory
kill (decision 2), under `RULES` 4 (decision 3). Amended 19 Dec 2026: a root's steps ask for the
memory of its attempt, 10, 16 and 20 GiB by default, and a shared step no longer falls back to one
process per target (decision 2); a root of several targets that runs out of memory or time is split
into halves (decision 8); a root stuck on a fault no longer stops the other roots (decision 4); up
to `QED_LIBRARY_REPLAY_RUNS` roots run at once, waits for room back off, and a replay in which no
root ends for six hours no longer holds the queue (decisions 7 and 9); the status shows each root's
step evidence and the worker's plan (decision 10). All under `RULES` 5 (decision 3). Amended again
19 Dec 2026: both counted kernels leave out of a module's replay a theorem its imports have the
same and refuse any other name its imports have, and lean4lean moves to `8a3735a`
(stubbi/qed#176, stubbi/qed#298). Their binaries change, so `kernels_sha256` changes and the image
is replayed again in full under the new key (decision 3, "What the replay takes as given").
Amended a third time 19 Dec 2026: a root stuck for want of memory gets one attempt more when the
most memory an attempt may have rises above what its last attempt had (decisions 4 and 11). Under
`RULES` 5: no verdict changes, and the key stays.

## Context

Since ADR 0021, a run in `v4.33.1-fc-9097e2f9` replays only its own modules and takes the
library's compiled modules as given. It is judged with no counted kernel and lists nothing until
QED records a passing replay of that library image, by the same kernels, that the run's
attestation names. Nothing could produce that record (#158): `qed-verify env-replay` reads an
environment file, runs neither `qed-modcheck` nor the single-part check, records no image or
kernel profile, and the environment's row keeps one result. 66,260 Left to Solve proofs are being
verified in that environment.

Measured on the pinned image (`ghcr.io/stubbi/qed-env@sha256:ab24a654…`): its one layer listed as
it streamed, and its `.olean` parts unpacked and read with this change's `qed-modcheck`:

| | |
| --- | --- |
| Modules in `lib/lean` | 10,877: Mathlib 8,312, Formal Conjectures 1,901 (+267 `FormalConjecturesForMathlib`, +19 `FormalConjecturesUtil`), Batteries 192, Aesop 132, Qq 14, Plausible 13, ProofWidgets 13, ImportGraph 10, LeanSearchClient 4 |
| Compiled bytes | 1.95 GB of `.olean`, 5.97 GB with `.olean.server` and `.olean.private` |
| Modules in parts | all 10,877: each has `.olean`, `.olean.server`, `.olean.private`, `.ir`, `.ir.sig` |
| Modules with modules under them | 168; `Mathlib` has 8,311, `Mathlib.Tactic` 360, `FormalConjecturesForMathlib` 266, `Batteries` 191, `Aesop` 131 |
| Of those, the largest that declares something | `Mathlib.Topology.Order`, 43 under it, 355 constants; the five above have no constant |
| Constants in the modules' last parts | 612,940: Mathlib 569,995, Formal Conjectures with its two helper libraries 23,565, Batteries 10,150, Aesop 6,504, the rest 2,726 |
| `qed-modcheck --report` on all 10,877 modules | accepts every one: three `.olean` parts each, and each first part says it is of the module system; 18.5 s natively in 37 processes of 300 modules |

Three facts follow.

1. **Every library module is a module of the module system.** The run's rule, a module in parts
   faults (ADR 0005, decision 4), would fault every root. Lean v4.33.1's import
   (`readModuleDataPartsOfMod`, `Lean/Environment.lean`) reads `.olean.server` and
   `.olean.private` only when the first part says the module is of the module system, and then
   needs both; QED's kernels (`replayFromImports`) replay the last part they find. The import
   and `qed-lean4lean` build the module's environment from its last part's imports,
   `qed-leanchecker` from its first part's. They read the same data exactly when a module has one
   part and says it is not of the module system, or three that say it is and carry the same
   imports. Lean writes every part with the module's one header (`mkModuleData`).
   `n12_split_module_parts` is a module whose parts and header disagree;
   `l12_library_parts_import_differently` is one whose parts import differently.
2. **A kernel target is a prefix.** `qed-leanchecker M` and `qed-lean4lean M` replay `M` and every
   module in `M`'s directory (ADR 0022, `QedModules.under`). No name replays `Mathlib` alone: it
   brings the 8,311 modules under it, hours of replay in one step.
3. **The step limit binds.** A step may run 30 minutes in 10 GiB. One process per module imports
   that module's closure each time: 25 to 30 s for a module that imports Formal Conjectures under
   gVisor (ADR 0026), much less for most of Mathlib.

## Decision

1. **Roots.** The worker lists the image's modules from the mounted volume and splits them, in the
   order of their names' components, into roots of at most `N` modules
   (`qed_verify::library_replay::split`). A subtree that fits is one target; consecutive targets
   share a root while they fit (`first..last`). A module with more than `N` modules under it gets a
   root `=M` of its own, which checks that `M` declares nothing, and the modules under it are split
   further. The same modules and `N` give the same roots.
2. **The checks of a run's modules, for each root** (`pipeline::run_library_root`):
   - `check:library-parts`, trusted: each module's `.olean` is a regular file, and it has either no
     other part or all four (`.olean.server`, `.olean.private`, `.ir`, `.ir.sig`). Anything else
     is a fault.
   - `check:modules`: `qed-modcheck --report` on every module of the root. It refuses, as before, a
     module whose names and constants disagree in any part (n18, n19), and now also a module whose
     first part's header disagrees with its parts (n12): one part must say it is not of the module
     system, three must say they are, and every part must carry the first part's header, its
     `isModule` and its imports. It reads the first part alone before the others, since
     Lean's reader trusts the layout of parts read together. It writes one line per module: its
     parts, its header, the constants of its last part. The trusted side checks that the report
     names exactly the root's modules, agrees with the files, and, for `=M`, that `M` has no
     constant. A refusal (`a module's …` on its output, exit 1) is a rejection; exit 1 without
     one, or a report that disagrees, is a fault.
   - Every counted module kernel on the root's targets: one process per target (`per-module`), or
     every target in one process with one import (`shared`, ADR 0026, same verdicts). A kernel
     step rejects only on a verdict its log shows (decision 4). Each kernel step, and its
     fallback, also mounts the root's empty `scratch` directory read-only. A root's lean path is
     all the image's, and the Kubernetes executor runs a step in the run directory that one of
     its paths names (`kube::spec::run_dir`). Without the mount every kernel step of the replay
     of v4.33.1-fc-9097e2f9 faulted before it ran: "the step names no path under
     /var/lib/qed/work" (14 Dec 2026). Local runs have no such check, so the roots had passed
     there.
   - `check:modules` and each kernel step ask for the memory of the root's attempt
     (`QED_LIBRARY_REPLAY_MEMORY`, one to three amounts, by default `10Gi,16Gi,20Gi` for the
     first, second and third attempt; a shorter list repeats its last amount), bounded by the
     run's memory and at least `QED_STEP_MEMORY_MIN`. The worker refuses to start with an amount above
     `QED_RUN_MEMORY`: a root's steps share a run's volume on one node. A step that runs out of
     its memory is a fault, and the root's next attempt asks for more. So is a step that ends
     with exit code 128, no signal, and no reason but `Error` (`local::RUNTIME_ERROR_EXIT`):
     runsc 20261012.0, which the cluster runs under the systemd cgroup driver, reports a memory
     kill so, without `OOMKilled` (google/gvisor#14905). The step's record says it ended with 128,
     never that it ran out of memory. A kernel step in `shared` mode does not fall back to one
     process per target (ADR 0026): within the 30 minutes left of the step that fallback could not
     replay a root of 64 Formal Conjectures modules at 25 to 30 s each under gVisor, and it was
     judged without its log. A root of several targets is split instead (decision 8).

     From 14 to 19 Dec 2026 a step used all of the step memory (10 GiB) before it ran once more
     with 16 GiB within the same attempt, and a shared step then fell back. Root
     `FormalConjectures.ErdosProblems.«184»..FormalConjectures.ErdosProblems.«246»` (57 modules)
     ended with 128 at 16 GiB on each of its three attempts (15 Dec 2026). Measured on 19 Dec 2026
     on a GitHub runner, natively, without gVisor, with the production verifier image 2d769da4 and
     environment image ab24a654 (branch `bench/fc-replay-memory`, run 50412326087): every module
     of that root but `«231»` peaks at 5.7 to 6.2 GiB of resident memory, mostly the mapped
     imports, in about 2.4 s; `«231»` peaks at 13.17 GiB in qed-leanchecker (76 s) and 12.80 GiB
     in qed-lean4lean (69 s), and both exit 0. One shared process for all 57 modules peaks at
     13.16 GiB (qed-leanchecker, 105 s) and 12.80 GiB (qed-lean4lean, 106 s). Under runsc the
     same work went past 16 GiB, so gVisor adds more than 3 GiB here. 20 GiB, the run's memory in
     production, fits one cpx52 node (22.3 GiB allocatable); the LimitRange of qed-verify allows
     it from stubbi/cloud's change of 19 Dec 2026. Whether 20 GiB is enough under gVisor is not
     measured yet; a root that still runs out at 20 GiB is split, and only `«231»`'s own root can
     then be stuck. The kernels' commands and binaries stay as they are.
3. **Binding.** A replay is keyed by the image's digest and `kernels_sha256`, the SHA-256 of
   `qed.library-replay-kernels/v1`: the profile's name, the toolchain and its Lean hash, the
   SHA-256 of `qed-modcheck`, each counted module kernel's descriptor (name, family, version,
   `from`, command) with the SHA-256 of its binary, and the version of QED's own rules that judge
   a root (`library_replay::RULES`: the listing and split of the modules, the parts check, the
   reading of `qed-modcheck`'s report with the `=M` rule, and the steps of a root with what they
   mount and the classifiers that judge them). A change to those rules that can change a root's
   verdict raises the version. Version 2 reads lean4lean's lines (decision 4). Version 3 gives
   each kernel step its `scratch` mount (decision 2). Under version 2 a root faulted on each of
   its three attempts, which ends the replay under that key for good, so the fix needs a new key
   for the image to be replayed again. Version 4 runs a step that ended with exit code 128 again
   as after a memory kill (decision 2). Under version 3 the runtime ended the kernel step of root
   `FormalConjectures.ErdosProblems.«184»..`, which holds «231», with 128 on each of its three
   attempts, and the replay ended there for good (15 Dec 2026). Version 5 asks for each attempt's
   memory, drops the shared fallback (decision 2) and splits roots (decision 8); under version 4
   the same root ended with 128 at 16 GiB on each attempt. A row of `library_replays` is one
   root: image, kernels, root, the SHA-256 of its modules. Running a root again with the same key
   reuses the row. Its record, `qed.library-replay/v3`, is in the blob store under its SHA-256. It
   names the attempt it ends, how many runs of the root were cut off before it (decision 4), and
   the memory its steps asked for (`memory_bytes`), so a sealed set shows how each root passed.
   The memory amounts are not part of the key: they decide how much a step may use, never what a
   step that ends decides.
4. **States.** A root ends `pass`, `fail` or `fault`. A pass or a fail is final (a trigger refuses
   changes), so a root fails only on a verdict its log shows (`pipeline::library_replay`):
   `qed-modcheck`'s refusal, or, from a kernel that exits 1, a `(kernel)` error other than the
   errors about the kernel's own resources (`deterministic timeout`, `excessive memory
   consumption`, `deep recursion detected`, `interrupted`), the import refusing a name declared
   twice, or the replay's check of an inductive type's constructors and recursors.
   qed-leanchecker prints the kernel's error at the start of a line. lean4lean prints it after the
   declaration, `at <declaration>: (kernel) …`, under `lean4lean found a problem in M:`, and the
   error is read from the first `: (kernel) ` of any line: Lean prints a newline of a name inside
   `«…»`, so the error can start a line of its own. There a stop is the whole message, and
   lean4lean's own stops count too: `deep recursion: <loop>` and `lean4lean does not support
   '<reduction>' reduction`. Any other kernel error is a verdict. A line that is a verdict in
   either reading is a verdict, and a verdict on any line of the step wins over a stop. Lean's programs also exit 1
   on an uncaught exception that is no verdict, such as a file they could not read under memory
   pressure (ADR 0026) or a module they could not find. That, and every other ending without a
   verdict, is a fault. Only the first 256 KiB of a step's log are read, so a verdict past them is
   a fault too.

   Reading the log is acceptable here, where it is not for a run (ADR 0050). A root's modules are
   those of the library image that stubbi/cloud pins by digest and the worker lists itself, not a
   submission's. The log only chooses between a fail and a fault, which both leave the image
   without a set; a pass needs exit 0. The ways a log can mislead still apply, and each gives a
   fault or a fail, never a pass. A name's text, newline or kernel text, cannot hide lean4lean's
   verdict, since every line is read; it can make a stop read as a verdict: a fail, whose way
   back is a new key, as below. The log can still lose a verdict, and the step is then a fault:
   qed-leanchecker rethrows the kernel's error, and Lean's runtime prints an uncaught exception
   only up to its first NUL byte, so a NUL in a declaration's name can cut the message off
   (lean4lean prints its errors whole); in the cluster the log is read back from the pod and may
   lack its start after a rotation (`log_incomplete`); a verdict past the first 256 KiB is not
   read; a chunk of standard output inside `: (kernel) `, or right after it and starting with the
   text of a stop, would hide it; and a step that fell back to one process per module (ADR 0026,
   `shared` mode) is judged without its log, so a rejection found by the fallback reads as a
   fault.

   A fault is tried again after a backoff, three attempts in all, and then stays, unless it is
   given one more for more memory (decision 11). A root the cluster had no room for waits without
   using an attempt. A run of a root can also be cut off without a record for a reason outside
   the root, an interruption:
   - its worker is told to stop (a deploy, SIGTERM) and puts the root back;
   - its worker is killed, and the next takes the root over when the lease runs out, or, if the
     next replays the image under other kernels, puts the root back, so that the reaper frees
     the run's Jobs and volume and a return to those kernels runs the root on the same attempt;
   - the cluster has no room for a step's retry with more memory than it asked for, which the
     root would meet again on its next run. Since 19 Dec 2026 a root's step asks for its attempt's
     memory from the start (decision 2). When no node has the memory for a step that asks for
     more than the step memory (the scheduler says `Insufficient memory`), the wait is such an
     interruption, since no node may ever have that much free; once the root's interruptions are
     used, the attempt ends as a fault for want of memory, with `refused_memory_bytes` and the
     refused steps in its record, and a root of several targets is split (decision 8). A quota's
     refusal, and a node's want of CPU, pods or volumes, stay waits for room, whatever the step
     asked for. A crash beside a refusal is the step's own fault, and the root is not split for
     it.

   Such a run says nothing about the root, so the first 40 interruptions of a root use no attempt
   (`db::library_replay::MAX_INTERRUPTIONS`). Once they are used, a takeover or a refused retry
   uses an attempt, and a root whose worker stops on its last attempt ends as a fault. A stop the
   worker was told of, or saw under other kernels, never uses an attempt, and still counts. A root
   that itself stops the worker therefore ends in a recorded fault after 43 runs. Each of those
   runs ends in a worker restart, and each restart abandons the worker's other runs: the other
   roots it runs, each an interruption of its own, and its verify jobs. From stubbi/qed#310 on, a
   verify job's lost lease is an interruption too and uses no attempt for the job's first 20
   (`db::jobs::MAX_INTERRUPTIONS`), and letting a held job go never uses one.

   The cap is a backstop for worker restarts, whose cause is not known yet. Restarts did not end
   the replays of 13 to 15 Dec 2026. Under `RULES` 1 and 2 every kernel step of a root faulted
   before it ran, as it named no path in the run (decision 2). Under `RULES` 3 the runtime ended
   one root's kernel step with exit code 128 on each attempt (decision 2). From 07:43 to 10:14 on
   14 Dec 2026 seven worker processes started, one every 21.5 minutes, with gaps of 12 to 20
   minutes. If restarts come at random at a mean interval `m`, a run of `d` minutes is cut off with
   probability `1 - exp(-d / m)`, and a root ends as a fault after 43 cut-off runs in a row. At one
   restart every 21.5 minutes a 26-minute Formal Conjectures root reaches the cap about once in 4
   million, and root 18, about 50 minutes with its 16 GiB retry, 1 time in 83. At one every 16
   minutes root 18 reaches it 1 time in 7. So a replay with roots of that length waits for the
   restarts' cause to be fixed, and runs with `shared` roots of a few minutes (decision 6).

   A failed root stops the replay: no run in the image can list, no other root runs, and the job
   loops leave it no room. A root that faulted on each of its attempts, and is neither split
   (decision 8) nor given one more (decision 11), is stuck: no set can cover the plan without it
   under this key, so the held verify jobs run without one (decision 7). Since 19 Dec 2026 the
   other roots still run, so that one pass finds every root that does not pass instead of one per
   key; before, the replay ended there. Its rows stay, and a later plan whose roots coincide
   (another `N` or mode) reuses them.

   Each wait for room since a root's last record doubles the one before, from a minute up to 15
   minutes (`db::library_replay::MAX_ROOM_WAIT_SECS`), and the record starts the waits again. A
   wait at the step memory uses no attempt however often it comes: a full cluster says nothing
   about the root, and turning waits into faults would let a busy day make a root stuck for good.
   What bounds the cost of waiting is decision 7: a replay in which no root ends for six hours
   holds no job, and holds room only for the roots that run (decision 9).

   A root that failed wrongly, by a fault in a kernel, in `qed-modcheck` or in QED's own rules,
   keeps its row and its record, which show what ran. No command changes a root's verdict or runs
   the root again under the same key: a person may change code and configuration, never a verdict
   (AGENTS.md, principle 3). The way back is a new key. A pull request fixes the cause in a
   counted kernel, in `qed-modcheck`, in a counted kernel's descriptor, or in QED's rules, whose
   version it raises. The images built from it give a new `kernels_sha256`, and the worker
   replays every root of the image under that key and seals a new set if they pass. A fix that
   closes a hole in QED's rules raises the version too, so runs stop naming a set sealed under the
   old rules until the new replay is sealed.
5. **The set.** Once passing roots cover every module of the image and no root failed, the worker
   seals a set (`library_replay_sets`, `qed.library-replay-set/v1`): the image, the kernels and
   their binaries, the module list's SHA-256 and each passing root's record. Every later run in
   that image names the first such set in its attestation (`library_replay`). The listing gate
   (`listing::names_library_replay`) counts the run's kernels only when the set names the run's
   image and kernel profile and every counted module kernel that accepted the run has the binary
   the set names. When the run is recorded, `db::library_replay::set_holds` checks again that the
   database holds that set and no root of the replay failed.
6. **Off until asked.** `QED_LIBRARY_REPLAY` is off. Set to
   `<environment>:<image-sha256>:<per-module|shared>:<modules-per-root>`, it replays that one
   admitted image, up to `QED_LIBRARY_REPLAY_RUNS` roots at a time (decision 9), each as a run of
   its own: step pods under gVisor in `qed-verify`, with the step limit and the run memory of a
   run, and the memory of the root's attempt (decision 2). While roots can run the job loops lease
   that many runs fewer, so the replay does not wait behind the verification queue. Naming the digest
   keeps a newly admitted image from being replayed before stubbi/cloud asks for it. Runs name a
   sealed set whether or not the setting is on.
7. **The queue waits for the replay.** While the replay is pending (roots are left, none failed or
   is stuck, no set is sealed, and a root ended within the last six hours), a
   verify job whose run would take its compiled modules from the image is put back before its run
   begins, without using an attempt (`db::library_replay::hold_job`). A run there would name no
   replay and list nothing, and would have to run again to list. The job and its queued candidate
   say why. When the set is sealed, a root fails or is stuck (decision 4), or the replay stalls
   (no root ended with a record for six hours since the last did, since the first row of the plan
   was written, and since the worker's loop began or last wrote a record), the worker makes those
   jobs due at once (`release_holds`). The clock reads the rows of the plan's roots and of the
   roots split into them, not another plan's under the same key; a `fail` of any plan under the
   key stops the replay, since `seal` refuses a set while one exists. A worker whose loop begins
   while the plan is in use (a worker wrote it within ten minutes under the same mode and bound,
   as before a restart or a release) goes on with the clock that plan shows: the last root that
   ended, or its first row. Only after a longer stop, or under a new plan, does the clock begin at
   the worker's start; otherwise each release would give a replay in which no root ends six more
   hours of held jobs. A stalled replay
   goes on, and holds jobs again once a root ends. A held job is claimed again after six hours at
   most and held again while the replay is pending. A worker that runs no replay of its
   environment lets it go when it starts. Jobs of other environments run as before.
8. **A root that runs out of memory or time is split** (19 Dec 2026). A root of several targets is
   replaced in the plan by its two halves (`library_replay::halves`) when its last attempt faulted
   only for want of memory or time (every step that faulted ran out of memory, ended with exit
   code 128, or reached its time limit, and none rejected; `RootEvidence::resource_fault`), and
   it has no attempt left, its steps already had the most an attempt may have, or a step reached
   its time limit, which more memory does not lift. The halves are its targets in order, cut where
   the two sides hold the nearest to half of its modules, each named as `split` names a root. The
   split is recorded once (`library_replay_splits`, `migrations/0435_library_replay_resilience.sql`);
   the worker computes the halves again from the root (`library_replay::expand`), and a half may
   be split in turn. The split root's row stays a fault. Only a fail stands in the way of a set,
   so passing halves cover its modules, and every module still needs exit 0 from both counted
   kernels under the same key. A root of one target is never split: a kernel target is a prefix
   (ADR 0022), so no name replays part of its modules. It is stuck after its three attempts, with
   why (`its one module cannot be split`). For the root of 15 Dec 2026 the split does not help
   `«231»` itself, which needs its memory alone, but its 56 other modules pass in their halves at
   their first attempt instead of running again with it.
9. **Roots run side by side** (19 Dec 2026). `QED_LIBRARY_REPLAY_RUNS` (1 by default, at most 32)
   roots run at once, each a task of the replay loop with a run of its own, the same attempts,
   interruptions and splits as one root alone, and a run's room each. The loop claims while fewer
   rows run under a lease than that many, counting its own tasks too, so one worker never runs
   more. The job loops leave the replay one run of room for each root that runs or could run now
   (no row yet, waiting for room, or a fault past its backoff), up to that many; none while every
   root left waits out a fault's backoff, and none once a set is sealed or a root failed. While
   no root ended for six hours (the stall clock of decision 7), stuck or not, only the roots that
   run hold room, so a root that waits for a node with its memory free does not hold the queue's
   room for every environment. A root this
   worker's task still runs is not claimed again by it, though its lease ran out. A panic in a
   root's task goes on up the replay loop, which stops the worker as a panic in any of its loops
   does; the task's lease renewal ends with it, and the next worker takes the root over once the
   lease runs out. At one
   root at a time the replay of the pinned image takes 16 to 38 hours; with `k` roots at once it
   takes about `1/k` of that, while `k` runs' room is held back from the queue. A `k` at or above
   the runs the namespace's ResourceQuota admits leaves verify jobs of other environments no room
   until the set is sealed, and roots past the quota wait for room. Production raises the quota
   with `k`: the cluster autoscaler adds up to 16 cpx52 nodes. On stop the loop claims nothing more and waits for its roots, which a cancel puts back.
10. **The status says where the replay stands** (19 Dec 2026). The worker writes its plan for the
    image on each pass of its loop (`library_replay_plans`): the state (`pending`, `stalled`,
    `stuck`, `failed`, `sealed`), the roots after splits, how many were split and are left, the
    stuck roots with why, the runs at once, the memory of each attempt, when the replay started
    and when a root last ended. `GET /api/v1/status` shows it with the verify jobs held for the
    replay and, for each root that has not passed, its module count, waits for room, when it may
    run again, whether it was split or is stuck, and what its last record says of each step that
    ran: verdict, exit code and signal, wall time, the peak memory where the executor measured it,
    what ended a fault (memory, exit 128, time), and for each run in the cluster its memory limit
    and how its container ended (`library_replay::RootEvidence`). No log, path, node or URL is
    shown. The gauges `qed_library_replay_stuck{environment,root}` and
    `qed_library_replay_pending_seconds{environment}` say the same to the alerts.
11. **A root stuck for want of memory runs again when an attempt may have more** (19 Dec 2026).
    The memory of each attempt is configuration (`QED_LIBRARY_REPLAY_MEMORY`), not part of the key,
    so before this a root of one target that ran out of 20 GiB stayed stuck under the key even after
    the configuration gave an attempt more; the way back was a new key and a replay of the whole
    image. Now, when a stuck root's last attempt faulted only for want of memory (out of memory,
    exit code 128, or no room for the memory it asked for; never a time limit, never a rejection:
    `RootEvidence::resource_fault`) with less memory than the most an attempt may now have, the
    worker gives it one attempt more (`db::library_replay::reopen`, column `reopened`,
    `migrations/0443_library_replay_reopened.sql`). The attempt asks for the most, and runs with
    the same kernels, rules and modules under the same key. The row stays a fault until the root
    is claimed, and keeps its record. Only a worker whose attempts may have more than the attempt
    that made the root stuck claims the extra attempt (`reopened_from_bytes`,
    `db::library_replay::claim`), so a worker still under the old setting cannot use it up at the
    old memory, which would let a new worker give it another, and so on. Such a worker, as after
    the setting was lowered again, lists the root as stuck, waiting for an attempt with more than
    that memory: it holds no verify jobs and keeps no room for it. A root that faults again is
    stuck again, with its attempts counted (`faulted on each of its 4 attempts`). If that attempt
    too faulted only for want of memory, the next rise of the most gives it one more: one attempt
    per rise, so the configuration cannot make a root run without end. If it faulted otherwise,
    or its record has no steps (an error on QED's own side, or a run abandoned after its
    interruptions: `RootEvidence::of`), no rise reopens it, and its way back is a new key. A root
    of several targets is split as before (decision 8), its halves first.

    Since each rise gives exactly one attempt, a rise is made only once whatever made the root
    fault is fixed. For the roots below that means: the nodes' `vm.max_map_count` is raised on
    every qed-lean node first, and the memory after; a rise before then spends the attempt on the
    same fault. The rise needs no more than the root uses: `QED_LIBRARY_REPLAY_MEMORY`'s last
    amount above 20 GiB, within `QED_RUN_MEMORY` and the LimitRange of `qed-verify`, which rise
    with it.

    This changes no verdict. A fault is no verdict (decision 4), so running a faulted root again is
    what its first three attempts already did; a pass still needs exit 0 from both counted kernels
    on every module, under the key, and a fail still stops the replay. A failed root is never
    reopened: its way back stays a new key. `RULES` stays 5, as the records' meaning is unchanged.

    The roots of 19 Dec 2026 that held `FormalConjectures.ErdosProblems.«231»` ended with exit code
    128 at 10, 16 and 20 GiB, each kernel after the same 163 to 213 s, and the cluster reported no
    memory kill. A runner with the production runsc build and flags, where the host allows a
    process 1,048,576 memory maps (`vm.max_map_count`), replayed `«184»..«246»` under
    qed-leanchecker, and `«214»..«231»` and `«231»` alone under both kernels, each with at most
    7.8 GiB of anonymous and sentry memory (13.6 GiB with page cache). At the kernel's default of
    65,530, the sandbox of qed-leanchecker died near the end of `«231»` on each try, alone and in
    `«224»..«231»`, while qed-leanchecker without gVisor passed with 56,549 maps:
    runsc's sentry maps each file the sandbox maps again, and needed about 72,000. More memory does
    not lift that limit; the node's setting does (stubbi/cloud).

## What the replay takes as given

The toolchain's compiled modules (`Init`, `Std`, `Lean`, `Lake`), from the checksum-pinned release,
as every profile does; Lean's reader of compiled files; and what no kernel checks in any profile,
such as environment extensions. A `=M` root replays nothing: `M` has no constant for a kernel to
check. What a kernel's replay of `M` adds besides is the import of `M`'s closure, which refuses one
name declared twice across it; every run that imports `M` does that import in its own kernel step.

A module may declare a name its imports have. Under the module system Lean realizes an equation or
congruence lemma again where the imported one is private: in the pinned image eight Mathlib
modules redeclare such a theorem from their imports, `Quotient.lift.congr_simp` (from
`Std.Data.ExtDHashMap.Lemmas`) in six of them, each the same in type and value (measured over all
13,362 modules of the image on 19 Dec 2026; none in Formal Conjectures, Batteries or Aesop). The
lean4lean build `61ff34d` refused those eight modules with `(kernel) constant has already been
declared`, which this replay reads as a verdict, so no set could have been sealed under its key.
Lean's replay accepted them, and would equally have skipped a redeclared theorem with any other
proof. Since 19 Dec 2026 both counted kernels leave out a theorem whose imported constant is the
same theorem, value included, and fail the module on any other name its imports have. The left-out
copy equals one that the root of its own module checked, or the toolchain's.

A module of the module system has a public part (`.olean`) beside its private part. The counted
kernels replay the private part, and every Lean process QED runs reads its imports at the private
level: Lean's import gives the kernel the private constants (`Environment.checked` is
`base.private`, `Lean/Environment.lean`), and a run's own modules are never of the module system
(they would be in parts). The public part decides what a module-system importer may see while it
elaborates; no kernel check in QED reads it.

## Consequences

- With `per-module` and 48 modules per root, the pinned image has 260 roots: five `=M` roots
  (`Mathlib`, `Mathlib.Tactic`, `Batteries`, `Aesop`, `FormalConjecturesForMathlib`), 48 roots of
  Formal Conjectures, 4,789 kernel targets. A bound under 44 makes `Mathlib.Topology.Order` a
  `=M` root that declares something, which faults, and no set is sealed.
- Estimated from the measurements above (not run): 260 `check:modules` steps and 510 kernel
  steps. Per kernel, about 2,200 Formal Conjectures processes at 16 to 33 s (an import of most of
  Mathlib, 15 to 30 s with one library directory, and a replay of 1 to 3 s) and 2,600 Mathlib
  targets at 3 to 10 s each plus 1 to 3 s per module: 14 to 35 hours. The two kernels of a root
  run at once on one node, so the replay holds one run's room, most of a cpx52, for 16 to 38
  hours: 16 to 38 cpx52-hours, €2 to €6. `shared` with 300 modules per root (45 roots) would take
  4 to 10 hours, once ADR 0026's memory qualification has passed for it.
- The room is small. The `qed-verify` quota of 81Gi at `QED_RUN_MEMORY` 20Gi admits about three
  runs at once (stubbi/cloud `deploy/apps/qed/worker.yaml`), and the replay takes one of them.
  The 66,260 Left to Solve pairs being verified in the library environment pause for the 16 to
  38 hours of the replay (decision 7). The other two runs' room serves jobs of other
  environments, and is idle when there are none. A pair that ran during the replay would name no
  set and run again to list; held, it runs once, after the set is sealed, and lists. Running
  several roots at once (decision 9) shortens the pause in proportion, once the quota has room
  for them.
- A run recorded before the set exists names none and stays unlisted. Its listing needs a
  re-verification after the set is sealed. The worker does not queue those runs again by itself
  when the set is sealed (considered 19 Dec 2026). A verification batch item shows the state and
  verdict of its own job and that job's latest run: running that job again would turn finished
  items back to `queued` under clients that already read them, a change to ADR 0045's contract,
  and a new job of the candidate would list in the registry but leave the item, and the
  publication that the seal decides again (`requeue_waiting`), on the old run. Which runs to
  repeat, and at what pace beside the queue, is a decision of its own. Holding the jobs (decision
  7) keeps most such runs from happening; for the rest the way is a resubmission.
- A stuck root that is given one more attempt (decision 11) makes the replay pending again, and a
  verify job in the image that no worker has claimed yet is held again from then on. The jobs
  that ran while the replay was stuck ran without a set: their runs name none and stay unlisted
  after the seal, and need a resubmission like any run recorded before the set. If no root ended
  in the six hours before, the replay reads `stalled`, not `pending`, and holds nothing until the
  reopened root ends with a record (decision 7).
- Any change to a counted kernel binary, to `qed-modcheck`, to a counted kernel's descriptor or to
  the profile's name is a new replay of the whole image, and the queue in the image waits for it
  (decision 7). A run recorded meanwhile, such as the daily sample sweep's re-run of a listed
  theorem, counts no kernel and lists nothing new. It takes no listing away either: like a fault,
  a run that counts no kernel only because it names no replay QED holds for its kernels does not
  replace a theorem whose status rests on counted kernels (verified, conditional, open;
  `db::record::upsert_theorem`). It does replace an unlisted one.
- `qed-modcheck`'s new refusal applies to runs too. Where module kernels count, a run's module in
  parts faults before the check, as before. Where fresh kernels count (the core v4.33.1
  environment), `n14_parts_written_during_build` is now refused at `check:modules` instead of by
  the kernels: still a failure, decided by another step. A run that left stale parts beside a
  module rebuilt without the module system would now fail there; QED builds every run from a
  checkout that holds no compiled file, so only a build that writes such files itself does that.
- ADR 0021's decision 4 stays: a library environment gets no environment sweep. Lifting it once a
  set is sealed is a separate decision.
- `qed-verify env-replay` and `record-env-replay` stay for core environments; nothing reads the
  environment row's `profile.replay` for listing.
