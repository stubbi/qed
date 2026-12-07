# 0030: Library runs in the cluster

Status: proposed, 7 Dec 2026. Runs the builds whose records ADR 0028 decides; ADR 0031 decides how
their modules reach steps and users. Builds on ADR 0015, 0024, 0025 (decision 1) and ADR 0029
(#167, cited at 9befddb until it merges). The order of work is #175.

## Context

- **One worker.** `qed-worker` is one replica, replaced with `Recreate` and "never doubled"
  (stubbi/cloud `deploy/apps/qed/worker.yaml:6-7, 34-35`, ADR 0015). Its `serve` also enqueues the
  declared projects and runs the metrics loop, the trust loop and housekeeping (`release_expired`
  over every job, `sweep::schedule`, the reaper; `crates/qed-worker/src/service.rs:48-82`,
  `app.rs:467-500`). A stopping or lost worker ends or retries its runs (`release_held`,
  `crates/qed-core/src/db/jobs.rs:529`; `release_expired`, `:339`), and the room loop counts every
  running `verify` job (`claim_within`, `:141`; `note_room`, `:458`).
- **The executor** copies each writable mount back to the worker (`kube/mod.rs:517-565`), at most
  4 GiB into a 20 GiB emptyDir (`worker.yaml:174-178`); Mathlib's build tree is 6.5 GB. Job names
  come from an in-memory sequence (`mod.rs:543`), a finished Job is deleted after 600 s (`:99`),
  and Jobs have `backoffLimit: 0` (`spec.rs:200`). Admission checks images and volumes, not who
  created a Job (`verify.yaml:135-143`).
- **The app nodes** are two cpx32 shared with ScienceHub (stubbi/cloud `infra/variables.tf:75-90`).
  `qed` may use 5 GiB of memory (`namespaces.yaml:46-47`); a QED release needs 5,312 MiB on main,
  5,056 MiB with `maxSurge: 0` (cloud #318, which a quota raise was refused for). A raise needs free
  memory measured first, or a third app node (cloud `deploy/apps/qed/README.md:617-622, 944`).
  `qed_worker` may open 30 connections: `serve` 8 and two one-off commands 16 (`db.yaml:91-103`).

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
   - `seal:hash`, `seal:upload`, `check:uploads` and `restage` (point 7); `check:modules` and the
     kernel batches (ADR 0028, section 3), on the restaged copy; `record` (trusted).
2. **The library worker** is a Deployment of its own, `qed-worker-library`, running
   `qed-worker library`: it leases `library` jobs only, drives their runs, and does nothing else.
   `serve` keeps every other task; its `release_expired`, sweeps and reaper skip `library` jobs and
   their volumes, whose expired leases the library worker takes over by adoption (point 5). Each is
   one replica with `Recreate`, so ADR 0015's rule holds for each.
   - It runs in `qed`, class `qed` (-100, never preempting: evicted before ScienceHub's pods,
     `cluster.yaml:20-23`), because it needs the database URL and the artifacts key, which
     `qed-library` never holds.
   - Its own objects: ServiceAccount `qed-worker-library`, bound by a Role in `qed-library` only, so
     it cannot create Jobs in `qed-verify`; app label `qed-worker-library`, so it joins no
     `qed-worker` Service; network policies for the database, the Kubernetes API and the bucket;
     the database's ingress policy and `qed.test.mjs`'s app list gain it; a metrics scrape target;
     the verifier image volume, so that it hashes its own tool table (`app.rs:33`,
     `crates/qed-verify/src/pipeline.rs:711-760`, `worker.yaml:182-192`).
   - Memory: 512 MiB, since it reads every list in pages (point 7). `qed`'s quota must then hold
     5,824 MiB. The raise needs free memory measured on the app nodes first; if there is none, a
     third app node is the owner's decision (cloud README, "What only the owner does"). Until then
     the library worker is not deployed and no library run starts.
   - Database: it shares the login `qed_worker`, whose 30 connections cover `serve` 8, the library
     worker 4 and two one-off commands 16; `App::new` hard-codes 8, so a pool size setting comes
     first. Pods use the owner's login until cloud #279 merges.
   - stubbi/cloud guarantees changed, each named in its pull request: `docs/guarantees.md` lines 48
     (QED's holds), 53 (the step Jobs' class), 56 (each component's Secrets), 58 (the logins).
3. **Namespace and classes.** Library Jobs run in `qed-library`, with its own quota, LimitRange,
   default-deny policies, and egress for `fetch`, `fetch-js`, `collect`, `seal` and `check:uploads`
   only. A quota scoped by PriorityClass matches pods only (Kubernetes v1.36.0
   `core/v1/types.go:7813-7814`), hence the namespace. A PriorityClass's value and
   `preemptionPolicy` cannot change (`pkg/apis/scheduling/validation/validation.go:66-67`), so two
   are added: `qed-library` at -5, `Never`, above the autoscaler's cutoff of -10, and `qed-step` at
   -1, `PreemptLowerPriority`, for user steps and their `collect` Jobs; `qed-verify` stays for the
   warm DaemonSets. No library build runs before user steps run as `qed-step`.
4. **The lease gate.** Each library Job, restarts included, starts only while no user job is queued
   and, when the last hour had at least 10 user pod starts, their median wait for the pod (ADR 0025,
   decision 1) is under 10 s, a threshold set here. With fewer starts only the queue counts, so one
   slow start in a quiet hour does not close the gate. A user step waits at most for one preemption
   and its grace period.
5. **Adoption.** A library run's step, volume claim, Jobs, uploads and finished batches live in the
   database. A stopping library worker leaves its Jobs and labelled volume; the next adopts the run
   at its step, raises its fencing token (ADR 0028, section 5), reads the exit code of any Job that
   finished meanwhile, and deletes a Job only after reading it; library Jobs have no TTL. A run
   adopted three times after an unclean end faults. A pod ended with `DisruptionTarget`, reason
   `PreemptionByScheduler` (`core/v1/types.go:3534`, `:3573`), or waiting for room starts again as a
   new Job on the same volume, using no attempt. #167's abandonment, reaper, ten-minute rule and
   refused-time bound do not apply to library runs.
6. **Jobs outside the database.** Only the database can check a token, so:
   - A fenced database write allocates each Job's name from the run's own sequence, never reused,
     and records the Job's image digest, arguments, token and the tool table of that image, which
     ADR 0028, section 4 reads. The Job is created after that write.
   - After a create, or an `AlreadyExists`, the driver reads the Job back and compares its image,
     arguments and token label with the record; a Job that differs is deleted and the run faults.
   - A stale driver can still create Jobs, and a pod can start late. So no step after the seal
     reads the tree any Job could write: it reads the restaged copy of point 7.
7. **Outputs stay on the volume.** A library step's outputs are not copied back to the worker; they
   reach the bucket only through Jobs on the Lean pool, and every list the worker takes from a
   library step streams into the database in pages of at most 10,000 entries.
   - `seal:hash` runs only QED's code on the read-only tree and outputs each file's path, mode, size
     and SHA-256; the trusted side applies ADR 0028's file rules.
   - `seal:upload`: for each SHA-256 the bucket lacks, the worker issues one pre-signed PUT under
     `tmp/runs/<run>/<token>/` in `qed-so-staging`, whose `tmp/` expires, expiring with the Job, at
     most 1,000 to an idempotent Job, each with `x-amz-checksum-sha256`. Unless the bucket refuses a
     mismatched body, a `check:uploads` Job with read URLs only hashes each object. Then a fenced
     write lets the worker copy each into `sha256/` in `qed-so-artifacts`, server-side. A stale
     copy can only put bytes under their own SHA-256 (stubbi/cloud `infra/storage.tf:36-78`).
   - `restage`: `collect` Jobs copy every sealed file from `sha256/`, checked by SHA-256, into
     `sealed/<seal>/` on the volume, a path no earlier Job mounted writable. `check:modules` and the
     kernel batches read only that path, read-only, so a stale writer cannot change what they check.
8. **Bounds.** A `build:package` that reaches the step limit without finishing a module faults the
   run: Lake writes a module's trace only when it completes (`Build/Common.lean:325`) and clears its
   outputs before compiling (`Build/Module.lean:976`). Each package version has a cap of build
   hours, set from its last measured build. Before the seal, each `build:package` checkpoints the
   tree under `tmp/` in `qed-so-staging`, which expires; nothing trusts a checkpoint. A volume lost
   before the seal resumes from the checkpoint; one lost after it is restaged again.
9. **Alerts.** Queue, run and step metrics gain a `job_kind` label (step metrics carry only the step
   kind today, `metrics.rs:47-57`). `QedQueueStuck`, `QedQueueNotMoving`,
   `QedQueueFreshnessBurnRate` and the queue SLO count `verify` jobs; `QedVerificationFaultsRising`
   leaves `library` out. `QedLibraryStuck` fires when the oldest library job is 48 h old or two
   package runs fault within a day, and first checks whether user steps held all four Lean nodes.
10. **One sandbox per package.** One step per module and one build per package both pay the import
   in every Lean process, since Lake starts one per module; steps per module add up to three Jobs of
   4 to 7 s each (ADR 0024), about 52 step-hours over the 10,499 Mathlib and Formal Conjectures
   modules, about 6.6 h of wall time at 8 steps at a time (#175 has the inputs).

## Open questions

- **Bucket checksums.** Whether Hetzner refuses a body that fails `x-amz-checksum-sha256`, which
  decides whether `check:uploads` runs.
- **Import cost.** Whether imports under gVisor are CPU time, which sets a build's length (#175).
- **App-node memory.** Whether the two app nodes have 512 MiB free for the library worker, or the
  owner adds a third (€35.99 a month).

## Consequences

- Effect on other apps: one more QED pod of 512 MiB on the app nodes, in the class ScienceHub's pods
  outrank, after a measurement or a third node; the database's logins and limits stay as they are.
  Library work runs on QED's tainted pool, where only QED's library pods can be preempted.
- stubbi/cloud gains a namespace, two PriorityClasses, a Deployment with its ServiceAccount, Role,
  network policies and scrape target, step labels, alerts, and four changed guarantees.
- A Mathlib and Formal Conjectures version takes 11 to 38 h of an idle pool, plus the restage
  (#175).
