# 0025: Verification at registry scale

Status: proposed, 7 Dec 2026. Builds on ADR 0018 (warm capacity), ADR 0021 (library environments
replay the run's modules), ADR 0023 (verified modules, branch `feat/reusable-modules`, #168) and
ADR 0024 (a run's steps as a graph, branch `perf/parallel-steps`, #169). Sets targets for speed and
cost per proof, and the order of the work that follows #167, #168 and #169.

## Context

Clients now send QED their checks instead of running Lean in their own CI. The first one sends the
pairs of its pull requests in verification batches (ADR 0017). It needs an answer sooner than its CI
gives one, and for every pull request it receives, at any rate. QED has to plan for far more of
these clients, and for people and agents who submit single files.

**Today.** Measured in production on 7 Dec 2026 on a 92-pair batch in `v4.33.1-fc-9097e2f9`
(ADR 0024, Context): a median of 35.6 minutes a pair. The client's CI took 120 to 134 s for the same
pull requests. #164 has since taken the two counted kernels from 580 s and 568 s a pair to seconds
per module. ADR 0024 models the rest of the run at 552 s with one step at a time, and 266 s as a graph.
Its follow-ups bring the model to about 142 s.

What is left after #164 is mostly the steps that load the library. For five steps of a pair, the
medians of that batch were:

| Step | Production | Native, 2 vCPU |
| --- | --- | --- |
| `build:challenge`, one module | 102 s | 29 s |
| `export:challenge` | 130 s | 18 s |
| `build:solution` | 112 s | 18 s |
| `check:modules` | 55 s | 0.2 s |
| `export:solution` | 88 s | 8 s |
| **Sum** | **487 s** | **73 s** |

About 85% of the production time of these steps is spent outside the work itself. Three costs make
it up:

- **Starting pods.** Each command step is up to three Jobs: a copy in, the step, a copy back. A pod
  starts in 4 to 7 s, or 19 to 32 s when the run's volume moves to another node (ADR 0024). #165
  mostly prevents the move.
- **Loading the library in every process.** Each of these steps starts a Lean process that imports
  the Formal Conjectures closure, about 5 GB of compiled modules. Natively, `qed-export` of one
  module took 155 s with a cold page cache and 4.5 GiB of memory, where the batch's native median
  for the same step was 18 s (ADR 0024, native measurements). The page cache alone explains most of
  that gap. A step pod on a node whose cache does not hold the library pays the cold time.
- **gVisor.** ADR 0024 takes work under gVisor as 1.5 times native, an assumption. #163 measured
  module replay at 121 to 133 s a module in the cluster against 4 to 22 s outside it, before #164
  found the cause in the module lookup. Nobody has measured the build and export steps the same way.

**Capacity.** The QED Lean pool has four nodes, 48 vCPU and 4 × 22.3 GiB. The `qed-verify`
namespace quota holds 16 pods, 24 CPU and 80 GiB. Each step requests 10 GiB (`QED_STEP_MEMORY`)
unless measured otherwise, while the v4.36 export kernels peaked at 156 to 369 MiB on a 96 MB export.
With ADR 0024's settings the pool runs three pairs at once.

**A model for planning.** Take 100 million accounts, and 1% of them submitting one proof a day:
1 million proofs a day, 11.6 a second on average. Plan for ten times that at peak, 116 a second. At
552 s of one reserved CPU a proof, the average alone needs about 6,400 CPUs. At 30 CPU seconds a
proof it needs about 350, and 3,500 at peak. The architecture has to bring the cost of a proof down
by an order of magnitude before more nodes make sense. The numbers in this model are assumptions to
plan with. The budgets below are what QED measures.

## Decision

### 1. Budgets, measured from attestations

Every attestation records each step's start, end, wall time and CPU time. A scheduled production
check reads the runs of the last day and fails when a budget is missed. The budgets:

| Request | Budget |
| --- | --- |
| An input QED already verified (decision 3) | answered in under 1 s |
| A pair in a library environment, library on the node | p50 under 60 s and p95 under 120 s from submission to sealed result; under 60 CPU seconds |
| A standalone file that imports the library | p50 under 30 s |
| A step's memory request | sized from its measured peak, as ADR 0024, decision 7 sizes the export kernels |

The check reports the time each step spent waiting for a pod, copying, and running, so that a miss
names its cause. The budgets start as reports and become failures once a week of runs meets them.

### 2. Every Lean node keeps each admitted library in its page cache

stubbi/cloud's `qed-library-warm` DaemonSet already mounts each admitted library image on every Lean
node the way a step does and reads `library.json` (stubbi/cloud#296). It also reads every compiled
file of the library once after it starts, then sleeps:

```sh
find /opt/env/<id> -name '*.olean' -print0 | xargs -0 cat > /dev/null
```

Under gVisor the reads go through the sandbox to the node's files. They should leave those files in
the node's page cache, where a later step's reads find them; the measurement below checks that. The
cache is reclaimable, so steps keep their memory. The change runs no submission code, holds no
credential and needs no change to QED's code.

Measure it on one node before and after: the wall time and CPU time of `build:*` and `export:*`
steps from their attestations, and the node's page cache with `free`. A step whose wall time is far
above its CPU time is waiting for reads. In the same window, measure the runsc settings that #163
listed for the library's image volume (directfs, `overlay2`, file access mode for mounts), one at a
time. A setting is kept only with its measurement in this ADR's follow-up.

### 3. A verified result is reused by its key

ADR 0023 reuses a compiled challenge module. This decision reuses whole results and extends module
records to every module QED builds.

1. **A run's key.** The SHA-256 of the RFC 8785 canonical JSON of the subject's input digest (the
   revision digest, the pair's file hashes, or the repository, commit and path), the environment id,
   the kernel profile and the verifier image digest. A request whose key matches a sealed QED run
   (`runner: qed`) is answered with that run: its verification, attestation and date, marked
   `reused_from`. No job is queued.
2. **Who sees which run.** A public run answers every request. A private run answers only its owner.
   For anyone else a private run is a miss, and the request queues as usual, so an answer's speed
   tells nobody what another owner submitted.
3. **When a run is fresh.** Re-verification sweeps never reuse a run. A client may ask for a fresh
   run (`fresh: true`), which counts against its quota. A run that faulted is never reused.
4. **Module records for every build.** `verified_modules` records the modules of project runs and
   native revisions, with ADR 0023's key and checks. A run that imports a recorded module mounts it
   from the blob store instead of building it.
5. **The environment replay record.** ADR 0021 lists nothing from a library environment until QED
   records a passing replay of the library with the run's kernel profile. `qed-verify env-replay`
   and `qed-worker record-env-replay` exist, but they cannot yet replay a library image, check its
   modules, bind the record to the image digest and profile, or split Mathlib by module root
   (stubbi/qed#158). Once they can, the worker replays each admitted library automatically, and
   each run's attestation names the passing replay, so that the library's results can be listed.

### 4. A warm step runner behind the executor port

The second step after decision 2 removes pod starts and repeated library loads from the steps that
load the library. It follows ADR 0018, decision 2, which allows a sandbox restored from a snapshot
made after loading trusted libraries, used once and destroyed.

- **One sandbox per step, used once.** Every rule of ADR 0024's "What the trust model keeps" holds:
  no two steps share a sandbox, no two kernels share one, and a step's exit status comes from outside
  its sandbox.
- **What a snapshot holds.** gVisor can checkpoint a sandbox to a file and restore it into a new
  one. A snapshot is made per environment, verifier image, step kind and import set. A QED process
  runs in it, has imported the library's modules, and waits for its input. The snapshot holds QED's
  pinned images and the library's signed build. It holds no run data and no credential.
- **When a snapshot is used.** Only when the step's imports equal the snapshot's import set. A file
  whose header imports fewer modules elaborates differently with more of them loaded. Any other step
  takes the cold path, which stays as it is.
- **Where it runs.** Restoring needs runsc on the node, which a Kubernetes Job does not give. A QED
  node agent restores the sandbox, mounts the step's inputs read-only and an empty output directory,
  starts the command, reads its exit status from runsc, and hashes the outputs. It holds no database
  role and no bucket key. It receives pre-signed URLs from the worker for each step, as `collect`
  Jobs do today.
- **First the build and export steps.** These are the 487 s above. The counted kernels keep their
  binaries and the cold path. After #164 they take seconds per module, and changing their binaries
  needs its own decision (#163, item 3).
- **The gate.** The adapter is enabled for an environment only after three things hold. A Lean node
  measures restore time and memory per sandbox. The attack corpus passes through it. A second
  reviewer accepts it, since it changes how a step is isolated. Until then it is off, and the
  configuration refuses it.

### 5. Log appends leave the recording transaction

`append_log` (`crates/qed-core/src/db/record.rs`) takes `pg_advisory_xact_lock` and holds it until
the recording transaction commits, after it has written the run's theorem rows. One recording waits
for the one before it, however many workers run.

The recording transaction writes a pending entry instead: the verification id and its attestation's
SHA-256, in the same transaction as the verdict. One appender takes pending entries in order and
gives each its place in the chain, many in one short transaction. A verification is shown as logged
once its entry has a place, and the signer signs heads as before. The worker's role may insert
pending entries and may not change them (ADR 0016).

A Merkle tree log with tiles replaces the chain when appends outgrow one appender, or when clients
need an inclusion proof for one entry instead of the whole chain. Heads are anchored in Rekor as
now. That change needs its own decision.

### 6. One verification resource in the API

`/api/v1` stays. `/api/v2` adds one resource for every kind of input:

| Request | Answer |
| --- | --- |
| `POST /api/v2/verifications` with an input (`source`, `pair` or `project`), an environment id or `auto`, a visibility and optional `fresh` | `200` with a reused run (decision 3), or `202` with a queued one and its `Location` |
| `GET /api/v2/verifications/{id}` | state, result, steps, attestation, `reused_from` |
| `GET /api/v2/verifications/{id}/events` | server-sent events for each step's start and end, as the run page has |
| `POST /api/v2/batches` | up to 100 of the same inputs, with one signed webhook for the batch |
| `GET /api/v2/artifacts/{sha256}` | any object a visible attestation names: export, log, module, attestation. Immutable and cacheable for a year |

One token type with scopes (`verify`, `publish`, `read:private`) and quotas replaces the separate
`qed_` and `qedv_` types for new tokens. Existing tokens keep working. Every error keeps its code,
message and next step. The MCP server gets the same operations.

### 7. One database until a measurement needs more

The queue stays in Postgres. Each of these measurements is a trigger for its own decision:

- the p99 time to claim a job exceeds 100 ms at the expected rate;
- the p99 wait for a log place exceeds 1 s after decision 5;
- a query plan of one of the busiest pages degrades as a table grows.

Immutable objects (artifacts, attestations, the page of a sealed verification) are served through a
CDN with long cache lifetimes. The Lean pool's autoscaling ceiling follows the budget, and the
production check reports the cost of a pair in CPU seconds and GiB seconds.

## What the trust model keeps

- Every verdict still comes from a QED run of `qed-verify` in a sandbox per step. A reused result is
  that run, named by its key and shown with its date.
- A private input never answers another owner, and an answer's speed never shows whether another owner
  sent the same input.
- A warm sandbox holds only QED's images and the library's signed build. It is used once.
- The log keeps every verification. Decision 5 changes when an entry gets its place, never whether it
  gets one.

## Order of work

| # | Change | What it saves | Where | State |
| --- | --- | --- | --- | --- |
| 1 | #164, module replay without a scan | counted kernels from about 1,000 s a pair to seconds | stubbi/qed | merged |
| 2 | #167, wait for room | no fault when the quota is full | stubbi/qed | in review |
| 3 | stubbi/cloud#294, eight runs at once | throughput | stubbi/cloud | waits for the owner |
| 4 | #169, steps as a graph | 552 s to 266 s a pair, modeled | stubbi/qed | in review; see the merge hazard on #169 |
| 5 | #168, verified challenge modules | up to 158 of 366 builds in the batch | stubbi/qed | in review |
| 6 | Decision 2, the library in each node's page cache | build and export steps; measured first | stubbi/cloud | new |
| 7 | Decision 3.5, the environment replay record (#158) | lets the library's results be listed | stubbi/qed | open |
| 8 | Decision 1, budgets from attestations | shows each miss and its cause | stubbi/qed | new |
| 9 | Decision 3.1 to 3.3, results reused by key | a repeated input in under 1 s | stubbi/qed | after #167 and #168 |
| 10 | Decision 5, log appends outside the recording | recordings no longer wait for each other | stubbi/qed | after a measurement |
| 11 | Decision 4, the warm step runner | pod starts and library loads in build and export | stubbi/qed, stubbi/cloud | after its gate |
| 12 | Decision 6, `/api/v2` | one resource, webhooks, artifacts | stubbi/qed | after 9 |

Items 6 and 8 do not touch the files #167, #168 and #169 change. Item 7 changes `run_env_replay`,
which #169 also changes, so it builds on #169. Items 9 and later start after those three merge.

## Consequences

- The production check adds one scheduled job and one query over the last day's attestations.
- Decision 2 adds about 5 GB of page cache per library on each Lean node. Under memory pressure the
  node reclaims it and steps run as they do today.
- Result reuse needs one index on the run key. A miss costs one index read.
- The warm runner is a new component on every Lean node with the power to start sandboxes. It holds no
  credential, and its reports are bound to the step it was given. It needs its own threat model in
  its implementation's pull request.
- Pending log entries change `docs/verification.md`, "The log": "in the same transaction" becomes
  "a pending entry in the same transaction, placed by the appender".
- `/api/v2` doubles the API surface for a while. The OpenAPI test covers both versions.

## Not decided here

- Whether a warm sandbox is a gVisor restore or a microVM. The gate in decision 4 measures gVisor
  first, since the pool runs it today.
- Whether the counted kernels get a warm path.
- PISA stays out (ADR 0003). A fast check that does not decide a verdict is a product question.
