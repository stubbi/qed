# 0030: Library runs in the cluster

Status: proposed, 7 Dec 2026. Runs the builds whose records ADR 0028 decides; ADR 0031 decides how
their modules reach steps and users. Builds on ADR 0015, 0024, 0025 (decision 1) and #167 (its
ADR 0029, waiting for room, cited at 68fc375 until it merges). The order of work is #175.

## Context

- **One worker.** `qed-worker` is one replica, replaced with `Recreate` and "never doubled"
  (stubbi/cloud `deploy/apps/qed/worker.yaml:6-7, 34-35`, ADR 0015). Its `serve` also enqueues the
  declared projects and runs the metrics loop, the trust loop and housekeeping: `release_expired`
  over every job, `sweep::schedule` and the reaper (`crates/qed-worker/src/service.rs:46-82`,
  `app.rs:474-516`). A stopping or lost worker ends or retries its runs (`release_held`,
  `crates/qed-core/src/db/jobs.rs:640`; `release_expired`, `:363`), and the room loop counts every
  running `verify` job (`claim_within`, `note_room`, `end_held_waits`, `current_hold`).
- **The executor** copies each writable mount back to the worker (`kube/mod.rs:517-565`), at most
  4 GiB into a 20 GiB emptyDir (`worker.yaml:174-178`); Mathlib's build tree is 6.5 GB. Job names
  come from an in-memory sequence (`mod.rs:543`), a finished Job is deleted after 600 s (`:99`),
  and Jobs have `backoffLimit: 0` (`spec.rs:174`).
- **Budgets on the app nodes**, shared with ScienceHub. The `qed` namespace may use 5 GiB of memory
  (`namespaces.yaml:46-47`); QED uses 4,928 MiB (web 2 × 256, worker 1,536, signer 64, database
  2 × (1,024 + 384)), 5,056 MiB with the migration Job. `qed_worker` may open 30 connections: `serve`
  8 and two one-off commands 16; the three logins hold 83 of the 85 that `max_connections` 100
  leaves (`db.yaml:91-103`).

## Decision

1. **Library runs are a job kind of their own**, `library`, with subject kind `package`. A run
   stays on one node with one volume (ADR 0024, decision 5). Its steps, each a Job on the Lean pool
   unless marked trusted:
   - `fetch:source` clones the commit, with egress to its Git host only, and outputs the SHA-256 of
     every tracked file.
   - `fetch-js` then `build:js`, for ProofWidgets: a checksum-pinned Node.js and the lockfile's npm
     packages by integrity, from `nodejs.org` and `registry.npmjs.org` only; then the build, with no
     network and lifecycle scripts off, as ADR 0019's recipe does.
   - `stage:dependencies`: `collect` Jobs copy each dependency's recorded files, checked by SHA-256,
     and write each output's `.hash` from the manifest; Lake writes a missing one for every output
     it reads (`src/lake/Lake/Build/Module.lean:877-893`), and dependencies are read-only.
   - `build:package`: `lake --no-cache build` with no network, only the package's tree writable;
     the next one resumes where the step limit stopped it; the last must pass `lake --no-build build`.
   - `seal:hash`, `seal:upload` and `check:uploads` (point 7); `check:modules` and the kernel
     batches (ADR 0028, section 3); `record` (trusted).
2. **The library worker.** `qed-worker library` leases `library` jobs only and drives their runs,
   and does nothing else. `serve` keeps every other task; its `release_expired`, sweeps and reaper
   skip `library` jobs and their volumes, whose expired leases the library worker takes over by
   adoption (point 5). Each is one replica with `Recreate`, so ADR 0015's rule holds for each.
   - It runs in `qed`: it needs the database URL and the artifacts key, and `qed-library` admits
     only the pinned verifier, under gVisor, with no Secret. Its class is `qed` (-100, never
     preempting): on the app nodes the scheduler evicts QED's pods before ScienceHub's, and a QED pod
     that does not fit waits (`cluster.yaml:20-23`).
   - Memory: 512 MiB, since it reads every list in pages (point 7). `qed`'s memory quota rises from
     5 GiB to 6 GiB (5,568 MiB with the migration Job).
   - Database: it shares the login `qed_worker` with a pool of 4, so its 30 connections cover
     `serve` 8, the library worker 4 and two one-off commands 16. The logins' total stays 83.
   - stubbi/cloud guarantees changed, each named in its pull request: `docs/guarantees.md` lines 48
     (QED's holds), 53 (the step Jobs' class), 56 (the Secrets of each component) and 58 (the
     logins and their limits).
3. **Namespace and classes.** Library Jobs run in `qed-library`, with its own quota, LimitRange, a
   Role for the library worker, default-deny policies, and egress for `fetch`, `fetch-js`, `collect`
   and `seal` only. A quota scoped by PriorityClass matches pods only (Kubernetes v1.36.0
   `core/v1/types.go:7813-7814`); in `qed-verify` library Jobs and claims would count against the
   users'. A PriorityClass's value and `preemptionPolicy` cannot change
   (`pkg/apis/scheduling/validation/validation.go:66-67`), so two are added: `qed-library` at -5,
   `Never`, above the autoscaler's cutoff of -10, and `qed-step` at -1, `PreemptLowerPriority`, for
   user steps and their `collect` Jobs. `qed-verify` stays for the warm DaemonSets.
4. **The lease gate.** Each library Job, restarts included, starts only while no user job is queued
   and, when the last hour had at least 10 user pod starts, their median wait for the pod (ADR 0025,
   decision 1) is under 10 s, a threshold set here. With fewer starts only the queue counts, so one
   slow start in a quiet hour does not close the gate. A user step therefore waits at most for one
   preemption and its grace period.
5. **Adoption.** A library run's step, volume claim, Jobs, uploads and finished batches live in the
   database. A stopping library worker leaves its Jobs and labelled volume; the next adopts the run
   at its step, raises its fencing token (ADR 0028, section 5), reads the exit code of any Job that
   finished meanwhile, and deletes a Job only after reading it; library Jobs have no TTL. A run
   adopted three times after an unclean end faults. A pod ended with `DisruptionTarget`, reason
   `PreemptionByScheduler` (`core/v1/types.go:3534`, `:3573`), or waiting for room starts again as a
   new Job on the same volume, using no attempt. #167's abandonment, reaper, ten-minute rule and
   refused-time bound do not apply to library runs.
6. **Fencing outside the database.** Only the database can check a token, so:
   - Each Job is created only after a fenced database write that names it, and its name is
     deterministic from run, step and attempt. Two drivers that create the same Job collide with
     `AlreadyExists`, and the one that loses adopts the Job. The same write records the tool table of
     the Job's verifier image digest, which ADR 0028, section 4 reads.
   - Each pod carries the run's token as a label. A Deployment can start a new worker while the old
     one still runs on an unreachable node (`worker.yaml:21, 34-35`), so a driver does not start
     `seal:hash` while any pod of the run with an older token exists: it deletes them and waits
     until they are gone. No step after the seal mounts the tree writable.
   - Uploads go under a staging prefix that names the token, and only a fenced write copies them into
     `sha256/`. A copy by a stale driver can only put bytes under their own SHA-256.
7. **Outputs stay on the volume.** A library step's outputs are not copied back to the worker; they
   reach the bucket only through Jobs on the Lean pool, and every list the worker takes from a
   library step streams into the database in pages of at most 10,000 entries.
   - `seal:hash` runs only QED's code on the read-only tree and outputs each file's path, mode, size
     and SHA-256; the trusted side applies ADR 0028's file rules.
   - `seal:upload`: for each SHA-256 the bucket lacks, the worker issues one pre-signed PUT under
     the staging prefix, expiring with the Job, at most 1,000 to an idempotent Job, each with
     `x-amz-checksum-sha256`. Unless the bucket refuses a mismatched body, a `check:uploads` Job with
     read URLs only hashes each object. Then the worker copies each into `sha256/` server-side.
8. **Bounds.** A `build:package` that reaches the step limit without finishing a module faults the
   run: Lake writes a module's trace only when it completes (`Build/Common.lean:325`) and clears its
   outputs before compiling (`Build/Module.lean:976`). Each package version has a cap of build
   hours, set from its last measured build. Before the seal, each `build:package` checkpoints the
   tree under an expiring staging prefix, never in `sha256/`; nothing trusts a checkpoint. A volume
   lost before the seal resumes from the checkpoint; one lost after it is restaged from `sha256/`,
   each file checked, or the run returns to `seal:hash` and drops every result of the earlier seal.
9. **Alerts.** Queue, run and step metrics gain a `job_kind` label (step metrics carry only the step
   kind today, `metrics.rs:47-57`). `QedQueueStuck`, `QedQueueNotMoving`,
   `QedQueueFreshnessBurnRate` and the queue SLO count `verify` jobs; `QedVerificationFaultsRising`
   leaves `library` out. `QedLibraryStuck` fires when the oldest library job is 48 h old or two
   package runs fault within a day, and first checks whether user steps held all four Lean nodes.
10. **One sandbox per package.** One step per module and one build per package both pay the import
   in every Lean process, since Lake starts one per module; steps per module add up to three Jobs of
   4 to 7 s each (ADR 0024), about 52 h over the 10,499 Mathlib and Formal Conjectures modules
   (#175 has the inputs).

## Open questions

- **Bucket checksums.** Whether Hetzner refuses a body that fails `x-amz-checksum-sha256`, which
  decides whether `check:uploads` runs.
- **Import cost.** Whether imports under gVisor are CPU time, which sets a build's length (#175).

## Consequences

- Effect on other apps: the app nodes carry one more QED pod of 512 MiB, in the class ScienceHub's
  pods outrank; QED's memory quota grows by 1 GiB; the database's logins and their limits stay as
  they are. Library work runs on QED's tainted pool, where only QED's library pods can be preempted.
- stubbi/cloud gains a namespace, two PriorityClasses, a Deployment, step labels, alerts, and four
  changed guarantees.
- A Mathlib and Formal Conjectures version takes 11 to 38 h of an idle pool (#175).
