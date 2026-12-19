# 0030: Library runs in the cluster

Status: proposed, 7 Dec 2026; revised for #181. Runs the builds whose records ADR 0028 decides;
ADR 0031 resolves the dependencies and delivers their files to steps and users. Builds on ADR
0015, 0024, 0025 (decision 1) and ADR 0029 (`docs/decisions/0029-waiting-for-room.md`, #167).
The order of work is #175. No new infrastructure budget is authorized here.

## Context

- **One worker.** `qed-worker` is one replica, replaced with `Recreate` and "never doubled"
  (stubbi/cloud `deploy/apps/qed/worker.yaml:6-7, 34-35`, ADR 0015). Its `serve` also enqueues the
  declared projects and runs the metrics loop, the trust loop and housekeeping (`release_expired`
  over every job, `sweep::schedule`, the reaper; `crates/qed-worker/src/service.rs:48-82`,
  `app.rs:467-500`). A stopping or lost worker ends or retries its runs (`release_held`,
  `crates/qed-core/src/db/jobs.rs:529`; `release_expired`, `:339`), and the room loop counts every
  running `verify` job (`claim_within`, `:141`; `note_room`, `:458`). A request whose library
  is missing cannot run until its dependencies have a record. Such requests also need a share
  of the pool's existing capacity (#181).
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

1. **Library runs are a job kind of their own**, `library`, with subject kind `package`. The
   resolver (ADR 0031) fixes the package's source tree, subdirectory, dependency manifests,
   toolchain and build profile before queueing it. The key is `qed.package-build/v2` (ADR 0028),
   including the selected dependency and declared input manifests. Each missing key gets one
   build in its eligible visibility scope, shared by the requests waiting for that key.
   The resolved manifests do not change during the build or adoption. A run stays on one node
   with one volume (ADR 0024, decision 5). Its steps, each a Job on the Lean pool unless marked
   trusted:
   - `fetch:source` obtains the pinned commit under the resolver's reviewed source-fetch policy.
     The fetch Job may reach only its allowed Git host. It records the exact source tree hash
     and each tracked file's SHA-256. Submodules and other source inputs, where supported, need
     their own immutable pins. No credentials or arbitrary download commands come from the
     submitted package. Resolution that needs to execute Lake configuration runs in its own
     isolated step (ADR 0031), never in the worker.
   - `stage:dependencies`: `collect` Jobs copy the selected manifest's exact files, checked by
     SHA-256, and write each output's `.hash` from the manifest. Lake writes a missing one for
     every output it reads (`src/lake/Lake/Build/Module.lean:877-893`). Dependencies are read-only.
     Once ADR 0031's registry delivery is qualified, use its admitted read-only manifests and
     mounts instead of copies. Both paths use the same package and toolchain identities.
   - For a build profile with declared additional inputs, `fetch:inputs` obtains the pinned
     source inputs and checksum-pinned tools through a reviewed adapter. Each adapter names
     its allowed hosts, input format, size and time bounds and the exact build tools in the
     profile's manifest. `build:inputs` generates the profile's required files from those
     inputs, without network, in a sandbox with its own writable output paths. The resulting
     files are sealed with the package. The worker runs no package code.
   - `build:package`: `lake --no-cache build` without network, with only the package's own tree
     writable. All source, dependency and tool inputs must match the build key. Check tracked
     source hashes before and after the build. Generated files follow the profile's admitted
     paths and roles (ADR 0028); a package name makes no exception. Subsequent steps resume
     the same build from a checkpoint (point 8); the last must also pass `lake --no-build build`.
   - `seal:hash`, `seal:upload`, `check:uploads` and `restage` (point 7); `check:modules` and the
     kernel batches (ADR 0028, section 3), on the restaged copy; `record` (trusted).

   The first supported profile is a pure Lean source build in the pinned Lean and Lake
   toolchain, with the recorded source-built Lean dependencies. Qualify an unseen package with
   a transitive dependency and no Mathlib import first (#181). Mathlib and Formal Conjectures
   are packages under the same resolver and build rules. No package name picks a different
   trust policy. An external tool adapter, such as Node.js and a lockfile's npm packages checked
   by integrity as in ADR 0019, is a build profile capability. It still uses separate fetch and
   offline build Jobs, lifecycle scripts off, and only the profile's named hosts. It does not
   authorize a general shell or any new egress for build and replay Jobs.

   A build requiring an unsupported tool, native library, FFI or executable output, or other
   input that cannot be sealed under ADR 0028's file rules, remains unsupported with a recorded
   reason. Each added capability needs a reviewed, versioned source-build profile with its
   complete tool and source pins, admitted file roles, sandbox policies, mount and replay
   qualification. Native artifacts can never be accepted from a submission or an upstream
   build cache. The initial profile is a subset of Lean projects, not a claim that every
   package already builds.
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
     5,824 MiB. The raise needs free memory measured on the app nodes first and reviewed
     capacity approval (cloud README, "What only the owner does"). If existing capacity cannot
     meet the measured need, the worker stays held. This decision buys no node, storage or
     quota increase. Include ADR 0031's assembler and admission controller in that capacity
     accounting before either is deployed. Count their database connections and object
     storage use too.
   - Database: it shares the login `qed_worker`, whose 30 connections cover `serve` 8, the library
     worker 4 and two one-off commands 16; `App::new` hard-codes 8, so a pool size setting comes
     first. Pods use the owner's login until cloud #279 merges.
   - stubbi/cloud guarantees changed, each named in its pull request: `docs/guarantees.md` lines 48
     (QED's holds), 53 (the step Jobs' class), 56 (each component's Secrets), 58 (the logins).
   - Until the library worker exists, ADR 0048's root replay of the pinned library image runs in
     `qed-worker serve`, beside user runs (#270; stubbi/qed#313 lets several roots run at once).
     Each root is a run in `qed-verify` and takes one run's room from the job loops.
3. **Namespace and classes.** Library Jobs run in `qed-library`, with its own quota, LimitRange,
   default-deny policies, and egress for `fetch:source`, a reviewed profile's `fetch:inputs`,
   `collect`, `seal` and `check:uploads` only. Each fetch profile has an allowlist. Build, replay,
   resolution of package configuration and every other step have no egress. All Jobs retain
   gVisor, the pinned verifier and read-only dependency mounts, Pod Security `restricted`, the
   admission rules and no service account token or Secret. A quota scoped by PriorityClass
   matches pods only (Kubernetes v1.36.0 `core/v1/types.go:7813-7814`), hence the namespace.
   A PriorityClass's value and `preemptionPolicy` cannot change (`pkg/apis/scheduling/validation/validation.go:66-67`), so two
   are added: `qed-library` at -5, `Never`, above the autoscaler's cutoff of -10, and `qed-step` at
   -1, `PreemptLowerPriority`, for user steps and their `collect` Jobs; `qed-verify` stays for the
   warm DaemonSets. No library build runs before user steps run as `qed-step`.
4. **The lease gate.** Distinguish user requests in `pending_resolution` and
   `pending_dependencies` (ADR 0025, ADR 0031) from runnable `verify` jobs. A dependency wait
   records the exact missing build, check or admission and consumes no verify-run slot, claim or
   execution lease. It becomes runnable only when the selected immutable closure is admitted for
   use. Count those wait states separately. A dependency that ends in a fault or cannot be
   admitted gives its waiting requests a bounded dependency error and next step.

   Both workers share one durable admission gate under the queue's PostgreSQL advisory lock.
   Account for the capacity of the same nodes across `qed-verify` and `qed-library`, including
   active run reservations, Jobs, warm pods, claims, disk and the namespace quotas. Separate
   quotas never imply two pools of capacity. A library Job starts only in measured room within
   the existing QED pool and budget. Background library ingestion uses spare room only when
   no required library work or runnable user work waits and, when the last hour had at least
   10 user pod starts, their median wait for the pod (ADR 0025, decision 1) is under 10 s.
   With fewer starts only the queues and room count.

   Jobs needed by waiting requests have a separate, bounded share. The gate prefers the oldest
   eligible required package job in spare room. If both queues stay ready, after at most four
   new runnable user-run admissions it reserves one turn for the oldest ready required library
   Job. The counter and reservation live in the database, survive worker restarts and count
   only actual admissions. Allow at most one reserved library turn at once on the existing
   pool, with a measured reservation bound to a fitting node and compatible volume placement.
   Its Job uses the package step deadline (at most 30 minutes in the first profile). Account
   for admitted but unplaced user runs too. Stop granting new user-run leases that would use
   the reserved room until active runs there drain or enough room is free. A turn does not
   take a running user pod's room. Charge every admitted fetch, build, check or copy Job.
   Release the reservation on completion or terminal fault. When both queues remain ready,
   give at least one runnable user run an admission before the next reserved turn. Restarted
   and adopted jobs use the same gate, counters and reservations. No reservation raises a
   quota or the configured node ceiling.

   This gives required dependency work a turn even under continuous runnable traffic.
   Preemption by the existing user priority remains possible for background work. A required
   turn is admitted only when its reservation can coexist with the already admitted user runs;
   it resumes from a bounded checkpoint if interrupted. It cannot keep a reservation beyond
   its step deadline and bounded release period. If room never becomes available, or a
   dependency exceeds its build, retry or resolution budget, record a dependency capacity or
   build fault. Do not wait forever, hold an idle verification slot or count a fault as a
   proof rejection.

   The finite limits on dependency graphs, pending requests, source fetches and active
   resolution in ADR 0031 apply before admission. Limit queued required package keys per
   visibility scope and across the existing pool. When those limits are reached, refuse new
   work with the queue error and retry interval (ADR 0017). Measure mixed traffic under the
   proposed gate: runnable and dependency-only queues must both make progress, and a blocked
   request must not prevent its own dependency build. Test continuous arrivals on both
   sides, restart, preemption and exhausted room, one reservation at once, and the joint
   CPU, memory, claim and storage ceiling. Record user p50 and p95 queue and end-to-end time,
   dependency completion and stalled time, and throughput for the same capacity. If the
   measured budgets cannot both be met, keep this admission route held or narrow its accepted
   workload until the measured gate meets them. Do not add nodes to pass the test.
5. **Adoption.** A library run's step, volume claim, Jobs, uploads and finished batches live in the
   database. A stopping library worker leaves its Jobs and labelled volume; the next adopts the run
   at its step, raises its fencing token (ADR 0028, section 5), reads the exit code of any Job that
   finished meanwhile, and deletes a Job only after reading it; library Jobs have no TTL. A run
   adopted three times after an unclean end faults. A pod ended with `DisruptionTarget`, reason
   `PreemptionByScheduler` (`core/v1/types.go:3534`, `:3573`), or waiting for room starts again as a
   new Job on the same volume, using no proof attempt, subject to the library run's time and
   retry bounds (points 4 and 8). #167's abandonment, reaper, ten-minute rule and refused-time
   bound do not apply to library runs. The library worker reconciles and deletes its ended or
   unreferenced Jobs, claims and staging uploads, with a bounded release period. An active
   library run keeps its objects and reservation until they are no longer in use.
6. **Jobs outside the database.** Each library run has one current writer (ADR 0028).
   A Job allocation is immutable; the run's writer fence changes at adoption (ADR 0031).
   Every external write must name a recorded allocation:
   - A fenced write allocates each Job's name from the run's own sequence, never reused, and
     records its allocation token and current writer fence, namespace, canonical digest of
     the complete expected Job and Pod template, under a versioned normalization of API
     defaults and generated metadata. No fields that affect the execution are left out:
     image digest and its tool table, commands, arguments, environment, resource limits and
     deadlines, service account, node and runtime requirements, all mounts, their paths and
     read-only flags. It records the run's source/build key, generation, the dependency
     manifests and admitted image leaves, and each PVC's UID, spec and bound volume UID,
     if already bound. For a claim that binds at scheduling, record the binding when it is
     observed through the API and require it to match the allocated claim identity. The Job
     is created only after the allocation write. The allocation cannot name other inputs,
     mounts or limits.
     The complete template digest covers scoped pre-signed URLs; record only their digest
     and redacted diagnostics, never the URLs in evidence or logs. Close an expired
     uncreated allocation and allocate a new Job and URLs.
   - After a create or an `AlreadyExists`, read back the actual Job and expected template.
     Record its UID once under the current fence. Before accepting a result, compare the
     actual Pod's owner Job UID, admitted image and full template, volumes (including the
     claim UID and bound volume identity), node platform and runtime with that allocation.
     Check its current admission and manifest grant where ADR 0031 requires one. Only the
     matching Pod's runtime status counts. Missing identity or a mismatch faults the run.
     Neither a log nor the caller supplies any of these identities.
   - Adoption may finish an already allocated Job only after these checks and a new fenced
     write. A stale writer cannot allocate a new Job or mount grant or record a result.
     Close earlier writable allocations before moving to a new tree generation. All writes
     before the seal belong to that generation; no unallocated writer can mount it. Before
     sealing, close the generation to further writes and confirm every admitted writable
     Job and Pod has terminated and its writable mounts have gone. Include unspent
     allocations that could still create a Pod in this check. If that cannot be established,
     do not hash or accept the tree. Fault or recover the pinned build in a fresh generation
     with the checks of point 8. This fence is enforced by the namespace-scoped admission
     checks of the recorded Job and Pod allocation, including writable library Jobs with
     legacy/static mounts. That check is separate from ADR 0031's dynamic image-volume grant.
     It admits only the library worker's allocations, including their current generation
     and write permission. A closed allocation cannot start a new writer. Qualify these
     changes to admission in a reviewed cloud pull request before the library worker starts.
     No new permission is granted to ordinary verification pods.
   - After the seal, use a fresh restage generation (point 7) that no build Job mounted
     writable. Its writers are subject to the same closure and termination check before
     any kernel mounts it. Test normal adoption of an already completed Job, two drivers
     claiming one allocation, a mismatched template or volume identity, and a restart while
     a writer is still ending. No uncertainty gives a verdict.
7. **Outputs stay on the volume.** A library step's outputs are not copied back to the worker;
   they reach the bucket only through Jobs on the Lean pool, and every list the worker takes
   from a library step streams into the database in pages of at most 10,000 entries.
   - `seal:hash` runs only QED's code on the frozen read-only tree and outputs each file's
     path, mode, size and SHA-256. The trusted side applies ADR 0028's file rules and the
     complete pinned source and dependency identities. The fenced seal records the full
     listing digest and generation; no later build alters it.
   - `seal:upload`: for each SHA-256 without an already verified immutable artifact record in
     the eligible scope, the worker issues one short-lived pre-signed PUT under
     `tmp/runs/<run>/<token>/` in `qed-so-staging`, whose `tmp/` expires, at most 1,000 to an
     idempotent Job. Each upload names its expected length and SHA-256. Qualify the bucket's
     handling of `x-amz-checksum-sha256` before relying on it. Record the provider's exact
     staged object version under the fence. That version is immutable until the seal's
     promotion or terminal cleanup. `check:uploads` reads only that exact version through
     scoped GET URLs and checks its length and SHA-256; the worker may use the provider's
     cryptographic checksum only if qualification establishes it is the body checksum of
     that immutable version. Never promote an object identified only by its key or ETag.
   - Publish the exact verified staged version to its SHA-256 key in `qed-so-artifacts` with
     a conditional create that cannot overwrite an existing object. A fenced allocation
     names the source version, the expected length and SHA-256, and the destination. The
     provider's returned destination version is fixed; verify its full length and SHA-256
     by reading that version before creating the immutable artifact record. A pre-existing
     object is reused only with its verified immutable version, length and hash. If an
     earlier publication ended before recording, identify its exact complete immutable
     version and verify its length and SHA-256 under the current fence before adopting it.
     A mismatch faults admission; the object is never overwritten. Reads of an artifact
     use its recorded version, never an unpinned latest object.
     A stale writer cannot change an existing artifact or
     record a new one; a completed conditional write of the named bytes may leave an
     unreferenced immutable object until reconciled. Keep the provider's version identity
     in the immutable artifact record. Portable manifests still name size and content hash;
     worker and external delivery resolve the same artifact record in the eligible scope.
     A final check failure leaves an unadmitted object, never a public URL or usable record.
     All publication, reconciliation and record writes remain fenced. Preserve the artifact
     bucket's retention and backup/restore gates (ADR 0028).
   - Qualify provider support for immutable staging versions, exact-version reads and
     promotion, conditional destination creation and the final digest check. If the
     provider's server-side copy cannot supply these guarantees, use a bounded trusted
     publisher that implements the same contract on the verified version without giving
     storage credentials to a package step. If no such path is qualified, no manifest or
     artifact is admitted. Tests cover repeat upload and promotion, interrupted writes,
     recovery of an already-published matching object, a different version or hash and
     a failed final verification. These may only result in the same verified bytes or
     an unadmitted fault.
   - `restage`: `collect` Jobs copy every file of the seal from its verified immutable
     artifact version, checked by SHA-256 and size, into a fresh `sealed/<seal>/<generation>/`
     tree on the volume. Verify the complete listing, close all its writable allocations
     and confirm their Pods ended (point 6). `check:modules` and the kernel batches read
     only that tree, read-only. A later restage after loss or adoption uses another
     generation and the same immutable seal. The input bytes each check names are the
     bytes published in the manifest.
8. **Bounds.** A `build:package` that reaches the step limit without finishing a module faults the
   run: Lake writes a module's trace only when it completes (`Build/Common.lean:325`) and clears its
   outputs before compiling (`Build/Module.lean:976`). Each package version has a cap of build
   hours, set from its measured profile and build (unknown package builds start with a finite
   profile limit). Before the seal, each completed build slice checkpoints the frozen tree
   (point 6) under `tmp/` in `qed-so-staging`, which expires. A checkpoint is an immutable, size- and
   hash-checked record of that exact build key, pinned source/dependency inputs and file listing;
   it is not an admitted artifact or a check. A volume lost before the seal resumes from the
   latest complete checkpoint of that build key in a fresh generation. Verify the pinned source
   and dependencies again, resume the ordinary source build and no-build check, then seal and
   check all resulting bytes. A lost volume after the seal restages the same verified artifact versions.
   Do not restart from an unbounded sequence of checkpoints, a different build key or a stale
   writer's mutable tree. Count active build time, failures and progress; bound retries and
   capacity wait by the recorded policy and mark exhausted dependencies as faults.
9. **Alerts.** Queue, run and step metrics gain a `job_kind` label (step metrics carry only the step
   kind today, `metrics.rs:47-57`). The verification execution queue alerts count runnable
   `verify` jobs, while end-to-end request age and freshness include pending resolution,
   dependencies and admissions. They record the wait reason separately. `QedVerificationFaultsRising`
   leaves `library` out; dependency faults have their own count and are visible in the affected
   requests. `QedLibraryStuck` fires when the oldest eligible required library job is 48 h old or
   two package runs fault within a day, and includes the gate's room, turn wait and reservation
   evidence. Test that neither queue's progress silences another queue's stall alert.
10. **One sandbox per package.** One step per module and one build per package both pay the import
   in every Lean process, since Lake starts one per module; steps per module add up to three Jobs of
   4 to 7 s each (ADR 0024), about 52 step-hours over the 10,499 Mathlib and Formal Conjectures
   modules, about 6.6 h of wall time at 8 steps at a time (#175 has the inputs).

## Open questions

- **Bucket publication.** Whether the provider supports exact immutable object versions,
  cryptographic upload checksums and conditional publication of the verified version.
  The final hash check and immutable record remain required. Until the contract in point 7
  is qualified, library artifacts cannot be admitted.
- **Import cost.** Whether imports under gVisor are CPU time, which sets a build's length (#175).
- **Capacity.** Whether the existing app nodes have the measured room for the library worker
  and ADR 0031's components, and whether mixed runnable and required dependency work fits the
  existing Lean pool with the gate in point 4. Both need measurements before activation.

## Consequences

- Effect on other apps: the proposed QED library worker requests 512 MiB on the app nodes, in the
  class ScienceHub's pods outrank. It stays held until measured room and reviewed approval exist.
  The database's logins and limits stay as they are. Account for the rest of ADR 0031's proposed
  components before activation. Library work shares QED's existing tainted pool, where only QED's
  library pods can be preempted. No additional infrastructure budget is approved.
- The held implementation requires a new namespace, two PriorityClasses, a Deployment with its
  ServiceAccount, Role, allocation admission checks, network policies and scrape target, step
  labels, alerts, and changed guarantees in stubbi/cloud. Every policy change needs its own
  review and tested gate.
- The estimate for a Mathlib and Formal Conjectures version is 11 to 38 h of an idle pool,
  plus the restage (#175). Qualify an ordinary package A importing B and a second project
  importing A, with both packages initially absent from the registry and neither importing
  Mathlib. Both build and check once in the same visibility scope; the second project
  reuses their admitted manifests. An external client restores the identical files and
  checks their hashes (ADR 0031). A failed dependency stays unadmitted. Record cold and
  warm times and mixed workload throughput before expanding to large package cohorts.
  The estimate is no measurement of generic delivery or verification throughput.
